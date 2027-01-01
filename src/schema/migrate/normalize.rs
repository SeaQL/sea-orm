//! Backend facts making entity and live snapshots comparable.

use super::snapshot::NormalizedType;
use crate::DbBackend;
use sea_query::{
    ColumnType, Expr, MysqlQueryBuilder, PostgresQueryBuilder, Query, RcOrArc, SqliteQueryBuilder,
    TableBuilder,
};

/// Type as the backend spells it, with aliases folded.
pub(crate) fn normalize_type(backend: DbBackend, ty: &ColumnType) -> NormalizedType {
    let mut sql = String::new();
    match backend {
        DbBackend::MySql => MysqlQueryBuilder.prepare_column_type(ty, &mut sql),
        DbBackend::Postgres => {
            PostgresQueryBuilder.prepare_column_type(&enum_as_custom(ty), &mut sql)
        }
        DbBackend::Sqlite => TableBuilder::prepare_column_type(&SqliteQueryBuilder, ty, &mut sql),
    }
    let sql = match (backend, sql.as_str()) {
        (DbBackend::Postgres, "timestamp without time zone") => "timestamp".to_owned(),
        // MySQL stores bool as tinyint(1), bare decimal as decimal(10, 0)
        (DbBackend::MySql, "bool") => "tinyint".to_owned(),
        (DbBackend::MySql, "decimal") => "decimal(10, 0)".to_owned(),
        // Live types go through sea-schema's lossy parser; send entity types the same way
        #[cfg(any(feature = "sqlx-sqlite", feature = "rusqlite"))]
        (DbBackend::Sqlite, _) => match sea_schema::sqlite::def::parse_type(sql.clone()) {
            Ok(parsed) => {
                let mut sql = String::new();
                TableBuilder::prepare_column_type(&SqliteQueryBuilder, &parsed, &mut sql);
                sql
            }
            Err(_) => sql,
        },
        _ => sql,
    };
    NormalizedType {
        sql,
        raw: ty.clone(),
    }
}

/// sea-query may quote `Enum` but not `Custom`; unquoted name keeps live, entity and `enum_of` aligned.
fn enum_as_custom(ty: &ColumnType) -> ColumnType {
    match ty {
        ColumnType::Enum { name, .. } => ColumnType::Custom(name.clone()),
        ColumnType::Array(inner) => ColumnType::Array(RcOrArc::new(enum_as_custom(inner))),
        _ => ty.clone(),
    }
}

/// Default expression as backend SQL literal.
pub(crate) fn normalize_default(backend: DbBackend, expr: &Expr) -> String {
    let select = Query::select().expr(expr.clone()).to_owned();
    let sql = match backend {
        DbBackend::MySql => select.to_string(MysqlQueryBuilder),
        DbBackend::Postgres => select.to_string(PostgresQueryBuilder),
        DbBackend::Sqlite => select.to_string(SqliteQueryBuilder),
    };
    let sql = sql.strip_prefix("SELECT ").unwrap_or(&sql);
    // sea-schema strips every quote from SQLite defaults, then re-quotes non-numbers
    if backend == DbBackend::Sqlite {
        return sql.replace('\'', "");
    }
    if backend == DbBackend::MySql {
        match sql {
            "TRUE" => return "1".to_owned(),
            "FALSE" => return "0".to_owned(),
            _ => {}
        }
    }
    // Postgres reports literals with their cast: `'abc'::character varying`
    let sql = match sql.rsplit_once("::") {
        Some((literal, _))
            if backend == DbBackend::Postgres
                && literal.len() > 1
                && literal.starts_with('\'')
                && literal.ends_with('\'') =>
        {
            literal
        }
        _ => sql,
    };
    sql.to_owned()
}

/// Equal up to case, whitespace, parentheses, identifier quotes and Postgres casts.
/// `false` proves nothing: Postgres also rewrites e.g. `BETWEEN`.
pub(crate) fn same_sql(a: &str, b: &str) -> bool {
    fold_sql(a) == fold_sql(b)
}

fn fold_sql(sql: &str) -> String {
    let mut out = String::new();
    // Odd parts are string literals, kept verbatim
    for (i, part) in sql.split('\'').enumerate() {
        if i % 2 == 1 {
            out.extend(["'", part, "'"]);
            continue;
        }
        let part = part
            .to_lowercase()
            .replace("character varying", "varchar")
            .replace("double precision", "float8")
            .replace(" without time zone", "")
            .replace(" with time zone", "tz")
            .replace("!=", "<>");
        let ty = |c: char| c.is_alphanumeric() || matches!(c, '_' | '.' | '"' | '[' | ']');
        let mut casts = part.split("::");
        let mut code = casts.next().unwrap_or_default().to_owned();
        code.extend(casts.map(|cast| cast.trim_start_matches(ty)));
        code.retain(|c| !(c.is_whitespace() || matches!(c, '(' | ')' | '"' | '`')));
        // Postgres stores `IN` as `= ANY (ARRAY[..])`
        out += &code
            .replace("=anyarray[", "in")
            .replace("<>allarray[", "notin")
            .replace(']', "");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use sea_query::{Alias, IntoIden};

    #[test]
    fn predicate_text() {
        for (live, entity) in [
            ("(archived_at IS NULL)", r#""archived_at" IS NULL"#),
            (
                "(((status)::text = 'In Use'::text) AND (n > 3))",
                "status = 'In Use' and n > 3",
            ),
            ("((a)::character varying <> 'x''y'::text)", "a != 'x''y'"),
            (
                "((a)::text = ANY ((ARRAY['x'::character varying, 'y'::character varying])::text[]))",
                "a IN ('x', 'y')",
            ),
            (
                "(a <> ALL (ARRAY['x'::mood, 'y'::mood]))",
                "a not in ('x','y')",
            ),
        ] {
            assert!(same_sql(live, entity), "{live} vs {entity}");
        }
        assert!(!same_sql("(a = 'X'::text)", "a = 'x'"));
        assert!(!same_sql("(a = 'x y'::text)", "a = 'xy'"));
        assert!(!same_sql("(a IS NULL)", "a IS NOT NULL"));
    }

    /// Newer sea-query quotes `Enum`; normalized type must stay bare name.
    #[test]
    fn postgres_enum_spelled_like_custom() {
        let live = ColumnType::Enum {
            name: Alias::new("mood").into_iden(),
            variants: vec![],
        };
        let sql = |ty| normalize_type(DbBackend::Postgres, &ty).sql;
        assert_eq!(sql(live.clone()), "mood");
        assert_eq!(sql(ColumnType::Array(RcOrArc::new(live))), "mood[]");
    }
}
