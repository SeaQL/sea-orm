#![allow(missing_docs)]
//! Executable schema steps. Drops keep full objects for future `down()`.

use super::snapshot::{Column, EnumId, EnumType, ForeignKey, Index, Table};
use crate::TableId;

#[derive(Debug, Clone, PartialEq)]
pub enum Operation {
    CreateNamespace(String),
    CreateEnum(EnumType),
    RenameEnum {
        from: EnumId,
        to: EnumId,
    },
    DropEnum(EnumType),
    CreateTable(Table),
    /// Rename and/or namespace move.
    RenameTable {
        from: TableId,
        to: TableId,
    },
    DropTable(Table),
    AddColumn {
        table: TableId,
        column: Column,
    },
    RenameColumn {
        table: TableId,
        from: String,
        to: String,
    },
    DropColumn {
        table: TableId,
        column: Column,
    },
    /// Null and/or default; and same type
    AlterColumn {
        table: TableId,
        from: Box<Column>,
        to: Box<Column>,
    },
    AddForeignKey {
        table: TableId,
        fk: ForeignKey,
    },
    DropForeignKey {
        table: TableId,
        fk: ForeignKey,
    },
    CreateIndex {
        table: TableId,
        index: Index,
    },
    RenameIndex {
        table: TableId,
        from: Index,
        to: Index,
    },
    DropIndex {
        table: TableId,
        index: Index,
    },
}

impl Operation {
    /// Loses data.
    pub fn is_destructive(&self) -> bool {
        matches!(
            self,
            Self::DropTable(_) | Self::DropColumn { .. } | Self::DropEnum(_)
        )
    }
}
