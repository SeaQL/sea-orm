//! `Operation → Statement`. Only place migration SQL is produced.

use super::diff::ChangeKey;
use super::operation::Operation;
use super::planner::PlannedOperation;
use super::snapshot::{Column, EnumId, ForeignKey, Index, Table};
use crate::schema::builder::create_schema_stmt;
use crate::schema::entity::index_table_ref;
use crate::{DbBackend, DbErr, Statement, TableId};
use sea_query::extension::postgres::{Type, TypeRef};
use sea_query::{Alias, ColumnDef, ForeignKeyCreateStatement, IndexCreateStatement, IntoTableRef};

/// SQL with key of change it came from.
#[derive(Debug, Clone, PartialEq)]
pub struct RenderedStatement {
    /// Source change.
    pub key: ChangeKey,
    /// SQL to run.
    pub stmt: Statement,
}

/// `current_namespace`: target of moves into `None` namespace (Postgres).
/// Errors on drops of unnamed live objects and moves without current namespace.
pub fn render(
    operations: &[PlannedOperation],
    backend: DbBackend,
    current_namespace: Option<&str>,
) -> Result<Vec<RenderedStatement>, DbErr> {
    let mut out = Vec::new();
    for o in operations {
        for stmt in render_one(&o.op, backend, current_namespace)? {
            out.push(RenderedStatement {
                key: o.key.clone(),
                stmt,
            });
        }
    }
    Ok(out)
}

fn render_one(
    op: &Operation,
    b: DbBackend,
    current: Option<&str>,
) -> Result<Vec<Statement>, DbErr> {
    let alter = |t: &TableId| {
        let mut stmt = sea_query::Table::alter();
        stmt.table(t.to_table_ref());
        stmt
    };
    let stmts = match op {
        Operation::CreateNamespace(ns) => vec![create_schema_stmt(b, ns)],
        Operation::CreateEnum(e) => vec![
            b.build(
                Type::create()
                    .as_enum(type_ref(&e.id))
                    .values(e.variants.iter().map(Alias::new)),
            ),
        ],
        Operation::RenameEnum { from, to } => {
            let mut stmts = Vec::new();
            if from.name != to.name {
                stmts.push(
                    b.build(
                        &Type::alter()
                            .name(type_ref(from))
                            .rename_to(Alias::new(&to.name)),
                    ),
                );
            }
            if from.namespace != to.namespace {
                let renamed = EnumId {
                    namespace: from.namespace.clone(),
                    name: to.name.clone(),
                };
                stmts.push(set_schema(
                    "TYPE",
                    &qualified(&renamed.namespace, &renamed.name),
                    &to.namespace,
                    current,
                )?);
            }
            stmts
        }
        Operation::DropEnum(e) => vec![b.build(Type::drop().name(type_ref(&e.id)))],
        Operation::CreateTable(t) => create_table(t, b),
        Operation::RenameTable { from, to } => {
            let mut stmts = Vec::new();
            // Rename within old namespace, then move
            let renamed = from.renamed(&to.name);
            if from.name != to.name {
                let target = match b {
                    // Postgres: RENAME TO takes a bare name
                    DbBackend::Postgres => Alias::new(&to.name).into_table_ref(),
                    _ => renamed.to_table_ref(),
                };
                stmts.push(b.build(sea_query::Table::rename().table(from.to_table_ref(), target)));
            }
            if from.namespace != to.namespace {
                stmts.push(set_schema(
                    "TABLE",
                    &qualified(&renamed.namespace, &renamed.name),
                    &to.namespace,
                    current,
                )?);
            }
            stmts
        }
        Operation::DropTable(t) => {
            vec![b.build(sea_query::Table::drop().table(t.id.to_table_ref()))]
        }
        Operation::AddColumn { table, column } => {
            vec![b.build(alter(table).add_column(column_def(column, false)))]
        }
        Operation::RenameColumn { table, from, to } => {
            vec![b.build(alter(table).rename_column(Alias::new(from), Alias::new(to)))]
        }
        Operation::DropColumn { table, column } => {
            vec![b.build(alter(table).drop_column(Alias::new(&column.name)))]
        }
        Operation::AlterColumn { table, from, to } => alter_column(table, from, to, b)?,
        Operation::AddForeignKey { table, fk } => vec![b.build(&fk_stmt(table, fk))],
        Operation::DropForeignKey { table, fk } => {
            let name = live_name(&fk.name, "foreign key", table)?;
            vec![
                b.build(
                    sea_query::ForeignKey::drop()
                        .name(name)
                        .table(table.to_table_ref()),
                ),
            ]
        }
        Operation::CreateIndex { table, index } => vec![b.build(&index_stmt(table, index, b))],
        Operation::RenameIndex { table, from, to } => {
            let from = live_name(&from.name, "index", table)?;
            let to = to.name_on(table);
            let sql = match b {
                DbBackend::Postgres => format!(
                    "ALTER INDEX {} RENAME TO {}",
                    qualified(&table.namespace, from),
                    quote_pg(&to)
                ),
                DbBackend::MySql => {
                    let quote = |s: &str| format!("`{}`", s.replace('`', "``"));
                    let table: Vec<_> = table.namespace.iter().chain([&table.name]).collect();
                    let table: Vec<_> = table.into_iter().map(|s| quote(s)).collect();
                    let table = table.join(".");
                    format!(
                        "ALTER TABLE {table} RENAME INDEX {} TO {}",
                        quote(from),
                        quote(&to)
                    )
                }
                _ => return Err(DbErr::Custom(format!("{b:?} can't rename index `{from}`"))),
            };
            vec![Statement::from_string(b, sql)]
        }
        Operation::DropIndex { table, index } => {
            let name = live_name(&index.name, "index", table)?;
            if b == DbBackend::Postgres && index.is_constraint {
                vec![b.build(alter(table).drop_constraint(Alias::new(name)))]
            } else {
                vec![
                    b.build(
                        sea_query::Index::drop()
                            .name(name)
                            .table(index_table_ref(table.to_table_ref(), b)),
                    ),
                ]
            }
        }
    };
    Ok(stmts)
}

fn type_ref(id: &EnumId) -> TypeRef {
    match &id.namespace {
        Some(ns) => (Alias::new(ns), Alias::new(&id.name)).into(),
        None => Alias::new(&id.name).into(),
    }
}

fn live_name<'a>(name: &'a Option<String>, what: &str, table: &TableId) -> Result<&'a str, DbErr> {
    name.as_deref()
        .ok_or_else(|| DbErr::Custom(format!("Can't drop unnamed {what} on `{table}`")))
}

fn quote_pg(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

fn qualified(namespace: &Option<String>, name: &str) -> String {
    match namespace {
        Some(ns) => format!("{}.{}", quote_pg(ns), quote_pg(name)),
        None => quote_pg(name),
    }
}

/// Postgres `ALTER TABLE|TYPE .. SET SCHEMA`; no sea-query builder covers it.
fn set_schema(
    kind: &str,
    object: &str,
    to: &Option<String>,
    current: Option<&str>,
) -> Result<Statement, DbErr> {
    let ns = to.as_deref().or(current).ok_or_else(|| {
        DbErr::Custom(format!(
            "Moving {object} into current namespace needs its name"
        ))
    })?;
    Ok(Statement::from_string(
        DbBackend::Postgres,
        format!("ALTER {kind} {object} SET SCHEMA {}", quote_pg(ns)),
    ))
}

fn alter_column(
    table: &TableId,
    from: &Column,
    to: &Column,
    b: DbBackend,
) -> Result<Vec<Statement>, DbErr> {
    let mut stmt = sea_query::Table::alter();
    stmt.table(table.to_table_ref());
    match b {
        DbBackend::MySql => {
            let mut def = column_def(to, false);
            if to.nullable {
                def.null()
            } else {
                def.not_null()
            };
            Ok(vec![b.build(stmt.modify_column(def))])
        }
        DbBackend::Postgres => {
            let mut def = ColumnDef::new(Alias::new(&to.name));
            let mut modify = from.nullable != to.nullable;
            if modify {
                if to.nullable {
                    def.null()
                } else {
                    def.not_null()
                };
            }
            let mut drop_default = false;
            if from.default != to.default {
                match (&to.default, &to.def.get_column_spec().default) {
                    (None, _) => drop_default = true,
                    (Some(_), Some(e)) => {
                        def.default(e.clone());
                        modify = true;
                    }
                    (Some(d), None) => {
                        return Err(DbErr::Custom(format!(
                            "No default expression for `{table}.{}` ({d})",
                            to.name
                        )));
                    }
                }
            }
            let mut out = Vec::new();
            if modify {
                out.push(b.build(stmt.modify_column(def)));
            }
            if drop_default {
                out.push(Statement::from_string(
                    b,
                    format!(
                        "ALTER TABLE {} ALTER COLUMN {} DROP DEFAULT",
                        qualified(&table.namespace, &table.name),
                        quote_pg(&to.name)
                    ),
                ));
            }
            Ok(out)
        }
        _ => Err(DbErr::Custom(format!(
            "{b:?} can't alter column `{table}.{}`",
            to.name
        ))),
    }
}

/// Entity definition minus `unique`/`primary_key`; those come from table facts.
fn column_def(c: &Column, primary: bool) -> ColumnDef {
    let spec = c.def.get_column_spec();
    let mut def = ColumnDef::new_with_type(Alias::new(&c.name), c.ty.raw.clone());
    match spec.nullable {
        Some(true) => def.null(),
        Some(false) => def.not_null(),
        None => &mut def,
    };
    if let Some(e) = &spec.default {
        def.default(e.clone());
    }
    if spec.auto_increment {
        def.auto_increment();
    }
    if primary {
        def.primary_key();
    }
    if let Some(check) = &spec.check {
        def.check(check.clone());
    }
    if let Some(g) = &spec.generated {
        def.generated(g.expr.clone(), g.stored);
    }
    if let Some(extra) = &spec.extra {
        def.extra(extra.clone());
    }
    if let Some(comment) = &spec.comment {
        def.comment(comment.clone());
    }
    def
}

/// Unnamed single-column unique index = column's `UNIQUE`, as entities create it.
fn is_column_unique(index: &Index) -> bool {
    index.name.is_none() && index.unique && index.columns.len() == 1
}

fn create_table(t: &Table, b: DbBackend) -> Vec<Statement> {
    let mut stmt = sea_query::Table::create();
    stmt.table(t.id.to_table_ref());
    let single_pk = match t.primary_key.as_slice() {
        [pk] => Some(pk),
        _ => None,
    };
    for c in &t.columns {
        let mut def = column_def(c, single_pk == Some(&c.name));
        if t.indexes
            .iter()
            .any(|i| is_column_unique(i) && i.columns[0] == c.name)
        {
            def.unique_key();
        }
        stmt.col(def);
    }
    if t.primary_key.len() > 1 {
        let mut pk = sea_query::Index::create();
        for c in &t.primary_key {
            pk.col(Alias::new(c));
        }
        stmt.primary_key(&mut pk);
    }
    for fk in &t.foreign_keys {
        stmt.foreign_key(&mut fk_stmt(&t.id, fk));
    }
    let mut stmts = vec![b.build(&stmt)];
    for index in t.indexes.iter().filter(|i| !is_column_unique(i)) {
        stmts.push(b.build(&index_stmt(&t.id, index, b)));
    }
    stmts
}

fn fk_stmt(table: &TableId, fk: &ForeignKey) -> ForeignKeyCreateStatement {
    let mut stmt = sea_query::ForeignKey::create();
    let name = fk
        .name
        .clone()
        .unwrap_or_else(|| format!("fk-{}-{}", table.name, fk.columns.join("-")));
    stmt.name(name)
        .from_tbl(table.to_table_ref())
        .to_tbl(fk.ref_table.to_table_ref());
    for c in &fk.columns {
        stmt.from_col(Alias::new(c));
    }
    for c in &fk.ref_columns {
        stmt.to_col(Alias::new(c));
    }
    if let Some(a) = fk.on_delete {
        stmt.on_delete(a.to_sea());
    }
    if let Some(a) = fk.on_update {
        stmt.on_update(a.to_sea());
    }
    stmt
}

fn index_stmt(table: &TableId, index: &Index, b: DbBackend) -> IndexCreateStatement {
    let table_ref = index_table_ref(table.to_table_ref(), b);
    if let Some(def) = &index.def {
        return def.clone().table(table_ref).take();
    }
    let mut stmt = sea_query::Index::create();
    stmt.name(index.name_on(table)).table(table_ref);
    for c in &index.columns {
        stmt.col(Alias::new(c));
    }
    if index.unique {
        stmt.unique();
    }
    stmt
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::migrate::diff::Op;
    use crate::schema::migrate::fixtures::*;
    use crate::schema::migrate::snapshot::{EnumType, FkAction};
    use sea_query::Expr;

    fn rendered(op: Operation, b: DbBackend) -> Vec<String> {
        render_one(&op, b, Some("public"))
            .unwrap()
            .into_iter()
            .map(|s| s.sql)
            .collect()
    }

    fn id_pk() -> Column {
        let mut c = int("id");
        c.def.not_null().auto_increment();
        c.auto_increment = true;
        c
    }

    fn cake() -> Table {
        let mut name = text("name");
        name.def.not_null();
        let mut t = table(t("cake"), vec![id_pk(), name]);
        t.indexes = vec![index(&["name"], true)];
        t
    }

    fn slice() -> Table {
        let mut t = table(t("slice"), vec![int("cake_id"), int("n")]);
        t.primary_key = vec!["cake_id".into(), "n".into()];
        t.foreign_keys.push(ForeignKey {
            name: Some("fk-slice-cake".into()),
            on_delete: Some(FkAction::Cascade),
            ..fk("cake_id", TableId::new("cake"))
        });
        t.indexes.push(Index {
            name: Some("idx-slice-n".into()),
            ..index(&["n"], false)
        });
        t
    }

    fn note() -> Column {
        let mut c = text("note");
        c.nullable = true;
        c.def.null().default(Expr::val("x"));
        c
    }

    /// Ops valid on every backend.
    fn common() -> Vec<Operation> {
        let named = |name: &str, i: Index| Index {
            name: Some(name.into()),
            ..i
        };
        vec![
            Operation::CreateTable(cake()),
            Operation::CreateTable(slice()),
            Operation::RenameTable {
                from: t("cake"),
                to: t("pastry"),
            },
            Operation::DropTable(cake()),
            Operation::AddColumn {
                table: t("cake"),
                column: note(),
            },
            Operation::RenameColumn {
                table: t("cake"),
                from: "name".into(),
                to: "title".into(),
            },
            Operation::DropColumn {
                table: t("cake"),
                column: note(),
            },
            Operation::CreateIndex {
                table: t("cake"),
                index: index(&["name", "id"], true),
            },
            Operation::DropIndex {
                table: t("cake"),
                index: named("idx-cake-name", index(&["name"], false)),
            },
        ]
    }

    fn fk_ops() -> Vec<Operation> {
        vec![
            Operation::AddForeignKey {
                table: t("slice"),
                fk: fk("cake_id", t("cake")),
            },
            Operation::DropForeignKey {
                table: t("slice"),
                fk: ForeignKey {
                    name: Some("fk-slice-cake".into()),
                    ..fk("cake_id", t("cake"))
                },
            },
        ]
    }

    fn postgres_ops() -> Vec<Operation> {
        let app = |name: &str| EnumId {
            namespace: Some("app".into()),
            name: name.into(),
        };
        vec![
            Operation::CreateNamespace("app".into()),
            Operation::CreateEnum(enum_type("mood", &["a", "b"])),
            Operation::RenameEnum {
                from: enum_id("mood"),
                to: app("feeling"),
            },
            Operation::DropEnum(EnumType {
                id: app("mood"),
                variants: vec![],
            }),
            Operation::RenameTable {
                from: TableId::qualified("app", "cake"),
                to: TableId::qualified("other", "pastry"),
            },
            Operation::RenameTable {
                from: TableId::qualified("app", "cake"),
                to: t("cake"),
            },
            Operation::CreateIndex {
                table: TableId::qualified("app", "cake"),
                index: index(&["name"], false),
            },
            Operation::DropIndex {
                table: TableId::qualified("app", "cake"),
                index: Index {
                    name: Some("cake_name_key".into()),
                    is_constraint: true,
                    ..index(&["name"], true)
                },
            },
        ]
    }

    /// Loosen + set default; tighten + drop default.
    fn alter_ops() -> Vec<Operation> {
        let mut n = int("n");
        n.nullable = true;
        n.default = Some("1".into());
        n.def.null().default(1);
        let mut live_note = note();
        live_note.default = Some("'x'".into());
        let mut entity_note = text("note");
        entity_note.def.not_null();
        vec![
            Operation::AlterColumn {
                table: t("slice"),
                from: Box::new(int("n")),
                to: Box::new(n),
            },
            Operation::AlterColumn {
                table: t("cake"),
                from: Box::new(live_note),
                to: Box::new(entity_note),
            },
        ]
    }

    fn all(b: DbBackend) -> Vec<String> {
        let mut ops = common();
        if b != DbBackend::Sqlite {
            ops.extend(fk_ops());
            ops.extend(alter_ops());
        }
        if b == DbBackend::Postgres {
            ops.extend(postgres_ops());
        }
        ops.into_iter().flat_map(|op| rendered(op, b)).collect()
    }

    #[test]
    fn golden_postgres() {
        let expected = [
            r#"CREATE TABLE "cake" ( "id" integer GENERATED BY DEFAULT AS IDENTITY NOT NULL PRIMARY KEY, "name" varchar NOT NULL UNIQUE )"#,
            r#"CREATE TABLE "slice" ( "cake_id" integer, "n" integer, PRIMARY KEY ("cake_id", "n"), CONSTRAINT "fk-slice-cake" FOREIGN KEY ("cake_id") REFERENCES "cake" ("id") ON DELETE CASCADE )"#,
            r#"CREATE INDEX "idx-slice-n" ON "slice" ("n")"#,
            r#"ALTER TABLE "cake" RENAME TO "pastry""#,
            r#"DROP TABLE "cake""#,
            r#"ALTER TABLE "cake" ADD COLUMN "note" varchar NULL DEFAULT 'x'"#,
            r#"ALTER TABLE "cake" RENAME COLUMN "name" TO "title""#,
            r#"ALTER TABLE "cake" DROP COLUMN "note""#,
            r#"CREATE UNIQUE INDEX "idx-cake-name-id" ON "cake" ("name", "id")"#,
            r#"DROP INDEX "idx-cake-name""#,
            r#"ALTER TABLE "slice" ADD CONSTRAINT "fk-slice-cake_id" FOREIGN KEY ("cake_id") REFERENCES "cake" ("id")"#,
            r#"ALTER TABLE "slice" DROP CONSTRAINT "fk-slice-cake""#,
            r#"ALTER TABLE "slice" ALTER COLUMN "n" DROP NOT NULL, ALTER COLUMN "n" SET DEFAULT 1"#,
            r#"ALTER TABLE "cake" ALTER COLUMN "note" SET NOT NULL"#,
            r#"ALTER TABLE "cake" ALTER COLUMN "note" DROP DEFAULT"#,
            r#"CREATE SCHEMA IF NOT EXISTS "app""#,
            r#"CREATE TYPE "mood" AS ENUM ('a', 'b')"#,
            r#"ALTER TYPE "mood" RENAME TO "feeling""#,
            r#"ALTER TYPE "feeling" SET SCHEMA "app""#,
            r#"DROP TYPE "app"."mood""#,
            r#"ALTER TABLE "app"."cake" RENAME TO "pastry""#,
            r#"ALTER TABLE "app"."pastry" SET SCHEMA "other""#,
            r#"ALTER TABLE "app"."cake" SET SCHEMA "public""#,
            r#"CREATE INDEX "idx-cake-name" ON "app"."cake" ("name")"#,
            r#"ALTER TABLE "app"."cake" DROP CONSTRAINT "cake_name_key""#,
        ];
        assert_eq!(all(DbBackend::Postgres), expected);
    }

    #[test]
    fn golden_mysql() {
        let expected = [
            r#"CREATE TABLE `cake` ( `id` int NOT NULL PRIMARY KEY AUTO_INCREMENT, `name` varchar(255) NOT NULL UNIQUE )"#,
            r#"CREATE TABLE `slice` ( `cake_id` int, `n` int, PRIMARY KEY (`cake_id`, `n`), CONSTRAINT `fk-slice-cake` FOREIGN KEY (`cake_id`) REFERENCES `cake` (`id`) ON DELETE CASCADE )"#,
            r#"CREATE INDEX `idx-slice-n` ON `slice` (`n`)"#,
            r#"RENAME TABLE `cake` TO `pastry`"#,
            r#"DROP TABLE `cake`"#,
            r#"ALTER TABLE `cake` ADD COLUMN `note` varchar(255) NULL DEFAULT 'x'"#,
            r#"ALTER TABLE `cake` RENAME COLUMN `name` TO `title`"#,
            r#"ALTER TABLE `cake` DROP COLUMN `note`"#,
            r#"CREATE UNIQUE INDEX `idx-cake-name-id` ON `cake` (`name`, `id`)"#,
            r#"DROP INDEX `idx-cake-name` ON `cake`"#,
            r#"ALTER TABLE `slice` ADD CONSTRAINT `fk-slice-cake_id` FOREIGN KEY (`cake_id`) REFERENCES `cake` (`id`)"#,
            r#"ALTER TABLE `slice` DROP FOREIGN KEY `fk-slice-cake`"#,
            r#"ALTER TABLE `slice` MODIFY COLUMN `n` int NULL DEFAULT 1"#,
            r#"ALTER TABLE `cake` MODIFY COLUMN `note` varchar(255) NOT NULL"#,
        ];
        assert_eq!(all(DbBackend::MySql), expected);
    }

    #[test]
    fn golden_sqlite() {
        let expected = [
            r#"CREATE TABLE "cake" ( "id" integer NOT NULL PRIMARY KEY AUTOINCREMENT, "name" varchar NOT NULL UNIQUE )"#,
            r#"CREATE TABLE "slice" ( "cake_id" integer, "n" integer, PRIMARY KEY ("cake_id", "n"), FOREIGN KEY ("cake_id") REFERENCES "cake" ("id") ON DELETE CASCADE )"#,
            r#"CREATE INDEX "idx-slice-n" ON "slice" ("n")"#,
            r#"ALTER TABLE "cake" RENAME TO "pastry""#,
            r#"DROP TABLE "cake""#,
            r#"ALTER TABLE "cake" ADD COLUMN "note" varchar NULL DEFAULT 'x'"#,
            r#"ALTER TABLE "cake" RENAME COLUMN "name" TO "title""#,
            r#"ALTER TABLE "cake" DROP COLUMN "note""#,
            r#"CREATE UNIQUE INDEX "idx-cake-name-id" ON "cake" ("name", "id")"#,
            r#"DROP INDEX "idx-cake-name""#,
        ];
        assert_eq!(all(DbBackend::Sqlite), expected);
    }

    #[test]
    fn unnamed_drop_errors() {
        let op = Operation::DropIndex {
            table: t("cake"),
            index: index(&["name"], true),
        };
        assert!(render_one(&op, DbBackend::Sqlite, None).is_err());
    }

    #[test]
    fn move_into_current_needs_its_name() {
        let op = Operation::RenameTable {
            from: TableId::qualified("app", "cake"),
            to: t("cake"),
        };
        assert!(render_one(&op, DbBackend::Postgres, None).is_err());
    }

    #[test]
    fn statements_keep_change_key() {
        let key = ChangeKey::Table {
            op: Op::Add,
            id: t("slice"),
        };
        let ops = [PlannedOperation {
            key: key.clone(),
            op: Operation::CreateTable(slice()),
        }];
        let out = render(&ops, DbBackend::Postgres, None).unwrap();
        assert_eq!(out.len(), 2);
        assert!(out.iter().all(|s| s.key == key));
    }
}
