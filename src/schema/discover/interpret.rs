//! Phase 2: Interpret recorded schema changes into SQL statements and warnings.
//!
//! No assumptions are made: dropped/created pairs that may be a rename are
//! reported as [`Unresolved`] and their statements withheld until the caller
//! passes a [`Resolution`] for them.

use std::collections::{HashMap, HashSet};

use sea_query::{Alias, TableAlterStatement, extension::postgres::Type};

use super::changes::{
    ChangeId, ChangeSet, ColumnChange, ColumnChangeKind, ConstraintChangeKind, EnumChange,
    EnumChangeKind, TableChange, TableChangeKind,
};
use super::resolver;
use super::warning::{DiscoverWarning, WarningKind};
use crate::{DbBackend, DbErr, Statement, TableId};

/// SQL statement with [`ChangeId`] of the change it came from.
#[cfg_attr(docsrs, doc(cfg(feature = "schema-sync")))]
#[derive(Debug, Clone)]
pub struct PlannedStatement {
    /// The change this statement came from.
    pub id: ChangeId,
    /// The SQL to execute.
    pub stmt: Statement,
}

/// Result of interpreting recorded schema changes (Phase 2).
#[cfg_attr(docsrs, doc(cfg(feature = "schema-sync")))]
#[derive(Debug, Default)]
pub struct InterpretResult {
    /// SQL statements bringing database in sync with entities, minus withheld unresolved changes.
    pub statements: Vec<PlannedStatement>,
    /// Changes requiring manual attention.
    pub warnings: Vec<DiscoverWarning>,
    /// Possible renames without [`Resolution`]; their statements are withheld.
    pub unresolved: Vec<Unresolved>,
}

impl InterpretResult {
    /// Get just the SQL statements (without change IDs).
    pub fn sql_statements(&self) -> Vec<&Statement> {
        self.statements
            .iter()
            .map(|planned| &planned.stmt)
            .collect()
    }

    /// Exclude statements by [`ChangeId`].
    pub fn exclude(&mut self, ids: &HashSet<ChangeId>) {
        self.statements.retain(|planned| !ids.contains(&planned.id));
    }
}

/// Dropped object which may have been renamed to one of `candidates`.
#[cfg_attr(docsrs, doc(cfg(feature = "schema-sync")))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unresolved {
    /// Column dropped from `table`.
    Column {
        /// Table owning both columns.
        table: TableId,
        /// Dropped column.
        from: String,
        /// Nearby, type-compatible added columns.
        candidates: Vec<String>,
    },
    /// Table dropped.
    Table {
        /// Dropped table.
        from: TableId,
        /// Created tables with same columns.
        candidates: Vec<TableId>,
    },
    /// Enum type dropped.
    Enum {
        /// Dropped enum.
        from: String,
        /// Created enums with same variants.
        candidates: Vec<String>,
    },
}

/// Decision for one [`Unresolved`] item.
#[cfg_attr(docsrs, doc(cfg(feature = "schema-sync")))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolution {
    /// Rename to candidate at this index.
    Rename(usize),
    /// Not a rename: drop it and create candidates.
    Unrelated,
}

/// Unresolved item plus what's needed to resolve it.
struct Candidates {
    item: Unresolved,
    drop: ChangeId,
    creates: Vec<ChangeId>,
    /// Rename statements per candidate.
    renames: Vec<Vec<Statement>>,
}

impl Candidates {
    /// `None` when nothing matched.
    fn new<T>(
        drop: ChangeId,
        matches: Vec<(ChangeId, T, Vec<Statement>)>,
        item: impl FnOnce(Vec<T>) -> Unresolved,
    ) -> Option<Self> {
        if matches.is_empty() {
            return None;
        }
        let mut creates = Vec::new();
        let mut names = Vec::new();
        let mut renames = Vec::new();
        for (id, name, stmts) in matches {
            creates.push(id);
            names.push(name);
            renames.push(stmts);
        }
        Some(Self {
            item: item(names),
            drop,
            creates,
            renames,
        })
    }
}

/// Statements in emission order, with resolutions applied.
#[derive(Default)]
struct Plan {
    /// Create change -> rename statements emitted in its place.
    renames: HashMap<ChangeId, Vec<Statement>>,
    /// Renamed drops and withheld unresolved changes.
    skip: HashSet<ChangeId>,
    statements: Vec<PlannedStatement>,
}

impl Plan {
    fn emit(&mut self, id: ChangeId, stmt: &Statement) {
        if let Some(stmts) = self.renames.remove(&id) {
            self.statements
                .extend(stmts.into_iter().map(|stmt| PlannedStatement { id, stmt }));
        } else if !self.skip.contains(&id) {
            self.statements.push(PlannedStatement {
                id,
                stmt: stmt.clone(),
            });
        }
    }
}

/// Phase 2: Interpret recorded changes into SQL statements and warnings.
///
/// `resolutions` is keyed by index into [`InterpretResult::unresolved`] as returned
/// with no resolutions. Unresolved items without resolution stay unresolved.
pub fn interpret(
    change_set: &ChangeSet,
    db_backend: DbBackend,
    resolutions: &HashMap<usize, Resolution>,
) -> Result<InterpretResult, DbErr> {
    let mut candidates = enum_candidates(&change_set.enums, db_backend);
    candidates.extend(table_candidates(&change_set.tables, db_backend));
    candidates.extend(column_candidates(&change_set.columns, db_backend));

    if let Some(i) = resolutions.keys().find(|&&i| i >= candidates.len()) {
        return Err(DbErr::Custom(format!("No unresolved change at index {i}")));
    }

    let mut result = InterpretResult::default();
    let mut plan = Plan::default();
    for (i, c) in candidates.into_iter().enumerate() {
        match resolutions.get(&i) {
            None => {
                plan.skip.insert(c.drop);
                plan.skip.extend(c.creates);
                result.unresolved.push(c.item);
            }
            Some(Resolution::Unrelated) => {}
            Some(&Resolution::Rename(k)) => {
                let (Some(&create), Some(stmts)) = (c.creates.get(k), c.renames.into_iter().nth(k))
                else {
                    return Err(DbErr::Custom(format!(
                        "Unresolved change {i} has no candidate {k}"
                    )));
                };
                if plan.renames.insert(create, stmts).is_some() {
                    return Err(DbErr::Custom(format!(
                        "Unresolved change {i}: candidate {k} already chosen by another rename"
                    )));
                }
                plan.skip.insert(c.drop);
            }
        }
    }

    // Indexes of withheld or renamed table creates go with them
    for cc in &change_set.constraints {
        if let ConstraintChangeKind::AddIndex {
            table_create: Some(t),
            ..
        } = &cc.kind
            && (plan.skip.contains(t) || plan.renames.contains_key(t))
        {
            plan.skip.insert(cc.id);
        }
    }

    result.warnings = warnings(change_set, &plan);

    // Ordered to satisfy FK / type constraints:
    // 1. CREATE SCHEMA
    // 2. CREATE / RENAME TYPE  — before tables referencing it
    // 3. CREATE / RENAME / MOVE TABLE — parents first (ChangeSet recording order)
    // 4. ADD / RENAME COLUMN
    // 5. ADD FK / INDEX / UNIQUE
    // 6. DROP FK / UNIQUE
    // 7. DROP COLUMN
    // 8. DROP TABLE — children first (ChangeSet recording order)
    // 9. DROP TYPE  — after tables referencing it are gone
    for sc in &change_set.schemas {
        plan.emit(sc.id, &sc.stmt);
    }
    for ec in &change_set.enums {
        if let EnumChangeKind::Create { stmt, .. } = &ec.kind {
            plan.emit(ec.id, stmt);
        }
    }
    for tc in &change_set.tables {
        if let TableChangeKind::Create { stmt, .. } = &tc.kind {
            plan.emit(tc.id, stmt);
        }
    }
    for cc in &change_set.columns {
        if let ColumnChangeKind::Add { stmt, .. } | ColumnChangeKind::ExplicitRename { stmt, .. } =
            &cc.kind
        {
            plan.emit(cc.id, stmt);
        }
    }
    for cc in &change_set.constraints {
        if let ConstraintChangeKind::AddForeignKey { stmt }
        | ConstraintChangeKind::AddIndex { stmt, .. }
        | ConstraintChangeKind::AddUniqueConstraint { stmt, .. } = &cc.kind
        {
            plan.emit(cc.id, stmt);
        }
    }
    for cc in &change_set.constraints {
        if let ConstraintChangeKind::DropForeignKey { stmt, .. }
        | ConstraintChangeKind::DropUniqueConstraint { stmt, .. } = &cc.kind
        {
            plan.emit(cc.id, stmt);
        }
    }
    for cc in &change_set.columns {
        if let ColumnChangeKind::Drop { stmt, .. } = &cc.kind {
            plan.emit(cc.id, stmt);
        }
    }
    for tc in &change_set.tables {
        if let TableChangeKind::Drop { table, .. } = &tc.kind {
            let stmt = db_backend.build(
                sea_query::Table::drop()
                    .table(table.to_table_ref())
                    .if_exists(),
            );
            plan.emit(tc.id, &stmt);
        }
    }
    for ec in &change_set.enums {
        if let EnumChangeKind::Drop { stmt, .. } = &ec.kind {
            plan.emit(ec.id, stmt);
        }
    }

    result.statements = plan.statements;
    Ok(result)
}

/// Dropped enums paired with created enums of same variants.
fn enum_candidates(enums: &[EnumChange], db_backend: DbBackend) -> Vec<Candidates> {
    enums
        .iter()
        .filter_map(|ec| {
            let EnumChangeKind::Drop {
                name: from,
                variants,
                ..
            } = &ec.kind
            else {
                return None;
            };
            let matches = enums
                .iter()
                .filter_map(|c| match &c.kind {
                    EnumChangeKind::Create {
                        name: to,
                        variants: to_variants,
                        ..
                    } if !variants.is_empty() && variants == to_variants => {
                        let stmt = db_backend.build(
                            &Type::alter()
                                .name(Alias::new(from))
                                .rename_to(Alias::new(to)),
                        );
                        Some((c.id, to.clone(), vec![stmt]))
                    }
                    _ => None,
                })
                .collect();
            Candidates::new(ec.id, matches, |candidates| Unresolved::Enum {
                from: from.clone(),
                candidates,
            })
        })
        .collect()
}

/// Dropped tables paired with created tables of same column signature.
/// Schema moves only on Postgres, entities carry no `schema_name` elsewhere.
fn table_candidates(tables: &[TableChange], db_backend: DbBackend) -> Vec<Candidates> {
    tables
        .iter()
        .filter_map(|tc| {
            let TableChangeKind::Drop {
                table: from,
                columns,
            } = &tc.kind
            else {
                return None;
            };
            let matches = tables
                .iter()
                .filter_map(|c| match &c.kind {
                    TableChangeKind::Create {
                        table: to,
                        columns: to_columns,
                        ..
                    } if resolver::signatures_match(db_backend, columns, to_columns)
                        && (from.namespace == to.namespace || db_backend == DbBackend::Postgres) =>
                    {
                        Some((c.id, to.clone(), table_move_stmts(from, to, db_backend)))
                    }
                    _ => None,
                })
                .collect();
            Candidates::new(tc.id, matches, |candidates| Unresolved::Table {
                from: from.clone(),
                candidates,
            })
        })
        .collect()
}

/// Dropped columns paired with nearby, type-compatible added columns of same table.
fn column_candidates(columns: &[ColumnChange], db_backend: DbBackend) -> Vec<Candidates> {
    columns
        .iter()
        .filter_map(|cc| {
            let ColumnChangeKind::Drop {
                column: from,
                index,
                column_type,
                ..
            } = &cc.kind
            else {
                return None;
            };
            let matches = columns
                .iter()
                .filter(|c| c.table == cc.table)
                .filter_map(|c| match &c.kind {
                    ColumnChangeKind::Add {
                        column: to,
                        index: to_index,
                        column_type: to_type,
                        ..
                    } if resolver::column_candidate(
                        *index,
                        column_type.as_ref(),
                        *to_index,
                        to_type.as_ref(),
                    ) =>
                    {
                        let stmt = db_backend.build(
                            TableAlterStatement::new()
                                .table(cc.table.to_table_ref())
                                .rename_column(from.clone(), to.clone()),
                        );
                        Some((c.id, to.clone(), vec![stmt]))
                    }
                    _ => None,
                })
                .collect();
            Candidates::new(cc.id, matches, |candidates| Unresolved::Column {
                table: cc.table.clone(),
                from: from.clone(),
                candidates,
            })
        })
        .collect()
}

/// RENAME and/or SET SCHEMA moving table `from` to `to`.
fn table_move_stmts(from: &TableId, to: &TableId, db_backend: DbBackend) -> Vec<Statement> {
    let mut stmts = Vec::new();
    // Rename first, so SET SCHEMA addresses new name in old schema
    let mut renamed = from.clone();
    if from.name != to.name {
        stmts.push(db_backend.build(
            sea_query::Table::rename().table(from.to_table_ref(), Alias::new(to.name.clone())),
        ));
        renamed = from.renamed(&to.name);
    }
    if from.namespace != to.namespace {
        stmts.push(postgres_set_schema_stmt(&renamed, to.namespace.as_deref()));
    }
    stmts
}

/// Quote a Postgres identifier, doubling embedded quotes.
fn quote_pg_ident(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

/// Build `ALTER TABLE ... SET SCHEMA ...` — Postgres-only, no [`sea_query`]
/// statement builder covers it. `None` means the default `public` schema.
fn postgres_set_schema_stmt(table: &TableId, new_schema: Option<&str>) -> Statement {
    let table_sql = match &table.namespace {
        Some(schema) => format!("{}.{}", quote_pg_ident(schema), quote_pg_ident(&table.name)),
        None => quote_pg_ident(&table.name),
    };
    let schema_sql = quote_pg_ident(new_schema.unwrap_or("public"));
    Statement::from_string(
        DbBackend::Postgres,
        format!("ALTER TABLE {table_sql} SET SCHEMA {schema_sql}"),
    )
}

fn warnings(change_set: &ChangeSet, plan: &Plan) -> Vec<DiscoverWarning> {
    let mut warnings = Vec::new();
    for cc in &change_set.columns {
        let table_name = &cc.table;
        let (kind, message) = match &cc.kind {
            ColumnChangeKind::Add {
                column,
                is_not_null: true,
                has_default: false,
                ..
            } if !plan.renames.contains_key(&cc.id) => (
                WarningKind::NotNullNoDefault,
                format!(
                    "Column '{table_name}.{column}' is NOT NULL with no default value. \
                     Existing rows will need data populated before or during this migration.",
                ),
            ),
            ColumnChangeKind::CheckConstraintPresent { column } => (
                WarningKind::CheckConstraintDiff,
                format!(
                    "Column '{table_name}.{column}' has a CHECK constraint in entity definition. \
                     CHECK constraints cannot be automatically diffed — verify manually.",
                ),
            ),
            ColumnChangeKind::TypeMismatch {
                column,
                existing_type,
                new_type,
            } => (
                WarningKind::ColumnTypeMismatch,
                format!(
                    "Column '{table_name}.{column}' has type {existing_type:?} in the \
                     database but is declared as {new_type:?} in the entity. This is left \
                     untouched — apply the change via a migration.",
                ),
            ),
            _ => continue,
        };
        warnings.push(DiscoverWarning {
            kind,
            message,
            related_changes: vec![cc.id],
        });
    }
    for ec in &change_set.enums {
        if let EnumChangeKind::VariantChange { name, .. } = &ec.kind {
            warnings.push(DiscoverWarning {
                kind: WarningKind::EnumVariantChange,
                message: format!(
                    "Enum type '{name}' has changed variants. Adding variants requires \
                     `ALTER TYPE ... ADD VALUE`; removing variants requires type recreation. \
                     This migration must be written manually.",
                ),
                related_changes: vec![ec.id],
            });
        }
    }
    warnings
}

#[cfg(test)]
mod tests {
    use super::super::changes::ColumnSignature;
    use super::*;
    use sea_query::{ColumnType, StringLen};

    fn person() -> TableId {
        TableId::qualified("test", "person")
    }

    fn other_person() -> TableId {
        TableId::qualified("test1", "person")
    }

    fn string() -> Option<ColumnType> {
        Some(ColumnType::String(StringLen::None))
    }

    fn record_add(change_set: &mut ChangeSet, table: TableId, column: &str, index: usize) {
        let stmt = DbBackend::Postgres.build(
            TableAlterStatement::new()
                .table(table.to_table_ref())
                .add_column(sea_query::ColumnDef::new(Alias::new(column)).string()),
        );
        change_set.record_column(
            table,
            ColumnChangeKind::Add {
                column: column.to_string(),
                index,
                column_type: string(),
                is_not_null: false,
                has_default: false,
                stmt,
            },
        );
    }

    fn record_drop(change_set: &mut ChangeSet, table: TableId, column: &str, index: usize) {
        let stmt = DbBackend::Postgres.build(
            TableAlterStatement::new()
                .table(table.to_table_ref())
                .drop_column(Alias::new(column)),
        );
        change_set.record_column(
            table,
            ColumnChangeKind::Drop {
                column: column.to_string(),
                index,
                column_type: string(),
                stmt,
            },
        );
    }

    fn person_columns() -> Vec<ColumnSignature> {
        vec![
            ColumnSignature {
                name: "name".to_string(),
                column_type: string(),
            },
            ColumnSignature {
                name: "gender".to_string(),
                column_type: Some(ColumnType::Text),
            },
        ]
    }

    fn record_table_create(change_set: &mut ChangeSet, table: TableId) {
        let stmt = DbBackend::Postgres.build(
            sea_query::Table::create()
                .table(table.to_table_ref())
                .col(sea_query::ColumnDef::new(Alias::new("name")).string()),
        );
        change_set.record_table(TableChangeKind::Create {
            table,
            stmt,
            columns: person_columns(),
        });
    }

    fn record_table_drop(change_set: &mut ChangeSet, table: TableId) {
        change_set.record_table(TableChangeKind::Drop {
            table,
            columns: person_columns(),
        });
    }

    fn run(
        change_set: &ChangeSet,
        db_backend: DbBackend,
        resolutions: &[(usize, Resolution)],
    ) -> Result<InterpretResult, DbErr> {
        interpret(
            change_set,
            db_backend,
            &resolutions.iter().copied().collect(),
        )
    }

    fn sql_all(result: &InterpretResult) -> String {
        result
            .statements
            .iter()
            .map(|planned| planned.stmt.sql.to_uppercase())
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn column_rename_set() -> ChangeSet {
        let mut change_set = ChangeSet::default();
        record_add(&mut change_set, person(), "name", 0);
        record_drop(&mut change_set, person(), "first_name", 0);
        change_set
    }

    /// Obvious 1:1 rename is still only reported, never applied.
    #[test]
    fn column_rename_unresolved_and_withheld() {
        let result = run(&column_rename_set(), DbBackend::Postgres, &[]).unwrap();

        assert_eq!(
            result.unresolved,
            vec![Unresolved::Column {
                table: person(),
                from: "first_name".to_string(),
                candidates: vec!["name".to_string()],
            }]
        );
        assert!(result.statements.is_empty(), "{}", sql_all(&result));
    }

    #[test]
    fn column_rename_resolved_keeps_schema_qualifier() {
        let result = run(
            &column_rename_set(),
            DbBackend::Postgres,
            &[(0, Resolution::Rename(0))],
        )
        .unwrap();

        assert!(result.unresolved.is_empty());
        assert_eq!(result.statements.len(), 1);
        let sql = &result.statements[0].stmt.sql;
        assert!(sql.contains("RENAME COLUMN"), "{sql}");
        assert!(sql.contains(r#""test"."person""#), "{sql}");
    }

    #[test]
    fn column_unrelated_drops_and_adds() {
        let result = run(
            &column_rename_set(),
            DbBackend::Postgres,
            &[(0, Resolution::Unrelated)],
        )
        .unwrap();

        let sql = sql_all(&result);
        assert!(sql.contains("ADD COLUMN"), "{sql}");
        assert!(sql.contains("DROP COLUMN"), "{sql}");
        assert!(!sql.contains("RENAME"), "{sql}");
    }

    #[test]
    fn same_table_name_different_schemas_not_paired() {
        let mut change_set = ChangeSet::default();
        record_drop(&mut change_set, person(), "first_name", 0);
        record_add(&mut change_set, other_person(), "name", 0);

        let result = run(&change_set, DbBackend::Postgres, &[]).unwrap();

        assert!(result.unresolved.is_empty(), "{:?}", result.unresolved);
        assert_eq!(result.statements.len(), 2);
    }

    #[test]
    fn candidate_cannot_be_chosen_twice() {
        let mut change_set = ChangeSet::default();
        record_add(&mut change_set, person(), "name", 0);
        record_drop(&mut change_set, person(), "first_name", 0);
        record_drop(&mut change_set, person(), "last_name", 1);

        let result = run(&change_set, DbBackend::Postgres, &[]).unwrap();
        assert_eq!(result.unresolved.len(), 2);

        let err = run(
            &change_set,
            DbBackend::Postgres,
            &[(0, Resolution::Rename(0)), (1, Resolution::Rename(0))],
        );
        assert!(err.is_err());
    }

    /// Add shared by an undecided item stays withheld.
    #[test]
    fn shared_candidate_withheld_until_all_decided() {
        let mut change_set = ChangeSet::default();
        record_add(&mut change_set, person(), "name", 0);
        record_drop(&mut change_set, person(), "first_name", 0);
        record_drop(&mut change_set, person(), "last_name", 1);

        let result = run(
            &change_set,
            DbBackend::Postgres,
            &[(0, Resolution::Unrelated)],
        )
        .unwrap();

        assert_eq!(result.unresolved.len(), 1);
        let sql = sql_all(&result);
        assert!(!sql.contains("ADD COLUMN"), "{sql}");
        assert!(sql.contains(r#"DROP COLUMN "FIRST_NAME""#), "{sql}");
    }

    #[test]
    fn invalid_resolution_rejected() {
        let change_set = column_rename_set();
        assert!(
            run(
                &change_set,
                DbBackend::Postgres,
                &[(1, Resolution::Unrelated)]
            )
            .is_err()
        );
        assert!(
            run(
                &change_set,
                DbBackend::Postgres,
                &[(0, Resolution::Rename(1))]
            )
            .is_err()
        );
    }

    #[test]
    fn table_rename_unresolved_then_resolved() {
        let mut change_set = ChangeSet::default();
        record_table_create(&mut change_set, TableId::new("post1"));
        record_table_drop(&mut change_set, TableId::new("post"));

        let result = run(&change_set, DbBackend::MySql, &[]).unwrap();
        assert_eq!(
            result.unresolved,
            vec![Unresolved::Table {
                from: TableId::new("post"),
                candidates: vec![TableId::new("post1")],
            }]
        );
        assert!(result.statements.is_empty());

        let result = run(&change_set, DbBackend::MySql, &[(0, Resolution::Rename(0))]).unwrap();
        let sql = sql_all(&result);
        assert_eq!(result.statements.len(), 1, "{sql}");
        assert!(sql.contains("RENAME"), "{sql}");

        let result = run(&change_set, DbBackend::MySql, &[(0, Resolution::Unrelated)]).unwrap();
        let sql = sql_all(&result);
        assert!(sql.contains("CREATE TABLE"), "{sql}");
        assert!(sql.contains("DROP TABLE"), "{sql}");
    }

    /// New table's indexes follow its create: withheld, dropped on rename, kept when unrelated.
    #[test]
    fn new_table_indexes_follow_create() {
        let mut change_set = ChangeSet::default();
        record_table_create(&mut change_set, TableId::new("post1"));
        let create_id = change_set.tables[0].id;
        change_set.record_constraint(
            "post1".to_string(),
            ConstraintChangeKind::AddIndex {
                stmt: Statement::from_string(DbBackend::MySql, "CREATE INDEX idx"),
                table_create: Some(create_id),
            },
        );
        record_table_drop(&mut change_set, TableId::new("post"));

        let has_index = |resolutions: &[(usize, Resolution)]| {
            sql_all(&run(&change_set, DbBackend::MySql, resolutions).unwrap())
                .contains("CREATE INDEX")
        };
        assert!(!has_index(&[]));
        assert!(!has_index(&[(0, Resolution::Rename(0))]));
        assert!(has_index(&[(0, Resolution::Unrelated)]));
    }

    #[test]
    fn table_rename_and_schema_move() {
        let mut change_set = ChangeSet::default();
        record_table_create(&mut change_set, TableId::qualified("test", "person2"));
        record_table_drop(&mut change_set, other_person());

        let result = run(
            &change_set,
            DbBackend::Postgres,
            &[(0, Resolution::Rename(0))],
        )
        .unwrap();

        assert_eq!(result.statements.len(), 2);
        let sql = sql_all(&result);
        assert!(sql.contains("RENAME"), "{sql}");
        assert!(sql.contains(r#"SET SCHEMA "TEST""#), "{sql}");
    }

    /// Schema moves are Postgres-only.
    #[test]
    fn schema_move_not_paired_outside_postgres() {
        let mut change_set = ChangeSet::default();
        record_table_create(&mut change_set, person());
        record_table_drop(&mut change_set, other_person());

        let result = run(&change_set, DbBackend::MySql, &[]).unwrap();
        assert!(result.unresolved.is_empty());
    }

    #[test]
    fn table_different_columns_not_paired() {
        let mut change_set = ChangeSet::default();
        record_table_create(&mut change_set, TableId::new("post1"));
        change_set.record_table(TableChangeKind::Drop {
            table: TableId::new("post"),
            columns: vec![ColumnSignature {
                name: "id".to_string(),
                column_type: Some(ColumnType::Integer),
            }],
        });

        let result = run(&change_set, DbBackend::Postgres, &[]).unwrap();
        assert!(result.unresolved.is_empty());
        let sql = sql_all(&result);
        assert!(sql.contains("CREATE TABLE"), "{sql}");
        assert!(sql.contains("DROP TABLE"), "{sql}");
    }

    #[test]
    fn enum_rename_unresolved_then_resolved() {
        let variants = vec!["low".to_string(), "high".to_string()];
        let mut change_set = ChangeSet::default();
        change_set.record_enum_create(
            "status".to_string(),
            variants.clone(),
            Statement::from_string(DbBackend::Postgres, "CREATE TYPE status"),
        );
        change_set.record_enum(EnumChangeKind::Drop {
            name: "priority".to_string(),
            variants,
            stmt: Statement::from_string(DbBackend::Postgres, "DROP TYPE priority"),
        });

        let result = run(&change_set, DbBackend::Postgres, &[]).unwrap();
        assert_eq!(
            result.unresolved,
            vec![Unresolved::Enum {
                from: "priority".to_string(),
                candidates: vec!["status".to_string()],
            }]
        );
        assert!(result.statements.is_empty());

        let result = run(
            &change_set,
            DbBackend::Postgres,
            &[(0, Resolution::Rename(0))],
        )
        .unwrap();
        assert_eq!(result.statements.len(), 1);
        assert_eq!(
            result.statements[0].stmt.sql,
            r#"ALTER TYPE "priority" RENAME TO "status""#
        );
    }
}
