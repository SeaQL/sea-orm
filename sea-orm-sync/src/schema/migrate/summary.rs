//! `Operation → text` for humans.

use super::operation::Operation;
use super::snapshot::{ForeignKey, Index};
use crate::TableId;

/// One-line description, e.g. ``Rename table `a` to `b` ``.
pub fn summarize(op: &Operation) -> String {
    let fk = |table: &TableId, fk: &ForeignKey| {
        format!(
            "`{table}` ({}) → `{}` ({})",
            fk.columns.join(", "),
            fk.ref_table,
            fk.ref_columns.join(", ")
        )
    };
    let index = |table: &TableId, index: &Index| {
        let unique = if index.unique { "unique " } else { "" };
        format!("{unique}index on `{table}` ({})", index.columns.join(", "))
    };
    match op {
        Operation::CreateNamespace(ns) => format!("Create namespace `{ns}`"),
        Operation::CreateEnum(e) => format!("Create enum `{}` ({})", e.id, e.variants.join(", ")),
        Operation::RenameEnum { from, to } => format!("Rename enum `{from}` to `{to}`"),
        Operation::DropEnum(e) => format!("Drop enum `{}`", e.id),
        Operation::CreateTable(t) => format!("Create table `{}`", t.id),
        Operation::RenameTable { from, to } => format!("Rename table `{from}` to `{to}`"),
        Operation::DropTable(t) => format!("Drop table `{}`", t.id),
        Operation::AddColumn { table, column } => {
            let null = if column.nullable { "" } else { " not null" };
            format!(
                "Add column `{table}.{}` {}{null}",
                column.name, column.ty.sql
            )
        }
        Operation::RenameColumn { table, from, to } => {
            format!("Rename column `{table}.{from}` to `{to}`")
        }
        Operation::DropColumn { table, column } => format!("Drop column `{table}.{}`", column.name),
        Operation::AlterColumn { table, from, to } => {
            let mut parts = Vec::new();
            if from.nullable != to.nullable {
                parts.push(
                    if to.nullable {
                        "drop not null"
                    } else {
                        "set not null"
                    }
                    .to_owned(),
                );
            }
            if from.default != to.default {
                parts.push(match &to.default {
                    Some(d) => format!("set default {d}"),
                    None => "drop default".to_owned(),
                });
            }
            format!("Alter column `{table}.{}`: {}", to.name, parts.join(", "))
        }
        Operation::AddForeignKey { table, fk: f } => format!("Add foreign key {}", fk(table, f)),
        Operation::DropForeignKey { table, fk: f } => format!("Drop foreign key {}", fk(table, f)),
        Operation::CreateIndex { table, index: i } => format!("Create {}", index(table, i)),
        Operation::DropIndex { table, index: i } => format!("Drop {}", index(table, i)),
    }
}
