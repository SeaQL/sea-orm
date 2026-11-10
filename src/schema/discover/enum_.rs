use super::changes::{ChangeSet, EnumChangeKind};
use super::resolver::{extract_enum_type_name, extract_enum_variants};
use crate::DbBackend;
use sea_query::extension::postgres::TypeCreateStatement;

/// Phase 1: Record DROP TYPE for each database enum with no matching entity enum.
pub(crate) fn record_orphan_enums(
    all_entity_enums: &[&TypeCreateStatement],
    db_backend: DbBackend,
    existing: &[TypeCreateStatement],
    changes: &mut ChangeSet,
) {
    for existing_enum in existing {
        let existing_sql = db_backend.build(existing_enum).sql;
        let Some(existing_name) = extract_enum_type_name(&existing_sql) else {
            continue;
        };
        let in_entities = all_entity_enums.iter().any(|e| {
            let s = db_backend.build(*e);
            extract_enum_type_name(&s.sql).as_deref() == Some(existing_name.as_str())
        });
        if !in_entities {
            let stmt = db_backend.build(
                &sea_query::extension::postgres::Type::drop()
                    .name(sea_query::Alias::new(existing_name.as_str()))
                    .if_exists()
                    .to_owned(),
            );
            changes.record_enum(EnumChangeKind::Drop {
                name: existing_name,
                variants: extract_enum_variants(&existing_sql),
                stmt,
            });
        }
    }
}

/// Phase 1: Record enum changes for a single entity's enum definitions against the existing schema.
pub(crate) fn record_enum_changes(
    entity_enums: &[TypeCreateStatement],
    db_backend: DbBackend,
    existing: &[TypeCreateStatement],
    changes: &mut ChangeSet,
) {
    for stmt in entity_enums.iter() {
        let new_stmt = db_backend.build(stmt);
        let Some(new_name) = extract_enum_type_name(&new_stmt.sql) else {
            continue;
        };

        let same_name = existing.iter().find(|e| {
            extract_enum_type_name(&db_backend.build(*e).sql).as_deref() == Some(new_name.as_str())
        });
        match same_name {
            Some(existing_enum) => {
                let existing_sql = db_backend.build(existing_enum).sql;
                if existing_sql != new_stmt.sql {
                    changes.record_enum(EnumChangeKind::VariantChange {
                        name: new_name,
                        existing_sql,
                        new_sql: new_stmt.sql,
                    });
                }
            }
            None => {
                let variants = extract_enum_variants(&new_stmt.sql);
                changes.record_enum_create(new_name, variants, new_stmt);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enum_stmt(name: &str, variants: &[&str]) -> TypeCreateStatement {
        sea_query::extension::postgres::Type::create()
            .as_enum(sea_query::Alias::new(name))
            .values(variants.iter().map(|v| sea_query::Alias::new(*v)))
            .to_owned()
    }

    /// Same variants under new name is plain create; rename is interpretation's question.
    #[test]
    fn matching_variants_recorded_as_create() {
        let existing = vec![enum_stmt("priority_level", &["low", "high"])];
        let new_enum = enum_stmt("status", &["low", "high"]);

        let mut changes = ChangeSet::default();
        record_enum_changes(&[new_enum], DbBackend::Postgres, &existing, &mut changes);

        assert!(
            matches!(
                &changes.enums[..],
                [e] if matches!(&e.kind, EnumChangeKind::Create { name, variants, .. }
                    if name == "status" && variants == &["low", "high"])
            ),
            "{:?}",
            changes.enums
        );
    }
}
