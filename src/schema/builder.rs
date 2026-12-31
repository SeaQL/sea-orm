use super::{
    Schema, TableId, TopologicalSort,
    entity::{create_index_from_entity, create_table_index_from_entity},
};
use crate::{ConnectionTrait, DbBackend, DbErr, EntityTrait, Statement};
use sea_query::{
    IndexCreateStatement, TableCreateStatement, extension::postgres::TypeCreateStatement,
};

/// A schema builder that can take a registry of Entities and synchronize it with database.
pub struct SchemaBuilder {
    helper: Schema,
    entities: Vec<EntitySchemaInfo>,
    #[cfg(feature = "schema-sync")]
    excluded_tables: Vec<String>,
    #[cfg(feature = "schema-sync")]
    excluded_schemas: Vec<String>,
    #[cfg(feature = "schema-sync")]
    excluded_indexes: Vec<String>,
}

/// Schema info for Entity. Can be used to re-create schema in database.
pub struct EntitySchemaInfo {
    table: TableCreateStatement,
    enums: Vec<TypeCreateStatement>,
    /// Column-level.
    indexes: Vec<IndexCreateStatement>,
    /// See [`EntityName::table_indexes`](crate::EntityName::table_indexes).
    table_indexes: Vec<IndexCreateStatement>,
    /// The schema name from the entity definition (e.g., `#[sea_orm(schema_name = "sys")]`).
    /// `None` means the entity uses the database's current/default schema.
    schema_name: Option<String>,
    /// Postgres enum types used by columns: (name, variants).
    #[cfg(feature = "schema-sync")]
    enum_defs: Vec<(String, Vec<String>)>,
}

impl std::fmt::Debug for SchemaBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SchemaBuilder {{")?;
        write!(f, " entities: [")?;
        for (i, entity) in self.entities.iter().enumerate() {
            if i > 0 {
                write!(f, ", ")?;
            }
            entity.debug_print(f, &self.helper.backend)?;
        }
        write!(f, " ]")?;
        write!(f, " }}")
    }
}

impl std::fmt::Debug for EntitySchemaInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.debug_print(f, &DbBackend::Sqlite)
    }
}

impl SchemaBuilder {
    /// Creates a new schema builder
    pub fn new(schema: Schema) -> Self {
        Self {
            helper: schema,
            entities: Default::default(),
            #[cfg(feature = "schema-sync")]
            excluded_tables: Default::default(),
            #[cfg(feature = "schema-sync")]
            excluded_schemas: Default::default(),
            #[cfg(feature = "schema-sync")]
            excluded_indexes: Default::default(),
        }
    }

    /// Register an entity to this schema
    pub fn register<E: EntityTrait>(mut self, entity: E) -> Self {
        let entity = EntitySchemaInfo::new(entity, &self.helper);
        if !self
            .entities
            .iter()
            .any(|e| e.table.get_table_name() == entity.table.get_table_name())
        {
            self.entities.push(entity);
        }
        self
    }

    #[cfg(feature = "entity-registry")]
    pub(crate) fn helper(&self) -> &Schema {
        &self.helper
    }

    #[cfg(feature = "entity-registry")]
    pub(crate) fn register_entity(&mut self, entity: EntitySchemaInfo) {
        self.entities.push(entity);
    }

    /// Exclude tables from scanning.
    ///
    /// They are never show as orphans and are never diffed for column/FK changes
    /// !!! Enums are known only through scanned columns: one used only by excluded
    /// table looks unused will be dropped.
    #[cfg(feature = "schema-sync")]
    #[cfg_attr(docsrs, doc(cfg(feature = "schema-sync")))]
    pub fn exclude(mut self, table: impl Into<String>) -> Self {
        self.excluded_tables.push(table.into());
        self
    }

    /// Exclude a PostgreSQL schema from discovery.
    ///
    /// When scanning, every non-system schema in the database
    /// is scanned for orphaned tables.
    /// Use this to protect schemas that belong to other applications/tenants
    /// sharing the same database from being scanned at all.
    #[cfg(all(feature = "schema-sync", feature = "sqlx-postgres"))]
    #[cfg_attr(
        docsrs,
        doc(cfg(all(feature = "schema-sync", feature = "sqlx-postgres")))
    )]
    pub fn exclude_schema(mut self, schema: impl Into<String>) -> Self {
        self.excluded_schemas.push(schema.into());
        self
    }

    /// Exclude indexes by name, in every table: never created nor dropped.
    ///
    /// Use for hand-written indexes entities can't declare, e.g. on expressions.
    #[cfg(feature = "schema-sync")]
    #[cfg_attr(docsrs, doc(cfg(feature = "schema-sync")))]
    pub fn exclude_index(mut self, index: impl Into<String>) -> Self {
        self.excluded_indexes.push(index.into());
        self
    }

    #[cfg(feature = "schema-sync")]
    pub(crate) fn backend(&self) -> DbBackend {
        self.helper.backend
    }

    #[cfg(feature = "schema-sync")]
    pub(crate) fn entities(&self) -> &[EntitySchemaInfo] {
        &self.entities
    }

    /// Exclusions for [`scan_database`](crate::schema::scan_database).
    #[cfg(feature = "schema-sync")]
    #[cfg_attr(docsrs, doc(cfg(feature = "schema-sync")))]
    pub fn scan_options(&self) -> super::ScanOptions {
        super::ScanOptions {
            excluded_tables: self.excluded_tables.iter().map(TableId::new).collect(),
            excluded_namespaces: self.excluded_schemas.clone(),
            excluded_indexes: self.excluded_indexes.clone(),
        }
    }

    /// Distinct, sorted `schema_name`s referenced by registered entities.
    fn distinct_schema_names(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self
            .entities
            .iter()
            .filter_map(|e| e.schema_name.as_deref())
            .collect();
        names.sort_unstable();
        names.dedup();
        names
    }

    /// Returns the SQL DDL statements for all registered entities.
    /// Tables are ordered topologically (parents before children).
    pub fn schema_statements(&self) -> Vec<Statement> {
        let backend = self.helper.backend;
        let mut stmts: Vec<Statement> = Vec::new();

        // Create schemas for postgres
        if backend == DbBackend::Postgres {
            for schema in self.distinct_schema_names() {
                stmts.push(create_schema_stmt(backend, schema));
            }
        }
        let table_refs: Vec<&TableCreateStatement> =
            self.entities.iter().map(|e| &e.table).collect();
        let entities_by_table: std::collections::HashMap<TableId, &EntitySchemaInfo> = self
            .entities
            .iter()
            .map(|e| (table_id(&e.table), e))
            .collect();
        for table in sorted_tables(&table_refs, TableSortOrder::ParentsFirst) {
            if let Some(entity) = entities_by_table.get(&table_id(table)) {
                for stmt in &entity.enums {
                    // Shared enum: create once, as `apply` does
                    let stmt = backend.build(stmt);
                    if !stmts.contains(&stmt) {
                        stmts.push(stmt);
                    }
                }
                stmts.push(backend.build(&entity.table));
                for stmt in entity.all_indexes() {
                    stmts.push(backend.build(stmt));
                }
            }
        }
        stmts
    }

    /// Create all registered tables, columns, unique keys, and foreign keys.
    /// Fails if any table already exists. Use `sync` (feature `schema-sync`)
    /// instead for an incremental version that diffs against the live schema.
    pub async fn apply<C: ConnectionTrait>(self, db: &C) -> Result<(), DbErr> {
        let mut created_enums: Vec<Statement> = Default::default();

        if self.helper.backend == DbBackend::Postgres {
            for schema in self.distinct_schema_names() {
                db.execute_raw(create_schema_stmt(self.helper.backend, schema))
                    .await?;
            }
        }

        let table_refs: Vec<&TableCreateStatement> =
            self.entities.iter().map(|entity| &entity.table).collect();
        let entities_by_table: std::collections::HashMap<TableId, &EntitySchemaInfo> = self
            .entities
            .iter()
            .map(|entity| (table_id(&entity.table), entity))
            .collect();
        for table in sorted_tables(&table_refs, TableSortOrder::ParentsFirst) {
            if let Some(entity) = entities_by_table.get(&table_id(table)) {
                entity.apply(db, &mut created_enums).await?;
            }
        }

        Ok(())
    }

    // Regression guard for #3100: scanning must return a `Send` future, otherwise it
    // cannot be used from `tokio::spawn` / most async runtimes.
    #[allow(dead_code)]
    #[cfg(all(feature = "schema-sync", feature = "sqlx-sqlite"))]
    fn _assert_scan_future_is_send(&self, db: &crate::DatabaseConnection) {
        fn assert_send<T: Send>(_: &T) {}
        let entities = super::scan_entities(self, None);
        assert_send(&super::scan_database(db, &entities, &self.scan_options()));
    }
}

impl EntitySchemaInfo {
    /// Creates a EntitySchemaInfo object given a generic Entity.
    pub fn new<E: EntityTrait>(entity: E, helper: &Schema) -> Self {
        Self {
            table: helper.create_table_from_entity(entity),
            enums: helper.create_enum_from_entity(entity),
            indexes: create_index_from_entity(entity, helper.backend),
            table_indexes: create_table_index_from_entity(entity, helper.backend),
            schema_name: entity.schema_name().map(|s| s.to_string()),
            #[cfg(feature = "schema-sync")]
            enum_defs: super::entity::enum_defs_from_entity(entity, helper.backend),
        }
    }

    /// Postgres enum types used by columns: (name, variants).
    #[cfg(feature = "schema-sync")]
    pub(crate) fn enum_defs(&self) -> &[(String, Vec<String>)] {
        &self.enum_defs
    }

    /// Returns a reference to the table create statement.
    #[cfg(feature = "schema-sync")]
    pub(crate) fn table(&self) -> &TableCreateStatement {
        &self.table
    }

    /// Returns a reference to the column-level index create statements.
    #[cfg(feature = "schema-sync")]
    pub(crate) fn indexes(&self) -> &[IndexCreateStatement] {
        &self.indexes
    }

    #[cfg(feature = "schema-sync")]
    pub(crate) fn table_indexes(&self) -> &[IndexCreateStatement] {
        &self.table_indexes
    }

    fn all_indexes(&self) -> impl Iterator<Item = &IndexCreateStatement> {
        self.indexes.iter().chain(&self.table_indexes)
    }

    async fn apply<C: ConnectionTrait>(
        &self,
        db: &C,
        created_enums: &mut Vec<Statement>,
    ) -> Result<(), DbErr> {
        for stmt in self.enums.iter() {
            let new_stmt = db.get_database_backend().build(stmt);
            if !created_enums.iter().any(|s| s == &new_stmt) {
                db.execute(stmt).await?;
                created_enums.push(new_stmt);
            }
        }
        db.execute(&self.table).await?;
        for stmt in self.all_indexes() {
            db.execute(stmt).await?;
        }
        Ok(())
    }

    fn debug_print(
        &self,
        f: &mut std::fmt::Formatter<'_>,
        backend: &DbBackend,
    ) -> std::fmt::Result {
        write!(f, "EntitySchemaInfo {{")?;
        write!(f, " table: {:?}", backend.build(&self.table).to_string())?;
        write!(f, " enums: [")?;
        for (i, stmt) in self.enums.iter().enumerate() {
            if i > 0 {
                write!(f, ", ")?;
            }
            write!(f, "{:?}", backend.build(stmt).to_string())?;
        }
        write!(f, " ]")?;
        write!(f, " indexes: [")?;
        for (i, stmt) in self.all_indexes().enumerate() {
            if i > 0 {
                write!(f, ", ")?;
            }
            write!(f, "{:?}", backend.build(stmt).to_string())?;
        }
        write!(f, " ]")?;
        write!(f, " }}")
    }
}

/// Builds a `CREATE SCHEMA IF NOT EXISTS "..."` statement for a PostgreSQL namespace.
pub(crate) fn create_schema_stmt(backend: DbBackend, schema: &str) -> Statement {
    let quoted = schema.replace('"', "\"\"");
    Statement::from_string(
        backend,
        format!(r#"CREATE SCHEMA IF NOT EXISTS "{quoted}""#),
    )
}

/// The table a create statement targets.
///
/// Panics if the statement has no table name — everything schema building and
/// discovery handle is fully built by the time it gets here.
pub(crate) fn table_id(stmt: &TableCreateStatement) -> TableId {
    //TODO: either rewrite TableCreateStatement or move to something else that is not a builder with options
    let table_ref = stmt
        .get_table_name()
        .expect("Expect TableCreateStatement is properly built");
    TableId::from_table_ref(table_ref)
}

/// Controls which tables appear first in [`sorted_tables`] output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum TableSortOrder {
    /// Parent tables (no FK dependents) appear before children
    ParentsFirst,
    /// Child tables (FK holders) appear before parents
    ChildrenFirst,
}

/// Sort table create statements topologically by FK dependency.
///
/// Tables not present in `tables` may still appear as FK targets (e.g. an
/// orphan table pointing at one still in use); such foreign nodes are
/// filtered out before returning, since callers expect only their input
/// reordered.
pub(crate) fn sorted_tables<'a>(
    tables: &[&'a TableCreateStatement],
    order: TableSortOrder,
) -> Vec<&'a TableCreateStatement> {
    let by_name: std::collections::HashMap<TableId, &'a TableCreateStatement> =
        tables.iter().map(|tbl| (table_id(tbl), *tbl)).collect();

    let mut sorter = TopologicalSort::<TableId>::new();

    // Register every input table as a node up front, so tables with no
    // FKs (in either direction) still show up in the output.
    for tbl in tables {
        sorter.insert(table_id(tbl));
    }

    // Wire up edges per FK. Direction flips based on desired order:
    // parents-first means "referenced table before referencing table".
    for tbl in tables {
        let self_name = table_id(tbl);
        for fk in tbl.get_foreign_key_create_stmts() {
            let ref_table = fk
                .get_foreign_key()
                .get_ref_table()
                .map(TableId::from_table_ref)
                .expect("Expect ForeignKeyCreateStatement is properly built");
            if self_name == ref_table {
                continue; // skip self-referencing FKs
            }
            match order {
                TableSortOrder::ParentsFirst => sorter.add_dependency(ref_table, self_name.clone()),
                TableSortOrder::ChildrenFirst => {
                    sorter.add_dependency(self_name.clone(), ref_table)
                }
            }
        }
    }

    let mut sorted = Vec::new();
    loop {
        // Pull all currently-unblocked (zero-predecessor) nodes
        let mut level = sorter.pop_all();
        if level.is_empty() {
            break;
        }
        level.retain(|table| by_name.contains_key(table));
        level.sort_by(|a, b| (&a.name, &a.namespace).cmp(&(&b.name, &b.namespace)));
        sorted.extend(level);
    }

    // Anything left unsorted here is part of a dependency cycle, since
    // pop_all() only stops early when nodes remain but none are unblocked.
    // Append them in input order — there's no valid topological position
    // for a cycle, so this is just a stable fallback, not a meaningful order.
    let sorted_set: std::collections::HashSet<TableId> = sorted.iter().cloned().collect();
    for tbl in tables {
        let table = table_id(tbl);
        if !sorted_set.contains(&table) {
            sorted.push(table);
        }
    }

    sorted.into_iter().map(|table| by_name[&table]).collect()
}

#[cfg(test)]
mod tests {
    use crate::{DbBackend, Schema};

    mod widget {
        use crate as sea_orm;
        use crate::entity::prelude::*;

        #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
        #[sea_orm(schema_name = "sys", table_name = "widget")]
        pub struct Model {
            #[sea_orm(primary_key)]
            pub id: i32,
            pub name: String,
        }

        #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
        pub enum Relation {}

        impl ActiveModelBehavior for ActiveModel {}
    }

    mod gadget {
        use crate as sea_orm;
        use crate::entity::prelude::*;

        #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
        #[sea_orm(schema_name = "sys", table_name = "gadget")]
        pub struct Model {
            #[sea_orm(primary_key)]
            pub id: i32,
        }

        #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
        pub enum Relation {}

        impl ActiveModelBehavior for ActiveModel {}
    }

    mod thing {
        use crate as sea_orm;
        use crate::entity::prelude::*;

        #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
        #[sea_orm(table_name = "thing")]
        pub struct Model {
            #[sea_orm(primary_key)]
            pub id: i32,
        }

        #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
        pub enum Relation {}

        impl ActiveModelBehavior for ActiveModel {}
    }

    /// `schema_statements()` (used by the `entity schema` preview, which never
    /// connects to a database) must include a `CREATE SCHEMA IF NOT EXISTS` for
    /// every distinct non-default `schema_name`, deduplicated, and ordered
    /// before any table targeting it — otherwise the previewed DDL fails to
    /// apply against a fresh database.
    #[test]
    fn test_schema_statements_includes_create_schema_on_postgres() {
        let builder = Schema::new(DbBackend::Postgres)
            .builder()
            .register(widget::Entity)
            .register(gadget::Entity)
            .register(thing::Entity);
        let stmts = builder.schema_statements();
        let sql: Vec<String> = stmts.iter().map(|s| s.sql.clone()).collect();

        let create_schema_count = sql
            .iter()
            .filter(|s| s.contains("CREATE SCHEMA") && s.contains(r#""sys""#))
            .count();
        assert_eq!(
            create_schema_count, 1,
            "CREATE SCHEMA for `sys` should appear exactly once, got: {sql:?}"
        );

        let schema_pos = sql
            .iter()
            .position(|s| s.contains("CREATE SCHEMA"))
            .expect("should have a CREATE SCHEMA statement");
        let widget_pos = sql
            .iter()
            .position(|s| s.contains("CREATE TABLE") && s.contains("widget"))
            .expect("should have a CREATE TABLE for widget");
        assert!(
            schema_pos < widget_pos,
            "CREATE SCHEMA must come before CREATE TABLE targeting it: {sql:?}"
        );

        assert!(
            !sql.iter()
                .any(|s| s.contains("CREATE SCHEMA") && s.contains("thing")),
            "no CREATE SCHEMA should be emitted for the default-schema `thing` table: {sql:?}"
        );
    }

    mod status {
        use crate as sea_orm;
        use crate::entity::prelude::*;

        #[derive(Debug, Clone, PartialEq, Eq, EnumIter, DeriveActiveEnum)]
        #[sea_orm(rs_type = "String", db_type = "Enum", enum_name = "status")]
        pub enum Status {
            #[sea_orm(string_value = "open")]
            Open,
            #[sea_orm(string_value = "closed")]
            Closed,
        }
    }

    mod order {
        use crate as sea_orm;
        use crate::entity::prelude::*;

        #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
        #[sea_orm(table_name = "order")]
        pub struct Model {
            #[sea_orm(primary_key)]
            pub id: i32,
            pub status: super::status::Status,
        }

        #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
        pub enum Relation {}

        impl ActiveModelBehavior for ActiveModel {}
    }

    mod invoice {
        use crate as sea_orm;
        use crate::entity::prelude::*;

        #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
        #[sea_orm(table_name = "invoice")]
        pub struct Model {
            #[sea_orm(primary_key)]
            pub id: i32,
            pub status: super::status::Status,
        }

        #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
        pub enum Relation {}

        impl ActiveModelBehavior for ActiveModel {}
    }

    /// Enum shared by two entities is created once, as `apply` does.
    #[test]
    fn test_schema_statements_shared_enum_created_once() {
        let builder = Schema::new(DbBackend::Postgres)
            .builder()
            .register(order::Entity)
            .register(invoice::Entity);
        let sql: Vec<String> = builder
            .schema_statements()
            .into_iter()
            .map(|s| s.sql)
            .collect();
        let creates = sql.iter().filter(|s| s.contains("CREATE TYPE")).count();
        assert_eq!(creates, 1, "{sql:?}");
    }

    /// Non-Postgres backends have no separate namespace-creation step —
    /// `schema_name` there is just a qualifier baked into the table name.
    #[test]
    fn test_schema_statements_no_create_schema_on_sqlite() {
        let builder = Schema::new(DbBackend::Sqlite)
            .builder()
            .register(widget::Entity);
        let stmts = builder.schema_statements();
        assert!(
            !stmts.iter().any(|s| s.sql.contains("CREATE SCHEMA")),
            "SQLite should never emit CREATE SCHEMA: {:?}",
            stmts.iter().map(|s| &s.sql).collect::<Vec<_>>()
        );
    }
}
