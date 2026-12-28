use super::{
    Schema, TopologicalSort,
    entity::{create_index_from_entity, create_table_index_from_entity, index_table_ref},
};
use crate::{ConnectionTrait, DbBackend, DbErr, EntityTrait, Statement};
use sea_query::{
    Expr, ExprTrait, ForeignKeyCreateStatement, Index, IndexCreateStatement, IntoIden,
    TableAlterStatement, TableCreateStatement, TableName, TableRef,
    extension::postgres::TypeCreateStatement,
};

/// A schema builder that can take a registry of Entities and synchronize it with database.
pub struct SchemaBuilder {
    helper: Schema,
    entities: Vec<EntitySchemaInfo>,
}

/// Schema info for Entity. Can be used to re-create schema in database.
pub struct EntitySchemaInfo {
    table: TableCreateStatement,
    enums: Vec<TypeCreateStatement>,
    indexes: Vec<IndexCreateStatement>,
    /// Table-level indexes (`#[sea_orm(index(..))]`). Unlike `indexes`, these are matched
    /// against the database by name, since a partial or ordered index can cover the same
    /// columns as another index.
    table_indexes: Vec<IndexCreateStatement>,
    /// The schema name from the entity definition (e.g., `#[sea_orm(schema_name = "sys")]`).
    /// `None` means the entity uses the database's current/default schema.
    schema_name: Option<String>,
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

fn get_table_name(table_ref: Option<&TableRef>) -> &TableName {
    match table_ref {
        Some(TableRef::Table(table_name, _)) => table_name,
        None => panic!("Expect TableCreateStatement is properly built"),
        _ => unreachable!("Unexpected {table_ref:?}"),
    }
}

impl SchemaBuilder {
    /// Creates a new schema builder
    pub fn new(schema: Schema) -> Self {
        Self {
            helper: schema,
            entities: Default::default(),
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

    /// Synchronize the schema with the database: creates any missing tables, columns,
    /// unique keys, and foreign keys.
    ///
    /// Non-destructive by design. Sync only adds — it never drops or alters existing tables
    /// or columns. If a column already exists but its type or constraints differ from the
    /// entity, sync leaves it untouched and logs a warning; apply such changes with a
    /// migration. Destructive operations (ALTER / DROP) are intentionally out of scope and
    /// would be a separate, explicitly-named API.
    ///
    /// Unstable: schema sync is experimental and exempt from semver — its behaviour and
    /// signature may change in a minor (2.x) release.
    #[cfg(feature = "schema-sync")]
    #[cfg_attr(docsrs, doc(cfg(feature = "schema-sync")))]
    pub async fn sync<C>(self, db: &C) -> Result<(), DbErr>
    where
        C: ConnectionTrait + sea_schema::Connection,
    {
        let existing =
            match db.get_database_backend() {
                #[cfg(feature = "sqlx-mysql")]
                DbBackend::MySql => {
                    use sea_schema::{mysql::discovery::SchemaDiscovery, probe::SchemaProbe};

                    let current_schema: String = db
                        .query_one(
                            sea_query::SelectStatement::new()
                                .expr(sea_schema::mysql::MySql::get_current_schema()),
                        )
                        .await?
                        .ok_or_else(|| DbErr::RecordNotFound("Can't get current schema".into()))?
                        .try_get_by_index(0)?;

                    // Collect all unique schemas that registered entities belong to
                    let mut target_schemas = std::collections::BTreeSet::new();
                    for entity in &self.entities {
                        let schema = entity.schema_name.as_deref().unwrap_or(&current_schema);
                        target_schemas.insert(schema.to_string());
                    }

                    let mut tables_by_schema = std::collections::HashMap::new();
                    for schema_name in &target_schemas {
                        let schema_discovery = SchemaDiscovery::new_no_exec(schema_name);
                        let schema = schema_discovery.discover_with(db).await.map_err(|err| {
                            DbErr::Query(crate::RuntimeErr::SqlxError(err.into()))
                        })?;

                        tables_by_schema.insert(
                            schema_name.clone(),
                            schema
                                .tables
                                .iter()
                                .map(|table| ExistingTable {
                                    stmt: table.write(),
                                    // MySQL has no partial indexes
                                    partial_indexes: Default::default(),
                                })
                                .collect(),
                        );
                    }

                    DiscoveredSchema {
                        current_schema,
                        tables_by_schema,
                        enums_by_schema: Default::default(),
                    }
                }
                #[cfg(feature = "sqlx-postgres")]
                DbBackend::Postgres => {
                    use sea_schema::{postgres::discovery::SchemaDiscovery, probe::SchemaProbe};

                    let current_schema: String = db
                        .query_one(
                            sea_query::SelectStatement::new()
                                .expr(sea_schema::postgres::Postgres::get_current_schema()),
                        )
                        .await?
                        .ok_or_else(|| DbErr::RecordNotFound("Can't get current schema".into()))?
                        .try_get_by_index(0)?;

                    // Collect all unique schemas that registered entities belong to
                    let mut target_schemas = std::collections::BTreeSet::new();
                    for entity in &self.entities {
                        let schema = entity.schema_name.as_deref().unwrap_or(&current_schema);
                        target_schemas.insert(schema.to_string());
                    }

                    let mut tables_by_schema = std::collections::HashMap::new();
                    let mut enums_by_schema = std::collections::HashMap::new();
                    for schema_name in &target_schemas {
                        let schema_discovery = SchemaDiscovery::new_no_exec(schema_name);
                        let schema = schema_discovery.discover_with(db).await.map_err(|err| {
                            DbErr::Query(crate::RuntimeErr::SqlxError(err.into()))
                        })?;

                        tables_by_schema.insert(
                            schema_name.clone(),
                            schema
                                .tables
                                .iter()
                                .map(|table| ExistingTable {
                                    stmt: table.write(),
                                    partial_indexes: table
                                        .unique_constraints
                                        .iter()
                                        .filter(|index| index.is_partial)
                                        .map(|index| index.name.clone())
                                        .collect(),
                                })
                                .collect(),
                        );
                        enums_by_schema.insert(
                            schema_name.clone(),
                            schema.enums.iter().map(|def| def.write()).collect(),
                        );
                    }

                    DiscoveredSchema {
                        current_schema,
                        tables_by_schema,
                        enums_by_schema,
                    }
                }
                #[cfg(feature = "sqlx-sqlite")]
                DbBackend::Sqlite => {
                    use sea_schema::sqlite::{SqliteDiscoveryError, discovery::SchemaDiscovery};
                    let schema = SchemaDiscovery::discover_with(db)
                        .await
                        .map_err(|err| {
                            DbErr::Query(match err {
                                SqliteDiscoveryError::SqlxError(err) => {
                                    crate::RuntimeErr::SqlxError(err.into())
                                }
                                _ => crate::RuntimeErr::Internal(format!("{err:?}")),
                            })
                        })?
                        .merge_indexes_into_table();
                    let mut tables_by_schema = std::collections::HashMap::new();
                    tables_by_schema.insert(
                        String::new(),
                        schema
                            .tables
                            .iter()
                            .map(|table| ExistingTable {
                                stmt: table.write(),
                                partial_indexes: table
                                    .constraints
                                    .iter()
                                    .filter(|index| index.partial != 0)
                                    .map(|index| index.index_name.clone())
                                    .collect(),
                            })
                            .collect(),
                    );
                    DiscoveredSchema {
                        current_schema: String::new(),
                        tables_by_schema,
                        enums_by_schema: Default::default(),
                    }
                }
                #[cfg(feature = "rusqlite")]
                DbBackend::Sqlite => {
                    use sea_schema::sqlite::{SqliteDiscoveryError, discovery::SchemaDiscovery};
                    let schema = SchemaDiscovery::discover_with(db)
                        .map_err(|err| {
                            DbErr::Query(match err {
                                SqliteDiscoveryError::RusqliteError(err) => {
                                    crate::RuntimeErr::Rusqlite(err.into())
                                }
                                _ => crate::RuntimeErr::Internal(format!("{err:?}")),
                            })
                        })?
                        .merge_indexes_into_table();
                    let mut tables_by_schema = std::collections::HashMap::new();
                    tables_by_schema.insert(
                        String::new(),
                        schema
                            .tables
                            .iter()
                            .map(|table| ExistingTable {
                                stmt: table.write(),
                                partial_indexes: table
                                    .constraints
                                    .iter()
                                    .filter(|index| index.partial != 0)
                                    .map(|index| index.index_name.clone())
                                    .collect(),
                            })
                            .collect(),
                    );
                    DiscoveredSchema {
                        current_schema: String::new(),
                        tables_by_schema,
                        enums_by_schema: Default::default(),
                    }
                }
                #[cfg(not(all(
                    feature = "sqlx-mysql",
                    feature = "sqlx-postgres",
                    any(feature = "sqlx-sqlite", feature = "rusqlite")
                )))]
                other => {
                    return Err(DbErr::BackendNotSupported {
                        db: other.as_str(),
                        ctx: "SchemaBuilder::sync",
                    });
                }
            };

        let mut created_enums: Vec<Statement> = Default::default();

        for table_name in self.sorted_tables() {
            if let Some(entity) = {
                self.entities.iter().find(move |entity| {
                    &table_name == get_table_name(entity.table.get_table_name())
                })
            } {
                Box::pin(entity.sync(db, &existing, &mut created_enums)).await?;
            }
        }

        Ok(())
    }

    /// Create all registered tables, columns, unique keys, and foreign keys.
    /// Fails if any table already exists. Use `sync` (feature `schema-sync`)
    /// instead for an incremental version that diffs against the live schema.
    pub async fn apply<C: ConnectionTrait>(self, db: &C) -> Result<(), DbErr> {
        let mut created_enums: Vec<Statement> = Default::default();

        for table_name in self.sorted_tables() {
            if let Some(entity) = {
                self.entities.iter().find(move |entity| {
                    &table_name == get_table_name(entity.table.get_table_name())
                })
            } {
                entity.apply(db, &mut created_enums).await?;
            }
        }

        Ok(())
    }

    // Regression guard for #3100: `sync()` must return a `Send` future, otherwise it
    // cannot be used from `tokio::spawn` / most async runtimes. Compiled (never called)
    // whenever `schema-sync` + a backend is on, so a future dep bump that reintroduces a
    // `!Send` value across an await fails the build here.
    #[allow(dead_code)]
    #[cfg(all(feature = "schema-sync", feature = "sqlx-sqlite"))]
    fn _assert_sync_future_is_send(self, db: &crate::DatabaseConnection) {
        fn assert_send<T: Send>(_: &T) {}
        assert_send(&self.sync(db));
    }

    fn sorted_tables(&self) -> Vec<TableName> {
        let mut sorter = TopologicalSort::<TableName>::new();

        for entity in self.entities.iter() {
            let table_name = get_table_name(entity.table.get_table_name());
            sorter.insert(table_name.clone());
        }
        for entity in self.entities.iter() {
            let self_table = get_table_name(entity.table.get_table_name());
            for fk in entity.table.get_foreign_key_create_stmts().iter() {
                let fk = fk.get_foreign_key();
                let ref_table = get_table_name(fk.get_ref_table());
                if self_table != ref_table {
                    // self cycle is okay
                    sorter.add_dependency(ref_table.clone(), self_table.clone());
                }
            }
        }
        let mut sorted = Vec::new();
        while let Some(i) = sorter.pop() {
            sorted.push(i);
        }
        if sorted.len() != self.entities.len() {
            // push leftover tables
            for entity in self.entities.iter() {
                let table_name = get_table_name(entity.table.get_table_name());
                if !sorted.contains(table_name) {
                    sorted.push(table_name.clone());
                }
            }
        }

        sorted
    }
}

struct ExistingTable {
    stmt: TableCreateStatement,
    /// Names of the partial indexes, which `stmt` does not tell apart from the others.
    partial_indexes: std::collections::HashSet<String>,
}

impl ExistingTable {
    /// Whether the index covers only the rows matching its `WHERE` clause. Such an index
    /// cannot stand in for one declared on a column, even if it is on the same column.
    fn is_partial(&self, index: &IndexCreateStatement) -> bool {
        index
            .get_index_spec()
            .get_name()
            .is_some_and(|name| self.partial_indexes.contains(name))
    }
}

struct DiscoveredSchema {
    /// The current/default schema of the database connection (e.g., "public" for Postgres).
    current_schema: String,
    /// Tables discovered from the database, grouped by schema name.
    tables_by_schema: std::collections::HashMap<String, Vec<ExistingTable>>,
    /// Enums discovered from the database, grouped by schema name.
    enums_by_schema: std::collections::HashMap<String, Vec<TypeCreateStatement>>,
}

impl DiscoveredSchema {
    /// Find an existing table in the discovered schema that matches the given entity.
    ///
    /// `entity_schema` is the entity's explicit schema_name (from `#[sea_orm(schema_name = "...")]`).
    /// If `None`, the entity uses the database's current/default schema.
    ///
    /// The comparison uses bare table names (without schema qualifiers) because
    /// `sea-schema` discovery results do not include schema information in the
    /// `TableCreateStatement`.
    fn find_table(
        &self,
        entity_schema: Option<&str>,
        entity_table_name: &TableName,
    ) -> Option<&ExistingTable> {
        let schema = entity_schema.unwrap_or(&self.current_schema);
        let schema_tables = self.tables_by_schema.get(schema)?;
        // Strip schema from entity table name for comparison, because discovered
        // tables from sea-schema do not carry schema qualifiers.
        let bare_entity_name = TableName(None, entity_table_name.1.clone());
        schema_tables
            .iter()
            .find(|tbl| get_table_name(tbl.stmt.get_table_name()) == &bare_entity_name)
    }

    fn find_enums(&self, entity_schema: Option<&str>) -> &[TypeCreateStatement] {
        let schema = entity_schema.unwrap_or(&self.current_schema);
        self.enums_by_schema
            .get(schema)
            .map(|v| v.as_slice())
            .unwrap_or(&[])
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
        }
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
        for stmt in self.indexes.iter().chain(self.table_indexes.iter()) {
            db.execute(stmt).await?;
        }
        Ok(())
    }

    // better to always compile this function
    #[allow(dead_code)]
    async fn sync<C: ConnectionTrait>(
        &self,
        db: &C,
        existing: &DiscoveredSchema,
        created_enums: &mut Vec<Statement>,
    ) -> Result<(), DbErr> {
        let db_backend = db.get_database_backend();

        // create enum before creating table
        let existing_enums = existing.find_enums(self.schema_name.as_deref());
        for stmt in self.enums.iter() {
            let mut has_enum = false;
            let new_stmt = db_backend.build(stmt);
            for existing_enum in existing_enums {
                if db_backend.build(existing_enum) == new_stmt {
                    has_enum = true;
                    // TODO add enum variants
                    break;
                }
            }
            if !has_enum && !created_enums.iter().any(|s| s == &new_stmt) {
                db.execute(stmt).await?;
                created_enums.push(new_stmt);
            }
        }
        let table_name = get_table_name(self.table.get_table_name());
        // Use schema-aware lookup: find existing table in the correct schema
        let existing_table = existing.find_table(self.schema_name.as_deref(), table_name);
        if let Some(existing_table) = existing_table {
            for column_def in self.table.get_columns() {
                let existing_column = existing_table
                    .stmt
                    .get_columns()
                    .iter()
                    .find(|c| c.get_column_name() == column_def.get_column_name());
                let Some(existing_column) = existing_column else {
                    let mut renamed_from = "";
                    if let Some(comment) = &column_def.get_column_spec().comment
                        && let Some((_, suffix)) = comment.rsplit_once("renamed_from \"")
                        && let Some((prefix, _)) = suffix.split_once('"')
                    {
                        renamed_from = prefix;
                    }
                    if renamed_from.is_empty() {
                        db.execute(
                            TableAlterStatement::new()
                                .table(self.table.get_table_name().expect("Checked above").clone())
                                .add_column(column_def.to_owned()),
                        )
                        .await?;
                    } else {
                        db.execute(
                            TableAlterStatement::new()
                                .table(self.table.get_table_name().expect("Checked above").clone())
                                .rename_column(
                                    renamed_from.to_owned(),
                                    column_def.get_column_name(),
                                ),
                        )
                        .await?;
                    }
                    continue;
                };
                // The column already exists. Sync is non-destructive and will not alter it,
                // but warn on a type divergence so the change isn't silently ignored (#3106).
                if let (Some(desired), Some(current)) = (
                    column_def.get_column_type(),
                    existing_column.get_column_type(),
                ) {
                    let backend = db.get_database_backend();
                    let desired_sql = render_column_type(backend, desired);
                    let current_sql = render_column_type(backend, current);
                    if desired_sql != current_sql {
                        tracing::warn!(
                            "schema sync: column `{}`.`{}` is `{}` in the database but the entity \
                             defines `{}`; sync is non-destructive and will not alter it (apply the \
                             change with a migration)",
                            table_name.1.to_string(),
                            column_def.get_column_name(),
                            current_sql,
                            desired_sql,
                        );
                    }
                }
            }
            if db.get_database_backend() != DbBackend::Sqlite {
                for foreign_key in self.table.get_foreign_key_create_stmts().iter() {
                    let mut key_exists = false;
                    for existing_key in existing_table.stmt.get_foreign_key_create_stmts().iter() {
                        if compare_foreign_key(foreign_key, existing_key) {
                            key_exists = true;
                            break;
                        }
                    }
                    if !key_exists {
                        db.execute(foreign_key).await?;
                    }
                }
            }
        } else {
            db.execute(&self.table).await?;
        }
        for stmt in self.indexes.iter() {
            let mut has_index = false;
            if let Some(existing_table) = existing_table {
                for existing_index in existing_table.stmt.get_indexes() {
                    if !existing_table.is_partial(existing_index)
                        && existing_index.get_index_spec().get_column_names()
                            == stmt.get_index_spec().get_column_names()
                    {
                        has_index = true;
                        break;
                    }
                }
            }
            if !has_index {
                // shall we do alter table add constraint for unique index?
                let mut stmt = stmt.clone();
                stmt.if_not_exists();
                db.execute(&stmt).await?;
            }
        }
        for stmt in self.table_indexes.iter() {
            let has_index = existing_table.is_some_and(|existing_table| {
                existing_table
                    .stmt
                    .get_indexes()
                    .iter()
                    .any(|existing_index| same_index_name(existing_index, stmt))
            });
            if !has_index {
                let mut stmt = stmt.clone();
                stmt.if_not_exists();
                db.execute(&stmt).await?;
            }
        }
        if let Some(existing_table) = existing_table {
            // For columns with a column-level UNIQUE constraint (#[sea_orm(unique)]) that
            // already exist in the table but do not yet have a unique index, create one.
            for column_def in self.table.get_columns() {
                if column_def.get_column_spec().unique {
                    let col_name = column_def.get_column_name();
                    let col_exists = existing_table
                        .stmt
                        .get_columns()
                        .iter()
                        .any(|c| c.get_column_name() == col_name);
                    if !col_exists {
                        // Column is being added in this sync pass; the ALTER TABLE ADD COLUMN
                        // will include the UNIQUE inline, so no separate index needed.
                        continue;
                    }
                    let already_unique = existing_table.stmt.get_indexes().iter().any(|idx| {
                        if !idx.is_unique_key() || existing_table.is_partial(idx) {
                            return false;
                        }
                        let cols = idx.get_index_spec().get_column_names();
                        cols.len() == 1 && cols[0] == col_name
                    });
                    if !already_unique {
                        let table_name =
                            self.table.get_table_name().expect("table must have a name");
                        let table_ref = index_table_ref(table_name.clone(), db_backend);
                        db.execute(
                            Index::create()
                                .name(format!("idx-{}-{col_name}", table_name.sea_orm_table()))
                                .table(table_ref)
                                .col(col_name.into_iden())
                                .unique()
                                .if_not_exists(),
                        )
                        .await?;
                    }
                }
            }
        }
        if let Some(existing_table) = existing_table {
            // find all unique keys from existing table
            // if it no longer exist in new schema, drop it
            for existing_index in existing_table.stmt.get_indexes() {
                if existing_index.is_unique_key() {
                    let mut has_index = false;
                    let is_partial = existing_table.is_partial(existing_index);
                    for stmt in self.indexes.iter() {
                        if !is_partial
                            && existing_index.get_index_spec().get_column_names()
                                == stmt.get_index_spec().get_column_names()
                        {
                            has_index = true;
                            break;
                        }
                    }
                    // A declared table-level unique index is kept by name.
                    if self
                        .table_indexes
                        .iter()
                        .any(|stmt| same_index_name(existing_index, stmt))
                    {
                        has_index = true;
                    }
                    // Also check if the unique index corresponds to a column-level UNIQUE
                    // constraint (from #[sea_orm(unique)]). These are embedded in the CREATE
                    // TABLE column definition and not tracked in self.indexes, so we must not
                    // try to drop them during sync.
                    if !has_index && !is_partial {
                        let index_cols = existing_index.get_index_spec().get_column_names();
                        if index_cols.len() == 1 {
                            for column_def in self.table.get_columns() {
                                if column_def.get_column_name() == index_cols[0]
                                    && column_def.get_column_spec().unique
                                {
                                    has_index = true;
                                    break;
                                }
                            }
                        }
                    }
                    if !has_index
                        && let Some(drop_existing) = existing_index
                            .get_index_spec()
                            .get_name()
                            .map(|s| s.to_owned())
                    {
                        // On PostgreSQL, unique indexes created via column-level UNIQUE
                        // (e.g. ADD COLUMN ... UNIQUE) are backed by a named constraint.
                        // DROP INDEX fails on constraint-owned indexes, and DROP CONSTRAINT
                        // fails on those created with CREATE UNIQUE INDEX.
                        if db_backend == DbBackend::Postgres
                            && Box::pin(is_unique_constraint(
                                db,
                                self.schema_name
                                    .as_deref()
                                    .unwrap_or(&existing.current_schema),
                                &table_name.1.to_string(),
                                &drop_existing,
                            ))
                            .await?
                        {
                            db.execute(
                                TableAlterStatement::new()
                                    .table(
                                        self.table.get_table_name().expect("Checked above").clone(),
                                    )
                                    .drop_constraint(drop_existing),
                            )
                            .await?;
                        } else {
                            // MySQL requires `DROP INDEX <name> ON <table>`; without the
                            // target table the statement is a syntax error.
                            let table_ref = index_table_ref(
                                self.table.get_table_name().expect("Checked above").clone(),
                                db_backend,
                            );
                            db.execute(
                                sea_query::Index::drop()
                                    .name(drop_existing)
                                    .table(table_ref),
                            )
                            .await?;
                        }
                    }
                }
            }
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
        for (i, stmt) in self
            .indexes
            .iter()
            .chain(self.table_indexes.iter())
            .enumerate()
        {
            if i > 0 {
                write!(f, ", ")?;
            }
            write!(f, "{:?}", backend.build(stmt).to_string())?;
        }
        write!(f, " ]")?;
        write!(f, " }}")
    }
}

/// Whether a PostgreSQL unique index is owned by a constraint of the same name.
async fn is_unique_constraint<C: ConnectionTrait>(
    db: &C,
    schema: &str,
    table: &str,
    name: &str,
) -> Result<bool, DbErr> {
    let constraint = db
        .query_one(
            sea_query::Query::select()
                .column("constraint_name")
                .from(("information_schema", "table_constraints"))
                .and_where(Expr::col("table_schema").eq(schema))
                .and_where(Expr::col("table_name").eq(table))
                .and_where(Expr::col("constraint_name").eq(name))
                .and_where(Expr::col("constraint_type").eq("UNIQUE")),
        )
        .await?;
    Ok(constraint.is_some())
}

fn same_index_name(existing: &IndexCreateStatement, declared: &IndexCreateStatement) -> bool {
    matches!(
        (existing.get_index_spec().get_name(), declared.get_index_spec().get_name()),
        (Some(existing), Some(declared)) if existing == declared
    )
}

/// Render a `ColumnType` to its backend-specific SQL type string. Used to compare an
/// entity's column type against the live database (equal renderings mean no divergence,
/// so e.g. SQLite `Integer`/`BigInteger` — both `integer` — don't false-alarm).
// Always compiled, like `EntitySchemaInfo::sync` which calls it.
#[allow(dead_code)]
fn render_column_type(backend: DbBackend, col_type: &sea_query::ColumnType) -> String {
    use sea_query::backend::TableBuilder;
    let mut sql = String::new();
    match backend {
        DbBackend::MySql => sea_query::MysqlQueryBuilder.prepare_column_type(col_type, &mut sql),
        DbBackend::Postgres => {
            sea_query::PostgresQueryBuilder.prepare_column_type(col_type, &mut sql)
        }
        DbBackend::Sqlite => sea_query::SqliteQueryBuilder.prepare_column_type(col_type, &mut sql),
    }
    sql
}

fn compare_foreign_key(a: &ForeignKeyCreateStatement, b: &ForeignKeyCreateStatement) -> bool {
    let a = a.get_foreign_key();
    let b = b.get_foreign_key();

    a.get_name() == b.get_name()
        || (a.get_ref_table() == b.get_ref_table()
            && a.get_columns() == b.get_columns()
            && a.get_ref_columns() == b.get_ref_columns())
}
