#![allow(missing_docs)]
//! Pure comparison `live → entities` under confirmed mappings. Facts only.

use super::snapshot::{Column, EnumId, EnumType, ForeignKey, Index, IndexMatch, Snapshot, Table};
use crate::TableId;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Confirmed identities between removed (live) and added (entity) objects.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Mappings {
    /// old → new
    pub tables: BTreeMap<TableId, TableId>,
    /// (new table, old column) → new column
    pub columns: BTreeMap<(TableId, String), String>,
    /// old → new
    pub enums: BTreeMap<EnumId, EnumId>,
}

impl Mappings {
    pub(super) fn table(&self, id: &TableId) -> TableId {
        self.tables.get(id).unwrap_or(id).clone()
    }

    pub(super) fn column(&self, table: &TableId, column: &str) -> String {
        self.columns
            .get(&(table.clone(), column.to_owned()))
            .map_or(column, String::as_str)
            .to_owned()
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Diff {
    /// Deterministic: namespaces, enums, tables; each sorted by id.
    pub changes: Vec<Change>,
}

#[allow(clippy::large_enum_variant)] // short-lived; boxing tables not worth it
#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    NamespaceAdded(String),
    EnumAdded(EnumType),
    EnumRemoved(EnumType),
    EnumRenamed {
        from: EnumId,
        to: EnumId,
    },
    EnumVariantsChanged {
        id: EnumId,
        from: Vec<String>,
        to: Vec<String>,
    },
    TableAdded(Table),
    TableRemoved(Table),
    TableRenamed {
        from: TableId,
        to: TableId,
    },
    ColumnAdded {
        table: TableId,
        column: Column,
    },
    ColumnRemoved {
        table: TableId,
        column: Column,
    },
    ColumnRenamed {
        table: TableId,
        from: String,
        to: String,
    },
    ColumnChanged {
        table: TableId,
        from: Column,
        to: Column,
        aspects: ColumnAspects,
    },
    ForeignKeyAdded {
        table: TableId,
        fk: ForeignKey,
    },
    ForeignKeyRemoved {
        table: TableId,
        fk: ForeignKey,
    },
    IndexAdded {
        table: TableId,
        index: Index,
    },
    IndexRemoved {
        table: TableId,
        index: Index,
    },
    IndexRenamed {
        table: TableId,
        from: Index,
        to: Index,
    },
    /// Same name and shape; but expressions may differ
    IndexUnsure {
        table: TableId,
        from: Index,
        to: Index,
    },
    CheckPresent {
        table: TableId,
        column: String,
    },
}

/// Which parts of an existing column differ.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ColumnAspects {
    pub ty: bool,
    pub nullable: bool,
    pub default: bool,
    pub auto_increment: bool,
}

impl ColumnAspects {
    pub fn any(&self) -> bool {
        self.ty || self.nullable || self.default || self.auto_increment
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Op {
    Add,
    Remove,
    Rename,
    Change,
}

/// Stable identity of a [`Change`] across runs. Never an index.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ChangeKey {
    Namespace(String),
    /// Rename: `id` is the old enum.
    Enum {
        op: Op,
        id: EnumId,
    },
    /// Rename: `id` is the old table.
    Table {
        op: Op,
        id: TableId,
    },
    /// Rename: `column` is the old name.
    Column {
        op: Op,
        table: TableId,
        column: String,
    },
    ForeignKey {
        op: Op,
        table: TableId,
        columns: Vec<String>,
        ref_table: TableId,
    },
    Index {
        op: Op,
        table: TableId,
        name: Option<String>,
        columns: Vec<String>,
        unique: bool,
    },
    Check {
        table: TableId,
        column: String,
    },
}

/// E.g. ``Add column `cake.extra` ``; renames name old object.
impl std::fmt::Display for ChangeKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Namespace(ns) => write!(f, "Add namespace `{ns}`"),
            Self::Enum { op, id } => write!(f, "{op:?} enum `{id}`"),
            Self::Table { op, id } => write!(f, "{op:?} table `{id}`"),
            Self::Column { op, table, column } => write!(f, "{op:?} column `{table}.{column}`"),
            Self::ForeignKey {
                op,
                table,
                columns,
                ref_table,
            } => write!(
                f,
                "{op:?} foreign key `{table}` ({}) → `{ref_table}`",
                columns.join(", ")
            ),
            Self::Index {
                op,
                table,
                name,
                columns,
                unique,
            } => {
                let unique = if *unique { "unique " } else { "" };
                write!(f, "{op:?} {unique}index ")?;
                if let Some(name) = name {
                    write!(f, "`{name}` ")?;
                }
                write!(f, "on `{table}` ({})", columns.join(", "))
            }
            Self::Check { table, column } => write!(f, "Check on `{table}.{column}`"),
        }
    }
}

impl Change {
    pub fn key(&self) -> ChangeKey {
        use ChangeKey as K;
        let column = |op, table: &TableId, column: &str| K::Column {
            op,
            table: table.clone(),
            column: column.to_owned(),
        };
        let fk = |op, table: &TableId, fk: &ForeignKey| K::ForeignKey {
            op,
            table: table.clone(),
            columns: fk.columns.clone(),
            ref_table: fk.ref_table.clone(),
        };
        let index = |op, table: &TableId, index: &Index| K::Index {
            op,
            table: table.clone(),
            name: index.name.clone(),
            columns: index.columns.clone(),
            unique: index.unique,
        };
        match self {
            Self::NamespaceAdded(ns) => K::Namespace(ns.clone()),
            Self::EnumAdded(e) => K::Enum {
                op: Op::Add,
                id: e.id.clone(),
            },
            Self::EnumRemoved(e) => K::Enum {
                op: Op::Remove,
                id: e.id.clone(),
            },
            Self::EnumRenamed { from, .. } => K::Enum {
                op: Op::Rename,
                id: from.clone(),
            },
            Self::EnumVariantsChanged { id, .. } => K::Enum {
                op: Op::Change,
                id: id.clone(),
            },
            Self::TableAdded(t) => K::Table {
                op: Op::Add,
                id: t.id.clone(),
            },
            Self::TableRemoved(t) => K::Table {
                op: Op::Remove,
                id: t.id.clone(),
            },
            Self::TableRenamed { from, .. } => K::Table {
                op: Op::Rename,
                id: from.clone(),
            },
            Self::ColumnAdded { table, column: c } => column(Op::Add, table, &c.name),
            Self::ColumnRemoved { table, column: c } => column(Op::Remove, table, &c.name),
            Self::ColumnRenamed { table, from, .. } => column(Op::Rename, table, from),
            Self::ColumnChanged { table, to, .. } => column(Op::Change, table, &to.name),
            Self::ForeignKeyAdded { table, fk: f } => fk(Op::Add, table, f),
            Self::ForeignKeyRemoved { table, fk: f } => fk(Op::Remove, table, f),
            Self::IndexAdded { table, index: i } => index(Op::Add, table, i),
            Self::IndexRemoved { table, index: i } => index(Op::Remove, table, i),
            Self::IndexRenamed { table, from, .. } => index(Op::Rename, table, from),
            Self::IndexUnsure { table, to, .. } => index(Op::Change, table, to),
            Self::CheckPresent { table, column } => K::Check {
                table: table.clone(),
                column: column.clone(),
            },
        }
    }
}

/// Mapped live objects are compared against their new identity; mappings whose
/// source or target is missing are ignored (planner reports them).
pub fn diff(live: &Snapshot, entities: &Snapshot, mappings: &Mappings) -> Diff {
    let mut changes = Vec::new();

    for ns in entities.namespaces.difference(&live.namespaces) {
        changes.push(Change::NamespaceAdded(ns.clone()));
    }

    let enum_target = |id: &EnumId| {
        mappings
            .enums
            .get(id)
            .filter(|to| entities.enums.contains_key(*to))
            .unwrap_or(id)
            .clone()
    };
    let mut claimed = BTreeSet::new();
    for (id, live_enum) in &live.enums {
        let target = enum_target(id);
        match entities.enums.get(&target) {
            Some(entity_enum) if claimed.insert(target.clone()) => {
                if *id != target {
                    changes.push(Change::EnumRenamed {
                        from: id.clone(),
                        to: target.clone(),
                    });
                }
                if live_enum.variants != entity_enum.variants {
                    changes.push(Change::EnumVariantsChanged {
                        id: target,
                        from: live_enum.variants.clone(),
                        to: entity_enum.variants.clone(),
                    });
                }
            }
            _ => changes.push(Change::EnumRemoved(live_enum.clone())),
        }
    }
    for (id, entity_enum) in &entities.enums {
        if !claimed.contains(id) {
            changes.push(Change::EnumAdded(entity_enum.clone()));
        }
    }

    let table_target = |id: &TableId| {
        mappings
            .tables
            .get(id)
            .filter(|to| entities.tables.contains_key(*to))
            .unwrap_or(id)
            .clone()
    };
    let mut claimed = BTreeSet::new();
    for (id, live_table) in &live.tables {
        let target = table_target(id);
        match entities.tables.get(&target) {
            Some(entity_table) if claimed.insert(target.clone()) => {
                if *id != target {
                    changes.push(Change::TableRenamed {
                        from: id.clone(),
                        to: target.clone(),
                    });
                }
                diff_table(live_table, entity_table, mappings, &mut changes);
            }
            _ => changes.push(Change::TableRemoved(live_table.clone())),
        }
    }
    for (id, entity_table) in &entities.tables {
        if !claimed.contains(id) {
            changes.push(Change::TableAdded(entity_table.clone()));
        }
    }

    Diff { changes }
}

/// `live` and `entity` are the same table; `entity.id` is its new identity.
fn diff_table(live: &Table, entity: &Table, mappings: &Mappings, changes: &mut Vec<Change>) {
    let id = &entity.id;

    let mut claimed = BTreeSet::new();
    for live_col in &live.columns {
        let name = mappings.column(id, &live_col.name);
        match entity.column(&name) {
            Some(entity_col) if claimed.insert(name.clone()) => {
                if live_col.name != name {
                    changes.push(Change::ColumnRenamed {
                        table: id.clone(),
                        from: live_col.name.clone(),
                        to: name,
                    });
                }
                let aspects = column_aspects(live_col, entity_col, mappings);
                if aspects.any() {
                    changes.push(Change::ColumnChanged {
                        table: id.clone(),
                        from: live_col.clone(),
                        to: entity_col.clone(),
                        aspects,
                    });
                }
            }
            _ => changes.push(Change::ColumnRemoved {
                table: id.clone(),
                column: live_col.clone(),
            }),
        }
    }
    for col in &entity.columns {
        if !claimed.contains(&col.name) {
            changes.push(Change::ColumnAdded {
                table: id.clone(),
                column: col.clone(),
            });
        }
    }
    for column in &entity.checks {
        if claimed.contains(column) {
            changes.push(Change::CheckPresent {
                table: id.clone(),
                column: column.clone(),
            });
        }
    }

    let live_fks: Vec<ForeignKey> = live
        .foreign_keys
        .iter()
        .map(|fk| map_fk(fk, id, mappings))
        .collect();
    for fk in &live_fks {
        if !entity.foreign_keys.contains(fk) {
            changes.push(Change::ForeignKeyRemoved {
                table: id.clone(),
                fk: fk.clone(),
            });
        }
    }
    for fk in &entity.foreign_keys {
        if !live_fks.contains(fk) {
            changes.push(Change::ForeignKeyAdded {
                table: id.clone(),
                fk: fk.clone(),
            });
        }
    }

    let live_indexes = live.indexes.iter().map(|idx| Index {
        columns: idx.columns.iter().map(|c| mappings.column(id, c)).collect(),
        ..idx.clone()
    });
    diff_indexes(id, live_indexes.collect(), &entity.indexes, changes);
}

/// Each declared index claims one live index; unclaimed ones are undeclared.
fn diff_indexes(
    table: &TableId,
    mut live: Vec<Index>,
    declared: &[Index],
    changes: &mut Vec<Change>,
) {
    let added = |index: &Index| Change::IndexAdded {
        table: table.clone(),
        index: index.clone(),
    };
    let removed = |index| Change::IndexRemoved {
        table: table.clone(),
        index,
    };
    let renamed = |from, to: &Index| Change::IndexRenamed {
        table: table.clone(),
        from,
        to: Index {
            name: Some(to.name_on(table)),
            ..to.clone()
        },
    };
    let mut missing = Vec::new();
    let (by_name, by_columns): (Vec<_>, Vec<_>) = declared.iter().partition(|i| i.def.is_some());
    for index in by_name {
        let name = index.name_on(table);
        let Some(i) = live.iter().position(|l| l.is_named(&name)) else {
            missing.push(index);
            continue;
        };
        let from = live.remove(i);
        match from.compare(index) {
            IndexMatch::Same => {}
            IndexMatch::Changed => changes.extend([removed(from), added(index)]),
            IndexMatch::Unsure => changes.push(Change::IndexUnsure {
                table: table.clone(),
                from,
                to: index.clone(),
            }),
        }
    }
    for index in by_columns {
        let name = index.name_on(table);
        // Prefer own name, then `UNIQUE` constraint
        let claimed = (0..live.len())
            .filter(|&i| live[i].is_column_level(index))
            .min_by_key(|&i| match &live[i] {
                l if l.is_named(&name) => 0,
                l if l.name.is_none() || l.is_constraint => 1,
                _ => 2,
            });
        let Some(i) = claimed else {
            changes.push(added(index));
            continue;
        };
        let from = live.remove(i);
        // Generated for old table or column name, which may get reused
        let generated = from.name.as_ref().is_some_and(|n| n.starts_with("idx-"));
        if generated && !from.is_named(&name) {
            changes.push(renamed(from, index));
        }
    }
    for index in missing {
        let same = |l: &Index| l.name.is_some() && l.compare(index) == IndexMatch::Same;
        changes.push(match live.iter().position(same) {
            Some(i) => renamed(live.remove(i), index),
            None => added(index),
        });
    }
    changes.extend(live.into_iter().map(removed));
}

/// Live FK expressed in new identities: own columns, target table, target columns.
pub(super) fn map_fk(fk: &ForeignKey, table: &TableId, mappings: &Mappings) -> ForeignKey {
    let ref_table = mappings.table(&fk.ref_table);
    ForeignKey {
        columns: fk
            .columns
            .iter()
            .map(|c| mappings.column(table, c))
            .collect(),
        ref_columns: fk
            .ref_columns
            .iter()
            .map(|c| mappings.column(&ref_table, c))
            .collect(),
        ref_table,
        ..fk.clone()
    }
}

fn column_aspects(live: &Column, entity: &Column, mappings: &Mappings) -> ColumnAspects {
    ColumnAspects {
        ty: map_enum_type(&live.ty.sql, mappings) != entity.ty.sql,
        nullable: live.nullable != entity.nullable,
        default: live.default != entity.default,
        auto_increment: live.auto_increment != entity.auto_increment,
    }
}

/// Postgres enum columns render as the enum name (or `name[]`); follow enum renames.
fn map_enum_type(sql: &str, mappings: &Mappings) -> String {
    let (base, suffix) = match sql.strip_suffix("[]") {
        Some(base) => (base, "[]"),
        None => (sql, ""),
    };
    mappings
        .enums
        .iter()
        .find(|(from, _)| from.name == base)
        .map_or_else(|| sql.to_owned(), |(_, to)| format!("{}{suffix}", to.name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::migrate::fixtures::*;
    use sea_query::ColumnType;

    fn keys(diff: &Diff) -> Vec<ChangeKey> {
        diff.changes.iter().map(Change::key).collect()
    }

    #[test]
    fn change_key_readable() {
        let column = ChangeKey::Column {
            op: Op::Add,
            table: TableId::new("cake"),
            column: "extra".into(),
        };
        assert_eq!(column.to_string(), "Add column `cake.extra`");
        let index = ChangeKey::Index {
            op: Op::Remove,
            table: TableId::new("cake"),
            name: Some("uq".into()),
            columns: vec!["a".into(), "b".into()],
            unique: true,
        };
        assert_eq!(
            index.to_string(),
            "Remove unique index `uq` on `cake` (a, b)"
        );
    }

    fn index_changes(live: &[Index], entities: &[Index]) -> Vec<String> {
        let side = |indexes: &[Index]| {
            let mut t = table(t("cake"), vec![int("id"), text("name")]);
            t.indexes = indexes.to_vec();
            snap(vec![t])
        };
        keys(&diff(&side(live), &side(entities), &Mappings::default()))
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    fn named(name: &str, index: Index) -> Index {
        Index {
            name: Some(name.into()),
            ..index
        }
    }

    fn table_level(index: Index) -> Index {
        let mut def = sea_query::Index::create();
        for c in &index.columns {
            def.col(sea_query::Alias::new(c));
        }
        Index {
            def: Some(def),
            ..index
        }
    }

    #[test]
    fn table_level_index_edited_in_place() {
        let live = named("i", index(&["name", "id"], false));
        let partial = |sql: &str| Index {
            predicate: Some(sql.into()),
            ..live.clone()
        };
        let changes = |live: &Index, entity: Index| {
            index_changes(std::slice::from_ref(live), &[table_level(entity)])
        };
        let none: [&str; 0] = [];
        assert_eq!(changes(&live, live.clone()), none);
        for edited in [
            named("i", index(&["name", "id"], true)),
            named("i", index(&["id", "name"], false)),
            named("i", index(&["name"], false)),
            Index {
                desc: vec![false, true],
                ..live.clone()
            },
            partial("id > 1"),
        ] {
            let changes = changes(&live, edited);
            assert_eq!(changes.len(), 2, "{changes:?}");
            assert_eq!(changes[0], "Remove index `i` on `cake` (name, id)");
        }
        assert_eq!(changes(&partial("(id > 1)"), partial("id > 1")), none);
        assert_eq!(
            changes(&partial("(id > 1)"), partial("id > 2")),
            ["Change index `i` on `cake` (name, id)"]
        );
    }

    #[test]
    fn index_renames() {
        let i = |name: &str| named(name, index(&["name"], false));
        // Generated name of renamed table or column
        assert_eq!(
            index_changes(&[i("idx-pie-title")], &[i("idx-cake-name")]),
            ["Rename index `idx-pie-title` on `cake` (name)"]
        );
        // Hand-picked name stays
        assert!(index_changes(&[i("by_name")], &[i("idx-cake-name")]).is_empty());
        assert_eq!(
            index_changes(&[i("old")], &[table_level(i("new"))]),
            ["Rename index `old` on `cake` (name)"]
        );
        let long = "idx-".to_owned() + &"x".repeat(80);
        assert!(index_changes(&[i(&long[..63])], &[i(&long)]).is_empty());
        assert!(index_changes(&[i(&long[..63])], &[table_level(i(&long))]).is_empty());
    }

    /// One live index can't stand in for two, nor hide others on same columns.
    #[test]
    fn declared_index_claims_one_live() {
        let plain = index(&["name"], false);
        let live = |name: &str| named(name, plain.clone());
        let own = live("idx-cake-name");
        assert_eq!(
            index_changes(&[live("dup"), own.clone()], std::slice::from_ref(&own)),
            ["Remove index `dup` on `cake` (name)"]
        );
        assert_eq!(
            index_changes(&[live("t")], &[own.clone(), table_level(live("t"))]),
            ["Add index `idx-cake-name` on `cake` (name)"]
        );
        let hash = Index {
            is_custom: true,
            ..live("hash")
        };
        assert_eq!(
            index_changes(&[hash], &[own]),
            [
                "Add index `idx-cake-name` on `cake` (name)",
                "Remove index `hash` on `cake` (name)"
            ]
        );
    }

    #[test]
    fn identical_is_empty() {
        let s = snap(vec![table(t("cake"), vec![int("id"), text("name")])]);
        assert_eq!(diff(&s, &s, &Mappings::default()), Diff::default());
    }

    #[test]
    fn unmapped_rename_is_remove_and_add() {
        let live = snap(vec![table(t("cake"), vec![int("id")])]);
        let entities = snap(vec![table(t("pastry"), vec![int("id")])]);
        assert_eq!(
            keys(&diff(&live, &entities, &Mappings::default())),
            [
                ChangeKey::Table {
                    op: Op::Remove,
                    id: t("cake")
                },
                ChangeKey::Table {
                    op: Op::Add,
                    id: t("pastry")
                },
            ]
        );
    }

    /// Mapped table diffs its columns against the new identity.
    #[test]
    fn mapped_table_shows_inner_changes() {
        let live = snap(vec![table(t("cake"), vec![int("id"), text("name")])]);
        let entities = snap(vec![table(
            t("pastry"),
            vec![int("id"), text("name"), int("size")],
        )]);
        let mappings = Mappings {
            tables: [(t("cake"), t("pastry"))].into(),
            ..Default::default()
        };
        assert_eq!(
            keys(&diff(&live, &entities, &mappings)),
            [
                ChangeKey::Table {
                    op: Op::Rename,
                    id: t("cake")
                },
                ChangeKey::Column {
                    op: Op::Add,
                    table: t("pastry"),
                    column: "size".into()
                },
            ]
        );
    }

    #[test]
    fn namespace_move_via_mapping() {
        let from = TableId::qualified("old", "cake");
        let to = TableId::qualified("new", "cake");
        let mut live = snap(vec![table(from.clone(), vec![int("id")])]);
        live.namespaces.insert("old".into());
        let mut entities = snap(vec![table(to.clone(), vec![int("id")])]);
        entities.namespaces.insert("new".into());
        let mappings = Mappings {
            tables: [(from.clone(), to.clone())].into(),
            ..Default::default()
        };
        assert_eq!(
            diff(&live, &entities, &mappings).changes,
            [
                Change::NamespaceAdded("new".into()),
                Change::TableRenamed { from, to },
            ]
        );
    }

    /// FK pointing at a renamed table is not dropped and re-added.
    #[test]
    fn fk_to_renamed_table_is_rewritten() {
        let mut live_child = table(t("slice"), vec![int("id"), int("cake_id")]);
        live_child.foreign_keys.push(fk("cake_id", t("cake")));
        let mut entity_child = table(t("slice"), vec![int("id"), int("cake_id")]);
        entity_child.foreign_keys.push(fk("cake_id", t("pastry")));
        let live = snap(vec![table(t("cake"), vec![int("id")]), live_child]);
        let entities = snap(vec![table(t("pastry"), vec![int("id")]), entity_child]);
        let mappings = Mappings {
            tables: [(t("cake"), t("pastry"))].into(),
            ..Default::default()
        };
        assert_eq!(
            keys(&diff(&live, &entities, &mappings)),
            [ChangeKey::Table {
                op: Op::Rename,
                id: t("cake")
            }]
        );
    }

    /// Renamed column keeps its index and FK; FK referencing a renamed column too.
    #[test]
    fn column_rename_rewrites_indexes_and_fks() {
        let index = |c: &str| index(&[c], true);
        let mut live_parent = table(t("cake"), vec![int("id"), text("code")]);
        live_parent.indexes.push(index("code"));
        let mut live_child = table(t("slice"), vec![int("id"), text("cake_code")]);
        live_child.foreign_keys.push(ForeignKey {
            ref_columns: vec!["code".into()],
            ..fk("cake_code", t("cake"))
        });

        let mut entity_parent = table(t("cake"), vec![int("id"), text("sku")]);
        entity_parent.indexes.push(index("sku"));
        let mut entity_child = table(t("slice"), vec![int("id"), text("cake_sku")]);
        entity_child.foreign_keys.push(ForeignKey {
            ref_columns: vec!["sku".into()],
            ..fk("cake_sku", t("cake"))
        });

        let mappings = Mappings {
            columns: [
                ((t("cake"), "code".into()), "sku".into()),
                ((t("slice"), "cake_code".into()), "cake_sku".into()),
            ]
            .into(),
            ..Default::default()
        };
        assert_eq!(
            diff(
                &snap(vec![live_parent, live_child]),
                &snap(vec![entity_parent, entity_child]),
                &mappings
            )
            .changes,
            [
                Change::ColumnRenamed {
                    table: t("cake"),
                    from: "code".into(),
                    to: "sku".into()
                },
                Change::ColumnRenamed {
                    table: t("slice"),
                    from: "cake_code".into(),
                    to: "cake_sku".into()
                },
            ]
        );
    }

    #[test]
    fn column_changed_aspects() {
        let live = snap(vec![table(t("cake"), vec![int("id"), text("name")])]);
        let mut name = col("name", ColumnType::Text);
        name.nullable = true;
        let entities = snap(vec![table(t("cake"), vec![int("id"), name])]);
        let changes = diff(&live, &entities, &Mappings::default()).changes;
        assert!(
            matches!(
                &changes[..],
                [Change::ColumnChanged { aspects, .. }]
                    if *aspects == ColumnAspects { ty: true, nullable: true, ..Default::default() }
            ),
            "{changes:?}"
        );
    }

    /// Column using a renamed enum is not reported as a type change.
    #[test]
    fn enum_rename_follows_columns() {
        let live = with_enum(
            snap(vec![table(
                t("cake"),
                vec![int("id"), enum_col("kind", "mood")],
            )]),
            enum_type("mood", &["a", "b"]),
        );
        let entities = with_enum(
            snap(vec![table(
                t("cake"),
                vec![int("id"), enum_col("kind", "feeling")],
            )]),
            enum_type("feeling", &["a", "b"]),
        );
        let mappings = Mappings {
            enums: [(enum_type("mood", &[]).id, enum_type("feeling", &[]).id)].into(),
            ..Default::default()
        };
        assert_eq!(
            keys(&diff(&live, &entities, &mappings)),
            [ChangeKey::Enum {
                op: Op::Rename,
                id: enum_type("mood", &[]).id
            }]
        );
    }

    #[test]
    fn enum_variants_changed() {
        let live = with_enum(snap(vec![]), enum_type("mood", &["a"]));
        let entities = with_enum(snap(vec![]), enum_type("mood", &["a", "b"]));
        assert_eq!(
            diff(&live, &entities, &Mappings::default()).changes,
            [Change::EnumVariantsChanged {
                id: enum_type("mood", &[]).id,
                from: vec!["a".into()],
                to: vec!["a".into(), "b".into()],
            }]
        );
    }

    /// Mapping to a table no entity defines is ignored, not applied.
    #[test]
    fn stale_mapping_ignored() {
        let live = snap(vec![table(t("cake"), vec![int("id")])]);
        let mappings = Mappings {
            tables: [(t("cake"), t("gone"))].into(),
            ..Default::default()
        };
        assert_eq!(diff(&live, &live, &mappings), Diff::default());
    }

    /// Two live tables mapped onto one target: only first claims it.
    #[test]
    fn target_claimed_once() {
        let live = snap(vec![
            table(t("a"), vec![int("id")]),
            table(t("b"), vec![int("id")]),
        ]);
        let entities = snap(vec![table(t("c"), vec![int("id")])]);
        let mappings = Mappings {
            tables: [(t("a"), t("c")), (t("b"), t("c"))].into(),
            ..Default::default()
        };
        assert_eq!(
            keys(&diff(&live, &entities, &mappings)),
            [
                ChangeKey::Table {
                    op: Op::Rename,
                    id: t("a")
                },
                ChangeKey::Table {
                    op: Op::Remove,
                    id: t("b")
                },
            ]
        );
    }
}
