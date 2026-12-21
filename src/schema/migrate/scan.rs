//! Build [`Snapshot`]s from entities and from a live database.

use super::normalize::{normalize_default, normalize_type};
use super::snapshot::{Column, EnumId, EnumType, FkAction, ForeignKey, Index, Snapshot, Table};
use crate::schema::builder::table_id;
#[allow(unused_imports)]
use crate::{ConnectionTrait, DbBackend, DbErr, SchemaBuilder, TableId};
use sea_query::{IndexCreateStatement, TableCreateStatement};

/// What [`scan_database`] must never look at.
#[derive(Debug, Clone, Default)]
pub struct ScanOptions {
    /// Always includes the migration table.
    pub excluded_tables: Vec<TableId>,
    /// Postgres only.
    pub excluded_namespaces: Vec<String>,
}

impl ScanOptions {
    fn excludes(&self, table: &TableId) -> bool {
        self.excluded_tables.contains(table)
            || table
                .namespace
                .as_ref()
                .is_some_and(|ns| self.excluded_namespaces.contains(ns))
    }
}

/// Entity schema. `current_namespace` is folded to `None`.
pub fn scan_entities(builder: &SchemaBuilder, current_namespace: Option<&str>) -> Snapshot {
    let backend = builder.backend();
    let opts = builder.scan_options();
    let mut snapshot = Snapshot::new(backend);
    for entity in builder.entities() {
        let mut table = table_from_stmt(backend, entity.table(), current_namespace, false);
        if opts.excludes(&table.id) {
            continue;
        }
        table
            .indexes
            .extend(entity.indexes().iter().map(index_from_stmt));
        sort_indexes(&mut table.indexes);
        if backend == DbBackend::Postgres {
            if let Some(ns) = &table.id.namespace {
                snapshot.namespaces.insert(ns.clone());
            }
            for (name, variants) in entity.enum_defs() {
                let id = EnumId {
                    namespace: None,
                    name: name.clone(),
                };
                snapshot.enums.insert(
                    id.clone(),
                    EnumType {
                        id,
                        variants: variants.clone(),
                    },
                );
            }
        }
        snapshot.tables.insert(table.id.clone(), table);
    }
    snapshot
}

/// Connection's current namespace. `None` on SQLite.
#[allow(unreachable_code, unused_variables)] // SQLite-only builds
pub async fn current_namespace<C>(db: &C) -> Result<Option<String>, DbErr>
where
    C: ConnectionTrait,
{
    let expr: sea_query::Expr = match db.get_database_backend() {
        #[cfg(feature = "sqlx-mysql")]
        DbBackend::MySql => {
            use sea_schema::probe::SchemaProbe;
            sea_schema::mysql::MySql::get_current_schema()
        }
        #[cfg(feature = "sqlx-postgres")]
        DbBackend::Postgres => {
            use sea_schema::probe::SchemaProbe;
            sea_schema::postgres::Postgres::get_current_schema()
        }
        _ => return Ok(None),
    };
    let row = db
        .query_one(sea_query::SelectStatement::new().expr(expr))
        .await?
        .ok_or_else(|| DbErr::RecordNotFound("Can't get current namespace".into()))?;
    Ok(Some(row.try_get_by_index(0)?))
}

/// Live schema. `entities` limits which MySQL databases are scanned.
#[allow(unused_variables, unused_mut)] // single-backend builds
pub async fn scan_database<C>(
    db: &C,
    entities: &Snapshot,
    opts: &ScanOptions,
) -> Result<Snapshot, DbErr>
where
    C: ConnectionTrait + sea_schema::Connection,
{
    let backend = db.get_database_backend();
    let current = current_namespace(db).await?;
    let mut snapshot = Snapshot::new(backend);
    let mut add_table = |snapshot: &mut Snapshot, table: Table| {
        if !opts.excludes(&table.id) {
            snapshot.tables.insert(table.id.clone(), table);
        }
    };

    match backend {
        #[cfg(feature = "sqlx-mysql")]
        DbBackend::MySql => {
            use sea_schema::mysql::discovery::SchemaDiscovery;
            let current =
                current.ok_or_else(|| DbErr::Custom("No current MySQL database".into()))?;
            let mut namespaces: Vec<&str> = vec![current.as_str()];
            namespaces.extend(
                entities
                    .tables
                    .keys()
                    .filter_map(|t| t.namespace.as_deref()),
            );
            namespaces.sort_unstable();
            namespaces.dedup();
            for ns in namespaces {
                let schema = SchemaDiscovery::new_no_exec(ns)
                    .discover_with(db)
                    .await
                    .map_err(|err| DbErr::Query(crate::RuntimeErr::SqlxError(err.into())))?;
                for def in &schema.tables {
                    let stmt = qualify(def.write(), ns);
                    add_table(
                        &mut snapshot,
                        table_from_stmt(backend, &stmt, Some(&current), true),
                    );
                }
            }
        }
        #[cfg(feature = "sqlx-postgres")]
        DbBackend::Postgres => {
            use sea_schema::postgres::discovery::SchemaDiscovery;
            let current =
                current.ok_or_else(|| DbErr::Custom("No current Postgres schema".into()))?;
            // Unlike is MySQL every non-system namespace (unless skipped using exclude) is
            // scanned, so orphan tables anywhere are dropped.
            let mut namespaces = pg_list_namespaces(db, &opts.excluded_namespaces).await?;
            namespaces.sort_unstable();
            for ns in &namespaces {
                let ns_id = (ns != &current).then(|| ns.clone());
                if let Some(ns) = &ns_id {
                    snapshot.namespaces.insert(ns.clone());
                }
                let schema = SchemaDiscovery::new_no_exec(ns)
                    .discover_with(db)
                    .await
                    .map_err(|err| DbErr::Query(crate::RuntimeErr::SqlxError(err.into())))?;
                let mut indexes = pg_indexes(db, ns).await?;
                let fk_targets = pg_fk_target_namespaces(db, ns).await?;
                for def in &schema.tables {
                    let stmt = qualify(def.write(), ns);
                    let mut table = table_from_stmt(backend, &stmt, Some(&current), true);
                    table.indexes = indexes.remove(&def.info.name).unwrap_or_default();
                    sort_indexes(&mut table.indexes);
                    for fk in &mut table.foreign_keys {
                        let key = (def.info.name.clone(), fk.name.clone().unwrap_or_default());
                        if let Some(target) = fk_targets.get(&key) {
                            fk.ref_table.namespace = (target != &current).then(|| target.clone());
                        }
                    }
                    add_table(&mut snapshot, table);
                }
                for def in &schema.enums {
                    let id = EnumId {
                        namespace: ns_id.clone(),
                        name: def.typename.clone(),
                    };
                    snapshot.enums.insert(
                        id.clone(),
                        EnumType {
                            id,
                            variants: def.values.clone(),
                        },
                    );
                }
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
            for def in &schema.tables {
                add_table(
                    &mut snapshot,
                    table_from_stmt(backend, &def.write(), None, true),
                );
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
            for def in &schema.tables {
                add_table(
                    &mut snapshot,
                    table_from_stmt(backend, &def.write(), None, true),
                );
            }
        }
        #[allow(unreachable_patterns)]
        other => {
            return Err(DbErr::BackendNotSupported {
                db: other.as_str(),
                ctx: "scan_database",
            });
        }
    }
    Ok(snapshot)
}

/// Qualify a discovered (always unqualified) table with its namespace.
#[cfg(any(feature = "sqlx-postgres", feature = "sqlx-mysql"))]
fn qualify(mut stmt: TableCreateStatement, ns: &str) -> TableCreateStatement {
    use sea_query::{IntoTableRef, TableName, TableRef};
    if let Some(TableRef::Table(TableName(_, table), _)) = stmt.get_table_name().cloned() {
        stmt.table((ns.to_owned(), table).into_table_ref());
    }
    stmt
}

fn fold_namespace(id: TableId, current: Option<&str>) -> TableId {
    match (&id.namespace, current) {
        (Some(ns), Some(current)) if ns == current => TableId::new(id.name),
        _ => id,
    }
}

/// `live`: unqualified FK targets inherit the table's namespace (sea-schema drops it;
/// Postgres corrects it afterwards).
fn table_from_stmt(
    backend: DbBackend,
    stmt: &TableCreateStatement,
    current: Option<&str>,
    live: bool,
) -> Table {
    let id = fold_namespace(table_id(stmt), current);

    let mut primary_key: Vec<String> = stmt
        .get_columns()
        .iter()
        .filter(|c| c.get_column_spec().primary_key)
        .map(|c| c.get_column_name())
        .collect();
    let mut indexes = Vec::new();
    for idx in stmt.get_indexes() {
        if idx.is_primary_key() {
            primary_key = idx.get_index_spec().get_column_names();
        } else {
            indexes.push(index_from_stmt(idx));
        }
    }

    let columns = stmt
        .get_columns()
        .iter()
        .map(|def| {
            let spec = def.get_column_spec();
            let name = def.get_column_name();
            if spec.unique {
                indexes.push(Index {
                    name: None,
                    columns: vec![name.clone()],
                    unique: true,
                    is_constraint: false,
                });
            }
            Column {
                ty: normalize_type(
                    backend,
                    def.get_column_type()
                        .expect("column built from entity or discovery has a type"),
                ),
                nullable: spec.nullable != Some(false) && !primary_key.contains(&name),
                default: spec.default.as_ref().map(|e| normalize_default(backend, e)),
                auto_increment: spec.auto_increment,
                renamed_from: spec.comment.as_deref().and_then(parse_renamed_from),
                def: def.clone(),
                name,
            }
        })
        .collect();

    let foreign_keys: Vec<ForeignKey> = stmt
        .get_foreign_key_create_stmts()
        .iter()
        .map(|fk| {
            let fk = fk.get_foreign_key();
            let mut ref_table = TableId::from_table_ref(
                fk.get_ref_table()
                    .expect("foreign key built from entity or discovery has a target"),
            );
            if live && ref_table.namespace.is_none() {
                ref_table.namespace = id.namespace.clone();
            }
            ForeignKey {
                name: fk.get_name().map(str::to_owned),
                columns: fk.get_columns(),
                ref_table: fold_namespace(ref_table, current),
                ref_columns: fk.get_ref_columns(),
                on_delete: FkAction::from_sea(fk.get_on_delete()),
                on_update: FkAction::from_sea(fk.get_on_update()),
            }
        })
        .collect();

    let checks = stmt
        .get_columns()
        .iter()
        .filter(|c| c.get_column_spec().check.is_some())
        .map(|c| c.get_column_name())
        .collect();

    // MySQL creates an index named after each FK
    if live && backend == DbBackend::MySql {
        indexes.retain(|idx: &Index| {
            idx.unique
                || !foreign_keys
                    .iter()
                    .any(|fk: &ForeignKey| fk.name == idx.name)
        });
    }
    sort_indexes(&mut indexes);
    Table {
        id,
        columns,
        primary_key,
        foreign_keys,
        indexes,
        checks,
    }
}

fn index_from_stmt(idx: &IndexCreateStatement) -> Index {
    Index {
        name: idx.get_index_spec().get_name().map(str::to_owned),
        columns: idx.get_index_spec().get_column_names(),
        unique: idx.is_unique_key(),
        is_constraint: false,
    }
}

/// Sort and drop duplicates (same columns + uniqueness), keeping named ones.
fn sort_indexes(indexes: &mut Vec<Index>) {
    indexes.sort_by(|a, b| a.cmp(b).then(b.name.is_some().cmp(&a.name.is_some())));
    indexes.dedup();
}

/// `renamed_from "x"` marker that entity building stores in the column comment.
fn parse_renamed_from(comment: &str) -> Option<String> {
    let (_, rest) = comment.rsplit_once("renamed_from \"")?;
    let (from, _) = rest.split_once('"')?;
    Some(from.to_owned())
}

/// Non-system namespaces, minus `excluded`.
#[cfg(feature = "sqlx-postgres")]
async fn pg_list_namespaces<C: ConnectionTrait>(
    db: &C,
    excluded: &[String],
) -> Result<Vec<String>, DbErr> {
    let rows = db
        .query_all_raw(crate::Statement::from_string(
            DbBackend::Postgres,
            "SELECT nspname FROM pg_catalog.pg_namespace \
             WHERE nspname NOT IN ('pg_catalog', 'information_schema', 'pg_toast') \
             AND nspname NOT LIKE 'pg_temp_%' AND nspname NOT LIKE 'pg_toast_temp_%'",
        ))
        .await?;
    let mut namespaces = Vec::new();
    for row in rows {
        let ns: String = row.try_get_by_index(0)?;
        if !excluded.contains(&ns) {
            namespaces.push(ns);
        }
    }
    Ok(namespaces)
}

/// FK target namespace by (table, constraint name), for tables in `ns`.
#[cfg(feature = "sqlx-postgres")]
async fn pg_fk_target_namespaces<C: ConnectionTrait>(
    db: &C,
    ns: &str,
) -> Result<std::collections::BTreeMap<(String, String), String>, DbErr> {
    let rows = db
        .query_all_raw(crate::Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT t.relname, con.conname, rn.nspname \
             FROM pg_catalog.pg_constraint con \
             JOIN pg_catalog.pg_class t ON t.oid = con.conrelid \
             JOIN pg_catalog.pg_namespace n ON n.oid = t.relnamespace \
             JOIN pg_catalog.pg_class r ON r.oid = con.confrelid \
             JOIN pg_catalog.pg_namespace rn ON rn.oid = r.relnamespace \
             WHERE con.contype = 'f' AND n.nspname = $1",
            [ns.into()],
        ))
        .await?;
    rows.iter()
        .map(|row| {
            Ok((
                (row.try_get_by_index(0)?, row.try_get_by_index(1)?),
                row.try_get_by_index(2)?,
            ))
        })
        .collect()
}

/// Non-primary, plain-column, non-partial indexes of every table in `ns`, by table name.
/// sea-schema reports only unique ones and can't tell constraints from indexes.
#[cfg(feature = "sqlx-postgres")]
async fn pg_indexes<C: ConnectionTrait>(
    db: &C,
    ns: &str,
) -> Result<std::collections::BTreeMap<String, Vec<Index>>, DbErr> {
    let rows = db
        .query_all_raw(crate::Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT t.relname, i.relname, ix.indisunique, \
                    EXISTS (SELECT 1 FROM pg_catalog.pg_constraint con \
                            WHERE con.conindid = ix.indexrelid AND con.conrelid = t.oid \
                            AND con.contype = 'u'), \
                    a.attname \
             FROM pg_catalog.pg_index ix \
             JOIN pg_catalog.pg_class t ON t.oid = ix.indrelid \
             JOIN pg_catalog.pg_namespace n ON n.oid = t.relnamespace \
             JOIN pg_catalog.pg_class i ON i.oid = ix.indexrelid \
             CROSS JOIN LATERAL unnest(ix.indkey) WITH ORDINALITY AS k(attnum, ord) \
             JOIN pg_catalog.pg_attribute a ON a.attrelid = t.oid AND a.attnum = k.attnum \
             WHERE n.nspname = $1 AND NOT ix.indisprimary \
             AND ix.indexprs IS NULL AND ix.indpred IS NULL \
             ORDER BY t.relname, i.relname, k.ord",
            [ns.into()],
        ))
        .await?;
    let mut by_table: std::collections::BTreeMap<String, Vec<Index>> = Default::default();
    for row in rows {
        let table: String = row.try_get_by_index(0)?;
        let name: String = row.try_get_by_index(1)?;
        let column: String = row.try_get_by_index(4)?;
        let indexes = by_table.entry(table).or_default();
        match indexes.last_mut() {
            Some(last) if last.name.as_deref() == Some(name.as_str()) => last.columns.push(column),
            _ => indexes.push(Index {
                name: Some(name),
                columns: vec![column],
                unique: row.try_get_by_index(2)?,
                is_constraint: row.try_get_by_index(3)?,
            }),
        }
    }
    Ok(by_table)
}
