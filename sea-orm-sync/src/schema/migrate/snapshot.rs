#![allow(missing_docs)]

use super::normalize::same_sql;
use crate::{DbBackend, TableId};
use sea_query::{ColumnDef, ColumnType, ForeignKeyAction, IndexCreateStatement};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Normalized model of one database schema: entity side or live side.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub backend: DbBackend,
    /// Non-current namespaces: existing (live) or referenced (entities). Postgres only.
    pub namespaces: BTreeSet<String>,
    pub tables: BTreeMap<TableId, Table>,
    /// Postgres only.
    pub enums: BTreeMap<EnumId, EnumType>,
    /// Live side only: `exclude_index` names matching nothing.
    pub unmatched_excludes: BTreeSet<String>,
}

impl Snapshot {
    pub(crate) fn new(backend: DbBackend) -> Self {
        Self {
            backend,
            namespaces: Default::default(),
            tables: Default::default(),
            enums: Default::default(),
            unmatched_excludes: Default::default(),
        }
    }
}

/// Postgres enum type identity. `namespace: None` = current namespace.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct EnumId {
    pub namespace: Option<String>,
    pub name: String,
}

impl std::fmt::Display for EnumId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.namespace {
            Some(ns) => write!(f, "{ns}.{}", self.name),
            None => f.write_str(&self.name),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumType {
    pub id: EnumId,
    pub variants: Vec<String>,
}

/// Equality ignores `checks`: live side can't introspect them.
#[derive(Debug, Clone)]
pub struct Table {
    pub id: TableId,
    /// Definition order.
    pub columns: Vec<Column>,
    pub primary_key: Vec<String>,
    pub foreign_keys: Vec<ForeignKey>,
    /// Non-primary indexes, incl. unique constraints and single-column `unique`. Sorted.
    pub indexes: Vec<Index>,
    /// Columns carrying a CHECK. Entity side only; never diffed.
    pub checks: Vec<String>,
}

impl PartialEq for Table {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.columns == other.columns
            && self.primary_key == other.primary_key
            && self.foreign_keys == other.foreign_keys
            && self.indexes == other.indexes
    }
}

impl Table {
    pub fn column(&self, name: &str) -> Option<&Column> {
        self.columns.iter().find(|c| c.name == name)
    }
}

/// Equality ignores `renamed_from` and `def`: not schema facts.
#[derive(Clone)]
pub struct Column {
    pub name: String,
    pub ty: NormalizedType,
    pub nullable: bool,
    /// Backend SQL, normalized.
    pub default: Option<String>,
    pub auto_increment: bool,
    /// Entity side only.
    pub renamed_from: Option<String>,
    /// Original definition, for rendering.
    pub def: ColumnDef,
}

/// Omits `def`: noise next to normalized fields.
impl std::fmt::Debug for Column {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Column")
            .field("name", &self.name)
            .field("ty", &self.ty.sql)
            .field("nullable", &self.nullable)
            .field("default", &self.default)
            .field("auto_increment", &self.auto_increment)
            .field("renamed_from", &self.renamed_from)
            .finish()
    }
}

impl PartialEq for Column {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
            && self.ty == other.ty
            && self.nullable == other.nullable
            && self.default == other.default
            && self.auto_increment == other.auto_increment
    }
}

/// Backend-normalized type. Equal `sql` = same type in this backend.
#[derive(Debug, Clone)]
pub struct NormalizedType {
    /// Canonical backend type name, e.g. `varchar(255)`, `timestamp`.
    pub sql: String,
    pub raw: ColumnType,
}

impl PartialEq for NormalizedType {
    fn eq(&self, other: &Self) -> bool {
        self.sql == other.sql
    }
}

/// Equality ignores `name`: SQLite can't introspect it, generated names differ.
#[derive(Debug, Clone, Eq)]
pub struct ForeignKey {
    pub name: Option<String>,
    pub columns: Vec<String>,
    pub ref_table: TableId,
    pub ref_columns: Vec<String>,
    pub on_delete: Option<FkAction>,
    pub on_update: Option<FkAction>,
}

impl PartialEq for ForeignKey {
    fn eq(&self, other: &Self) -> bool {
        self.columns == other.columns
            && self.ref_table == other.ref_table
            && self.ref_columns == other.ref_columns
            && self.on_delete == other.on_delete
            && self.on_update == other.on_update
    }
}

/// [`ForeignKeyAction`] with `Eq`. `NoAction` (the default) folded into `None`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum FkAction {
    Restrict,
    Cascade,
    SetNull,
    SetDefault,
}

impl FkAction {
    pub(crate) fn from_sea(action: Option<ForeignKeyAction>) -> Option<Self> {
        match action? {
            ForeignKeyAction::Restrict => Some(Self::Restrict),
            ForeignKeyAction::Cascade => Some(Self::Cascade),
            ForeignKeyAction::SetNull => Some(Self::SetNull),
            ForeignKeyAction::SetDefault => Some(Self::SetDefault),
            _ => None,
        }
    }

    pub fn to_sea(self) -> ForeignKeyAction {
        match self {
            Self::Restrict => ForeignKeyAction::Restrict,
            Self::Cascade => ForeignKeyAction::Cascade,
            Self::SetNull => ForeignKeyAction::SetNull,
            Self::SetDefault => ForeignKeyAction::SetDefault,
        }
    }
}

/// Equality ignores `name`: generated names differ per side.
#[derive(Debug, Clone)]
pub struct Index {
    pub name: Option<String>,
    /// Column names; SQL for expressions.
    pub columns: Vec<String>,
    /// Parallel to `columns`.
    pub desc: Vec<bool>,
    pub unique: bool,
    /// `WHERE` of partial index, as SQL.
    pub predicate: Option<String>,
    /// Postgres: held by a constraint (drop via `DROP CONSTRAINT`).
    pub is_constraint: bool,
    /// Live side only: has expressions, `INCLUDE` or non-btree method.
    pub is_custom: bool,
    /// Entity side only: table-level index, identified by name. Original, for rendering.
    pub def: Option<IndexCreateStatement>,
}

/// Live index vs table-level one of same name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IndexMatch {
    Same,
    Changed,
    /// SQL text differs, but backends rewrite expressions.
    Unsure,
}

impl Index {
    /// Name used on creation.
    pub(crate) fn name_on(&self, table: &TableId) -> String {
        self.name
            .clone()
            .unwrap_or_else(|| format!("idx-{}-{}", table.name, self.columns.join("-")))
    }

    /// Live `self` has the name `declared` gets. Postgres cuts names to 63 bytes.
    pub(crate) fn is_named(&self, declared: &str) -> bool {
        self.name.as_deref().is_some_and(|live| {
            live == declared
                || declared.len() > 63 && live == &declared[..declared.floor_char_boundary(63)]
        })
    }

    /// `a, b DESC`
    pub(crate) fn describe_columns(&self) -> String {
        let columns = self.columns.iter().zip(&self.desc);
        columns
            .map(|(c, desc)| {
                if *desc {
                    format!("{c} DESC")
                } else {
                    c.clone()
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Live `self` is what column attribute declares.
    pub(crate) fn is_column_level(&self, declared: &Self) -> bool {
        !self.is_custom && self == declared
    }

    /// Live `self` vs table-level `declared`.
    pub(crate) fn compare(&self, declared: &Self) -> IndexMatch {
        if self.unique != declared.unique
            || self.desc != declared.desc
            || self.predicate.is_some() != declared.predicate.is_some()
        {
            return IndexMatch::Changed;
        }
        let plain = declared.def.as_ref().is_none_or(|d| {
            let keys = d.get_index_spec().get_columns();
            d.get_index_type().is_none()
                && d.get_include_columns().is_empty()
                && keys.iter().all(|k| k.get_col_name().is_some())
        });
        if plain && self.is_custom {
            return IndexMatch::Changed;
        }
        let keys = declared
            .def
            .iter()
            .flat_map(|d| d.get_index_spec().get_columns());
        let mut same = true;
        for ((live, entity), key) in self.columns.iter().zip(&declared.columns).zip(keys) {
            if live != entity {
                if key.get_col_name().is_some() {
                    return IndexMatch::Changed;
                }
                same &= same_sql(live, entity);
            }
        }
        if let (Some(live), Some(entity)) = (&self.predicate, &declared.predicate) {
            same &= same_sql(live, entity);
        }
        if same {
            IndexMatch::Same
        } else {
            IndexMatch::Unsure
        }
    }

    fn shape(&self) -> (&[String], &[bool], bool, Option<&str>) {
        (
            &self.columns,
            &self.desc,
            self.unique,
            self.predicate.as_deref(),
        )
    }
}

impl PartialEq for Index {
    fn eq(&self, other: &Self) -> bool {
        self.shape() == other.shape()
    }
}

impl Eq for Index {}

impl PartialOrd for Index {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Index {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.shape().cmp(&other.shape())
    }
}
