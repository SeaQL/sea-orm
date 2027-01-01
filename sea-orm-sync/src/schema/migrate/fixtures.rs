//! Hand-built snapshot pieces for unit tests.

use super::normalize::normalize_type;
use super::snapshot::{Column, EnumId, EnumType, ForeignKey, Index, Snapshot, Table};
use crate::{DbBackend, TableId};
use sea_query::{Alias, ColumnDef, ColumnType, StringLen};

pub(crate) fn t(name: &str) -> TableId {
    TableId::new(name)
}

pub(crate) fn col(name: &str, ty: ColumnType) -> Column {
    Column {
        name: name.into(),
        ty: normalize_type(DbBackend::Postgres, &ty),
        nullable: false,
        default: None,
        auto_increment: false,
        renamed_from: None,
        def: ColumnDef::new_with_type(Alias::new(name), ty),
    }
}

pub(crate) fn int(name: &str) -> Column {
    col(name, ColumnType::Integer)
}

pub(crate) fn text(name: &str) -> Column {
    col(name, ColumnType::String(StringLen::None))
}

pub(crate) fn enum_col(name: &str, enum_name: &str) -> Column {
    col(name, ColumnType::custom(enum_name.to_owned()))
}

pub(crate) fn table(id: TableId, columns: Vec<Column>) -> Table {
    Table {
        id,
        columns,
        primary_key: vec!["id".into()],
        foreign_keys: vec![],
        indexes: vec![],
        checks: vec![],
    }
}

pub(crate) fn fk(column: &str, ref_table: TableId) -> ForeignKey {
    ForeignKey {
        name: None,
        columns: vec![column.into()],
        ref_table,
        ref_columns: vec!["id".into()],
        on_delete: None,
        on_update: None,
    }
}

pub(crate) fn index(columns: &[&str], unique: bool) -> Index {
    Index {
        name: None,
        columns: columns.iter().map(|c| c.to_string()).collect(),
        desc: vec![false; columns.len()],
        unique,
        predicate: None,
        is_constraint: false,
        is_custom: false,
        def: None,
    }
}

/// Postgres snapshot.
pub(crate) fn snap(tables: Vec<Table>) -> Snapshot {
    let mut s = Snapshot::new(DbBackend::Postgres);
    for t in tables {
        s.tables.insert(t.id.clone(), t);
    }
    s
}

pub(crate) fn enum_id(name: &str) -> EnumId {
    EnumId {
        namespace: None,
        name: name.into(),
    }
}

pub(crate) fn enum_type(name: &str, variants: &[&str]) -> EnumType {
    EnumType {
        id: enum_id(name),
        variants: variants.iter().map(|v| v.to_string()).collect(),
    }
}

pub(crate) fn with_enum(mut s: Snapshot, e: EnumType) -> Snapshot {
    s.enums.insert(e.id.clone(), e);
    s
}
