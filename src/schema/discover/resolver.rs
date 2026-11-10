//! Heuristics deciding which dropped/created pairs are reported as possible renames.
//!
//! Pure predicates; nothing here decides anything is a rename.

use super::changes::ColumnSignature;
use crate::DbBackend;
use sea_query::ColumnType;

/// Max position distance between dropped and added column to pair them.
const MAX_COLUMN_PROXIMITY: usize = 2;

/// Check if two column types are compatible for rename detection.
/// Treats String variants (String, Text) as equivalent.
pub fn types_compatible(a: Option<&ColumnType>, b: Option<&ColumnType>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => {
            if a == b {
                return true;
            }
            // Treat all String/Text variants as compatible
            matches!(
                (a, b),
                (
                    ColumnType::String(_) | ColumnType::Text,
                    ColumnType::String(_) | ColumnType::Text,
                )
            )
        }
        _ => false,
    }
}

/// Dropped column at `dropped_index` may be renamed to added one at `added_index`.
pub(crate) fn column_candidate(
    dropped_index: usize,
    dropped_type: Option<&ColumnType>,
    added_index: usize,
    added_type: Option<&ColumnType>,
) -> bool {
    dropped_index.abs_diff(added_index) <= MAX_COLUMN_PROXIMITY
        && types_compatible(dropped_type, added_type)
}

/// Column type equivalence for table signature matching
fn column_types_equivalent(
    db_backend: DbBackend,
    a: &Option<ColumnType>,
    b: &Option<ColumnType>,
) -> bool {
    use sea_query::ColumnType::{
        BigInteger, BigUnsigned, Integer, SmallUnsigned, String, TinyUnsigned, Unsigned, VarBinary,
    };
    use sea_query::StringLen;

    match (a, b) {
        // SQLite has one integer storage class; discovery can't distinguish
        // width or signedness after the fact, so only apply this on SQLite.
        (
            Some(Integer | BigInteger | TinyUnsigned | SmallUnsigned | Unsigned | BigUnsigned),
            Some(BigInteger),
        )
        | (
            Some(BigInteger),
            Some(Integer | BigInteger | TinyUnsigned | SmallUnsigned | Unsigned | BigUnsigned),
        ) if db_backend == DbBackend::Sqlite => true,

        (Some(String(StringLen::None)), Some(String(_)))
        | (Some(String(_)), Some(String(StringLen::None))) => true,

        (Some(VarBinary(StringLen::None)), Some(VarBinary(_)))
        | (Some(VarBinary(_)), Some(VarBinary(StringLen::None))) => true,

        _ => a == b,
    }
}

/// Dropped and created tables have same columns, tolerant of entity-vs-introspected type quirks.
pub(crate) fn signatures_match(
    db_backend: DbBackend,
    a: &[ColumnSignature],
    b: &[ColumnSignature],
) -> bool {
    a.len() == b.len()
        && a.iter().zip(b.iter()).all(|(a, b)| {
            a.name == b.name && column_types_equivalent(db_backend, &a.column_type, &b.column_type)
        })
}

/// Extract the type name from a `CREATE TYPE "name" AS ENUM (...)` SQL string.
pub fn extract_enum_type_name(sql: &str) -> Option<String> {
    let upper = sql.to_uppercase();
    let crt_type_pos = upper.find("CREATE TYPE")?;
    let as_enum_pos = upper.find("AS ENUM")?;
    if as_enum_pos <= crt_type_pos {
        return None;
    }

    let between = sql[crt_type_pos + "CREATE TYPE".len()..as_enum_pos].trim();
    // Extract quoted or unquoted identifier
    let name = if let Some(stripped) = between.strip_prefix('"') {
        let end = stripped.find('"')?;
        &stripped[..end]
    } else {
        between.split_whitespace().next()?
    };
    Some(name.to_string())
}

/// Extract enum variant strings from a CREATE TYPE ... AS ENUM (...) SQL statement.
pub(crate) fn extract_enum_variants(sql: &str) -> Vec<String> {
    let upper = sql.to_uppercase();
    let Some(paren_start) = upper.find("AS ENUM") else {
        return Vec::new();
    };
    let rest = &sql[paren_start..];
    let Some(open) = rest.find('(') else {
        return Vec::new();
    };
    let Some(close) = rest.find(')') else {
        return Vec::new();
    };
    let inner = &rest[open + 1..close];
    inner
        .split(',')
        .map(|s| s.trim().trim_matches('\'').trim_matches('"').to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn string() -> Option<ColumnType> {
        Some(ColumnType::String(sea_query::StringLen::None))
    }

    #[test]
    fn test_column_candidate_proximity_boundary() {
        assert!(column_candidate(1, string().as_ref(), 3, string().as_ref()));
        assert!(!column_candidate(
            1,
            string().as_ref(),
            4,
            string().as_ref()
        ));
    }

    #[test]
    fn test_column_candidate_type_mismatch() {
        assert!(!column_candidate(
            1,
            string().as_ref(),
            1,
            Some(&ColumnType::Integer)
        ));
    }

    /// MySQL reads plain `String` back as `varchar(255)`.
    #[test]
    fn test_signatures_match_backend_resolved_string_length() {
        let sig = |len| {
            vec![ColumnSignature {
                name: "name".to_string(),
                column_type: Some(ColumnType::String(len)),
            }]
        };
        use sea_query::StringLen::{N, None};
        assert!(signatures_match(DbBackend::MySql, &sig(N(255)), &sig(None)));
        assert!(!signatures_match(
            DbBackend::MySql,
            &sig(N(64)),
            &sig(N(255))
        ));
    }

    #[test]
    fn test_extract_enum_type_name() {
        let sql = r#"CREATE TYPE "mood" AS ENUM ('happy', 'sad')"#;
        assert_eq!(extract_enum_type_name(sql), Some("mood".to_string()));
        assert_eq!(extract_enum_type_name("CREATE TABLE mood ()"), None);
    }

    #[test]
    fn test_extract_enum_variants() {
        let sql = r#"CREATE TYPE "mood" AS ENUM ('happy', 'sad')"#;
        assert_eq!(extract_enum_variants(sql), vec!["happy", "sad"]);
        assert!(extract_enum_variants("CREATE TABLE mood ()").is_empty());
    }

    #[test]
    fn test_types_compatible_same() {
        assert!(types_compatible(
            Some(&ColumnType::Integer),
            Some(&ColumnType::Integer)
        ));
    }

    #[test]
    fn test_types_compatible_string_text() {
        assert!(types_compatible(
            Some(&ColumnType::String(sea_query::StringLen::None)),
            Some(&ColumnType::Text)
        ));
        assert!(types_compatible(
            Some(&ColumnType::Text),
            Some(&ColumnType::String(sea_query::StringLen::N(255)))
        ));
    }

    #[test]
    fn test_types_compatible_none() {
        assert!(!types_compatible(None, Some(&ColumnType::Integer)));
        assert!(!types_compatible(Some(&ColumnType::Integer), None));
        assert!(!types_compatible(None, None));
    }

    #[test]
    fn test_types_incompatible() {
        assert!(!types_compatible(
            Some(&ColumnType::Integer),
            Some(&ColumnType::String(sea_query::StringLen::None))
        ));
    }
}
