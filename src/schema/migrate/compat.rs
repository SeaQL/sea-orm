//! Rename candidate rules. Policy: wrong here ⇒ bad questions, never wrong SQL.

use super::snapshot::{Column, EnumType, NormalizedType, Table};
use crate::DbBackend;
use sea_query::ColumnType;

/// Max position distance between removed and added column.
const MAX_COLUMN_PROXIMITY: usize = 2;

/// Same type, or both in String/Text family.
pub(crate) fn types_compatible(a: &NormalizedType, b: &NormalizedType) -> bool {
    a == b
        || matches!(
            (&a.raw, &b.raw),
            (
                ColumnType::String(_) | ColumnType::Text,
                ColumnType::String(_) | ColumnType::Text
            )
        )
}

/// Removed column at `from_pos` may be renamed to added one at `to_pos`.
pub(crate) fn column_candidate(from_pos: usize, from: &Column, to_pos: usize, to: &Column) -> bool {
    from_pos.abs_diff(to_pos) <= MAX_COLUMN_PROXIMITY && types_compatible(&from.ty, &to.ty)
}

/// At least half of the larger table's column names shared.
/// Namespace moves only on Postgres.
pub(crate) fn table_candidate(backend: DbBackend, from: &Table, to: &Table) -> bool {
    if from.id.namespace != to.id.namespace && backend != DbBackend::Postgres {
        return false;
    }
    let shared = from
        .columns
        .iter()
        .filter(|c| to.column(&c.name).is_some())
        .count();
    shared > 0 && 2 * shared >= from.columns.len().max(to.columns.len())
}

/// Same non-empty variants.
pub(crate) fn enum_candidate(from: &EnumType, to: &EnumType) -> bool {
    !from.variants.is_empty() && from.variants == to.variants
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TableId;
    use crate::schema::migrate::fixtures::{self, col, text};

    fn table(id: TableId, names: &[&str]) -> Table {
        fixtures::table(id, names.iter().map(|n| text(n)).collect())
    }

    #[test]
    fn column_proximity_boundary() {
        assert!(column_candidate(1, &text("a"), 3, &text("b")));
        assert!(!column_candidate(1, &text("a"), 4, &text("b")));
    }

    #[test]
    fn column_type_family() {
        assert!(column_candidate(
            0,
            &text("a"),
            0,
            &col("b", ColumnType::Text)
        ));
        assert!(!column_candidate(
            0,
            &text("a"),
            0,
            &col("b", ColumnType::Integer)
        ));
        assert!(!column_candidate(
            0,
            &col("a", ColumnType::Boolean),
            0,
            &col("b", ColumnType::Integer)
        ));
    }

    #[test]
    fn table_overlap_threshold() {
        let from = table(TableId::new("a"), &["id", "x", "y", "z"]);
        let half = table(TableId::new("b"), &["id", "x", "q", "r"]);
        let less = table(TableId::new("b"), &["id", "q", "r", "s"]);
        assert!(table_candidate(DbBackend::MySql, &from, &half));
        assert!(!table_candidate(DbBackend::MySql, &from, &less));
        assert!(!table_candidate(
            DbBackend::MySql,
            &table(TableId::new("a"), &[]),
            &table(TableId::new("b"), &[])
        ));
    }

    #[test]
    fn table_namespace_move_postgres_only() {
        let from = table(TableId::qualified("x", "a"), &["id"]);
        let to = table(TableId::qualified("y", "a"), &["id"]);
        assert!(table_candidate(DbBackend::Postgres, &from, &to));
        assert!(!table_candidate(DbBackend::MySql, &from, &to));
    }
}
