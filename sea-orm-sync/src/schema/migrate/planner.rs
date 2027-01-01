#![allow(missing_docs)]
//! `snapshots + decisions + exclusions → Plan`. Pure, deterministic.

use super::compat;
use super::diff::{Change, ChangeKey, ColumnAspects, Diff, Mappings, diff, map_fk};
use super::operation::Operation;
use super::snapshot::{Column, EnumId, ForeignKey, Index, Snapshot, Table};
use crate::{DbBackend, DbErr, TableId};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Display;

/// Removed object that may have been renamed.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum QuestionId {
    /// `from`: live table.
    RenameTable {
        from: TableId,
    },
    /// `table`: entity table, i.e. after table renames.
    RenameColumn {
        table: TableId,
        from: String,
    },
    RenameEnum {
        from: EnumId,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ChoiceId {
    RenameTable(TableId),
    RenameColumn(String),
    RenameEnum(EnumId),
    /// Not a rename: drop it, create candidates.
    Unrelated,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    pub id: QuestionId,
    pub prompt: String,
    pub choices: Vec<Choice>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub id: ChoiceId,
    pub label: String,
    /// Loses data.
    pub destructive: bool,
}

/// User's answers for one migration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decisions {
    /// JSON: list of `[question, choice]`; struct keys can't be object keys.
    #[serde(with = "pairs")]
    pub answers: BTreeMap<QuestionId, ChoiceId>,
}

impl Decisions {
    /// One line per answer, e.g. ``Column `cake.name` renamed to `title` ``.
    pub fn describe(&self) -> Vec<String> {
        self.answers
            .iter()
            .map(|(q, c)| {
                let what = subject(q);
                let to = match c {
                    ChoiceId::RenameTable(to) => to.to_string(),
                    ChoiceId::RenameColumn(to) => to.clone(),
                    ChoiceId::RenameEnum(to) => to.to_string(),
                    ChoiceId::Unrelated => return format!("{what} not renamed: dropped"),
                };
                format!("{what} renamed to `{to}`")
            })
            .collect()
    }

    /// Rename answers as mappings. Errors on choice not fitting its question.
    pub fn mappings(&self) -> Result<Mappings, DbErr> {
        let mut m = Mappings::default();
        for (q, c) in &self.answers {
            match (q, c) {
                (_, ChoiceId::Unrelated) => {}
                (QuestionId::RenameTable { from }, ChoiceId::RenameTable(to)) => {
                    m.tables.insert(from.clone(), to.clone());
                }
                (QuestionId::RenameColumn { table, from }, ChoiceId::RenameColumn(to)) => {
                    m.columns.insert((table.clone(), from.clone()), to.clone());
                }
                (QuestionId::RenameEnum { from }, ChoiceId::RenameEnum(to)) => {
                    m.enums.insert(from.clone(), to.clone());
                }
                _ => {
                    return Err(DbErr::Custom(format!(
                        "Answer {c:?} does not fit question about {}",
                        subject(q)
                    )));
                }
            }
        }
        Ok(m)
    }
}

/// E.g. ``Column `cake.name` ``.
fn subject(q: &QuestionId) -> String {
    match q {
        QuestionId::RenameTable { from } => format!("Table `{from}`"),
        QuestionId::RenameColumn { table, from } => format!("Column `{table}.{from}`"),
        QuestionId::RenameEnum { from } => format!("Enum `{from}`"),
    }
}

mod pairs {
    use super::*;

    pub fn serialize<S: Serializer>(
        m: &BTreeMap<QuestionId, ChoiceId>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        s.collect_seq(m)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<BTreeMap<QuestionId, ChoiceId>, D::Error> {
        Ok(Vec::<(QuestionId, ChoiceId)>::deserialize(d)?
            .into_iter()
            .collect())
    }
}

/// Non-blocking notice; change produced no operation or needs care.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Warning {
    pub key: ChangeKey,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlannedOperation {
    pub key: ChangeKey,
    pub op: Operation,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Plan {
    /// Ordered. Withheld and excluded changes absent.
    pub operations: Vec<PlannedOperation>,
    /// Open; plan complete when empty.
    pub questions: Vec<Question>,
    pub warnings: Vec<Warning>,
    /// Answers matching no current question.
    pub stale_answers: Vec<QuestionId>,
}

impl Plan {
    pub fn is_complete(&self) -> bool {
        self.questions.is_empty()
    }
}

/// Errors on choices not fitting questions, target chosen twice, swaps/chains,
/// excluded changes with kept dependents.
pub fn plan(
    live: &Snapshot,
    entities: &Snapshot,
    decisions: &Decisions,
    excluded: &BTreeSet<ChangeKey>,
) -> Result<Plan, DbErr> {
    let backend = entities.backend;
    let mut stale = BTreeSet::new();
    let mappings = mappings(live, entities, decisions, &mut stale)?;
    let diff = diff(live, entities, &mappings);

    let mut asker = Asker {
        decisions,
        questions: Vec::new(),
        withheld: BTreeSet::new(),
        used: BTreeSet::new(),
    };
    asker.ask_all(backend, &diff, &table_pairs(live, entities, &mappings));
    stale.extend(
        decisions
            .answers
            .iter()
            .filter(|(id, c)| **c == ChoiceId::Unrelated && !asker.used.contains(*id))
            .map(|(id, _)| id.clone()),
    );

    let mut operations = Vec::new();
    let mut warnings = Vec::new();
    // Objects still used by changes that only got a warning
    let mut kept = BTreeSet::new();
    for change in diff.changes {
        let key = change.key();
        if asker.withheld.contains(&key) {
            continue;
        }
        let refs = match &change {
            Change::ForeignKeyRemoved { table, fk } => fk_refs(table, fk),
            Change::ColumnChanged { from, .. } => vec![enum_of(from)],
            _ => vec![],
        };
        let before = operations.len();
        convert(change, key, backend, &mut operations, &mut warnings);
        if operations.len() == before {
            kept.extend(refs);
        }
    }
    keep_referenced(&mut operations, kept, &mut warnings);
    let dropped: BTreeSet<TableId> = operations
        .iter()
        .filter(|o| !excluded.contains(&o.key))
        .filter_map(|o| match &o.op {
            Operation::DropTable(t) => Some(t.id.clone()),
            _ => None,
        })
        .collect();
    free_index_names(&mut operations, live, &dropped);
    keep_fk_indexes(
        &mut operations,
        live,
        &mappings,
        &dropped,
        excluded,
        &mut warnings,
    );
    check_exclusions(&operations, excluded)?;
    operations.retain(|o| !excluded.contains(&o.key));
    warn_taken_index_names(&operations, live, &mappings, &mut warnings);
    warn_unmatched_excludes(&operations, live, &mut warnings);
    warnings.retain(|w| !excluded.contains(&w.key));

    Ok(Plan {
        operations: order(operations),
        questions: asker.questions,
        warnings,
        stale_answers: stale.into_iter().collect(),
    })
}

/// Valid rename answers plus applicable `renamed_from`. Invalid answers go to `stale`.
fn mappings(
    live: &Snapshot,
    entities: &Snapshot,
    decisions: &Decisions,
    stale: &mut BTreeSet<QuestionId>,
) -> Result<Mappings, DbErr> {
    let answered = decisions.mappings()?;
    let mut m = Mappings::default();

    for (from, to) in &answered.enums {
        let twice = answered.enums.values().filter(|t| *t == to).count() > 1;
        rename_conflict(twice, answered.enums.contains_key(to), from, to)?;
        let valid = match (live.enums.get(from), entities.enums.get(to)) {
            (Some(l), Some(e)) => {
                !entities.enums.contains_key(from)
                    && !live.enums.contains_key(to)
                    && compat::enum_candidate(l, e)
            }
            _ => false,
        };
        if valid {
            m.enums.insert(from.clone(), to.clone());
        } else {
            stale.insert(QuestionId::RenameEnum { from: from.clone() });
        }
    }

    for (from, to) in &answered.tables {
        let twice = answered.tables.values().filter(|t| *t == to).count() > 1;
        rename_conflict(twice, answered.tables.contains_key(to), from, to)?;
        let valid = match (live.tables.get(from), entities.tables.get(to)) {
            (Some(l), Some(e)) => {
                !entities.tables.contains_key(from)
                    && !live.tables.contains_key(to)
                    && compat::table_candidate(entities.backend, l, e)
            }
            _ => false,
        };
        if valid {
            m.tables.insert(from.clone(), to.clone());
        } else {
            stale.insert(QuestionId::RenameTable { from: from.clone() });
        }
    }

    let pairs = table_pairs(live, entities, &m);
    for ((table, from), to) in &answered.columns {
        let twice = answered
            .columns
            .iter()
            .filter(|((t, _), c)| t == table && *c == to)
            .count()
            > 1;
        let chained = answered.columns.contains_key(&(table.clone(), to.clone()));
        rename_conflict(
            twice,
            chained,
            format!("{table}.{from}"),
            format!("{table}.{to}"),
        )?;
        let valid =
            pairs
                .get(table)
                .is_some_and(|(l, e)| match (position(l, from), position(e, to)) {
                    (Some(i), Some(j)) => {
                        e.column(from).is_none()
                            && l.column(to).is_none()
                            && compat::column_candidate(i, &l.columns[i], j, &e.columns[j])
                    }
                    _ => false,
                });
        if valid {
            m.columns.insert((table.clone(), from.clone()), to.clone());
        } else {
            stale.insert(QuestionId::RenameColumn {
                table: table.clone(),
                from: from.clone(),
            });
        }
    }

    // `renamed_from` only when source exists live and target doesn't; else silent no-op
    for (table, (l, e)) in &pairs {
        for c in &e.columns {
            let Some(src) = &c.renamed_from else { continue };
            let key = (table.clone(), src.clone());
            let applies = l.column(src).is_some()
                && l.column(&c.name).is_none()
                && e.column(src).is_none()
                && !m.columns.contains_key(&key)
                && !m
                    .columns
                    .iter()
                    .any(|((t, _), to)| t == table && *to == c.name);
            if applies {
                m.columns.insert(key, c.name.clone());
            }
        }
    }
    Ok(m)
}

fn rename_conflict(
    twice: bool,
    chained: bool,
    from: impl Display,
    to: impl Display,
) -> Result<(), DbErr> {
    if twice {
        return Err(DbErr::Custom(format!(
            "`{to}` chosen as new name of more than one object"
        )));
    }
    if chained {
        return Err(DbErr::Custom(format!(
            "Renaming `{from}` to `{to}` needs `{to}` renamed first; swaps and chains are not supported"
        )));
    }
    Ok(())
}

/// Entity table id → (live, entity) under table mappings.
fn table_pairs<'a>(
    live: &'a Snapshot,
    entities: &'a Snapshot,
    m: &Mappings,
) -> BTreeMap<TableId, (&'a Table, &'a Table)> {
    live.tables
        .values()
        .filter_map(|l| {
            let to = m.tables.get(&l.id).unwrap_or(&l.id);
            entities.tables.get(to).map(|e| (e.id.clone(), (l, e)))
        })
        .collect()
}

fn position(table: &Table, column: &str) -> Option<usize> {
    table.columns.iter().position(|c| c.name == column)
}

/// Open questions and changes they withhold.
struct Asker<'a> {
    decisions: &'a Decisions,
    questions: Vec<Question>,
    withheld: BTreeSet<ChangeKey>,
    /// `Unrelated` answers matching a question.
    used: BTreeSet<QuestionId>,
}

impl Asker<'_> {
    /// Removed object with candidates and no answer ⇒ question; it and its candidates withheld.
    fn ask(
        &mut self,
        id: QuestionId,
        kind: &str,
        what: String,
        removed: ChangeKey,
        candidates: Vec<(ChangeKey, ChoiceId, String)>,
    ) {
        if candidates.is_empty() {
            return;
        }
        if self.decisions.answers.get(&id) == Some(&ChoiceId::Unrelated) {
            self.used.insert(id);
            return;
        }
        self.withheld.insert(removed);
        let mut choices: Vec<Choice> = candidates
            .into_iter()
            .map(|(key, id, to)| {
                self.withheld.insert(key);
                Choice {
                    id,
                    label: format!("Renamed to `{to}`"),
                    destructive: false,
                }
            })
            .collect();
        choices.push(Choice {
            id: ChoiceId::Unrelated,
            label: format!("Not renamed: drop {} `{what}`", kind.to_lowercase()),
            destructive: true,
        });
        self.questions.push(Question {
            id,
            prompt: format!(
                "{kind} `{what}` exists in database but not in entities. Was it renamed?"
            ),
            choices,
        });
    }

    fn ask_all(
        &mut self,
        backend: DbBackend,
        diff: &Diff,
        pairs: &BTreeMap<TableId, (&Table, &Table)>,
    ) {
        let mut enums = Vec::new();
        let mut tables = Vec::new();
        let mut columns = Vec::new();
        for c in &diff.changes {
            match c {
                Change::EnumAdded(e) => enums.push((c.key(), e)),
                Change::TableAdded(t) => tables.push((c.key(), t)),
                Change::ColumnAdded { table, column } => columns.push((c.key(), table, column)),
                _ => {}
            }
        }
        for c in &diff.changes {
            match c {
                Change::EnumRemoved(from) => {
                    let candidates = enums
                        .iter()
                        .filter(|(_, to)| compat::enum_candidate(from, to))
                        .map(|(k, to)| {
                            (
                                k.clone(),
                                ChoiceId::RenameEnum(to.id.clone()),
                                to.id.to_string(),
                            )
                        })
                        .collect();
                    let id = QuestionId::RenameEnum {
                        from: from.id.clone(),
                    };
                    self.ask(id, "Enum", from.id.to_string(), c.key(), candidates);
                }
                Change::TableRemoved(from) => {
                    let candidates = tables
                        .iter()
                        .filter(|(_, to)| compat::table_candidate(backend, from, to))
                        .map(|(k, to)| {
                            (
                                k.clone(),
                                ChoiceId::RenameTable(to.id.clone()),
                                to.id.to_string(),
                            )
                        })
                        .collect();
                    let id = QuestionId::RenameTable {
                        from: from.id.clone(),
                    };
                    self.ask(id, "Table", from.id.to_string(), c.key(), candidates);
                }
                Change::ColumnRemoved {
                    table,
                    column: from,
                } => {
                    let Some((l, e)) = pairs.get(table) else {
                        continue;
                    };
                    let Some(i) = position(l, &from.name) else {
                        continue;
                    };
                    let candidates = columns
                        .iter()
                        .filter(|(_, t, to)| {
                            *t == table
                                && position(e, &to.name)
                                    .is_some_and(|j| compat::column_candidate(i, from, j, to))
                        })
                        .map(|(k, _, to)| {
                            (
                                k.clone(),
                                ChoiceId::RenameColumn(to.name.clone()),
                                to.name.clone(),
                            )
                        })
                        .collect();
                    let id = QuestionId::RenameColumn {
                        table: table.clone(),
                        from: from.name.clone(),
                    };
                    self.ask(
                        id,
                        "Column",
                        format!("{table}.{}", from.name),
                        c.key(),
                        candidates,
                    );
                }
                _ => {}
            }
        }
    }
}

/// Operation, or warning when change produces none.
fn convert(
    change: Change,
    key: ChangeKey,
    backend: DbBackend,
    operations: &mut Vec<PlannedOperation>,
    warnings: &mut Vec<Warning>,
) {
    let mut warn = |message: String| {
        warnings.push(Warning {
            key: key.clone(),
            message,
        })
    };
    let sqlite = backend == DbBackend::Sqlite;
    let op = match change {
        Change::NamespaceAdded(ns) => Operation::CreateNamespace(ns),
        Change::EnumAdded(e) => Operation::CreateEnum(e),
        Change::EnumRemoved(e) => Operation::DropEnum(e),
        Change::EnumRenamed { from, to } => Operation::RenameEnum { from, to },
        Change::EnumVariantsChanged { id, from, to } => {
            return warn(format!(
                "Enum `{id}` variants changed from {from:?} to {to:?}; write this migration manually"
            ));
        }
        Change::TableAdded(t) => Operation::CreateTable(t),
        Change::TableRemoved(t) => Operation::DropTable(t),
        Change::TableRenamed { from, to } => Operation::RenameTable { from, to },
        Change::ColumnAdded { table, column } => {
            if !column.nullable && column.default.is_none() && !column.auto_increment {
                warn(format!(
                    "Column `{table}.{}` is NOT NULL without default: fails if table has rows. \
                     Give it a default (`default_value`), make it `Option`, or edit the \
                     migration to backfill",
                    column.name
                ));
            }
            Operation::AddColumn { table, column }
        }
        Change::ColumnRemoved { table, column } => Operation::DropColumn { table, column },
        Change::ColumnRenamed { table, from, to } => Operation::RenameColumn { table, from, to },
        Change::ColumnChanged {
            table,
            from,
            to,
            aspects,
        } if !sqlite && !aspects.ty && !aspects.auto_increment => {
            if aspects.nullable && !to.nullable {
                warn(format!(
                    "Column `{table}.{}` becomes NOT NULL: fails if it holds NULLs. \
                     Edit the migration to backfill first",
                    to.name
                ));
            }
            Operation::AlterColumn {
                table,
                from: Box::new(from),
                to: Box::new(to),
            }
        }
        Change::ColumnChanged {
            table,
            from,
            to,
            aspects,
        } => {
            return warn(format!(
                "Column `{table}.{}` differs ({}); left untouched, alter it manually",
                to.name,
                describe(&from, &to, aspects)
            ));
        }
        Change::ForeignKeyAdded { table, .. } | Change::ForeignKeyRemoved { table, .. }
            if sqlite =>
        {
            return warn(format!(
                "SQLite can't alter foreign keys of existing table `{table}`; rebuild it manually"
            ));
        }
        Change::ForeignKeyRemoved { table, fk } if fk.name.is_none() => {
            return warn(format!(
                "Foreign key on `{table}` ({}) has no name; drop it manually",
                fk.columns.join(", ")
            ));
        }
        Change::IndexRemoved { table, index } if index.name.is_none() => {
            return warn(format!(
                "Unnamed index on `{table}` ({}) can't be dropped; rebuild table manually",
                index.columns.join(", ")
            ));
        }
        Change::ForeignKeyAdded { table, fk } => Operation::AddForeignKey { table, fk },
        Change::ForeignKeyRemoved { table, fk } => Operation::DropForeignKey { table, fk },
        Change::IndexAdded { table, index } => Operation::CreateIndex { table, index },
        Change::IndexRemoved { table, index } => Operation::DropIndex { table, index },
        // SQLite can't rename
        Change::IndexRenamed { table, from, to } if sqlite => {
            operations.push(PlannedOperation {
                key: key.clone(),
                op: Operation::DropIndex {
                    table: table.clone(),
                    index: from,
                },
            });
            Operation::CreateIndex { table, index: to }
        }
        Change::IndexRenamed { table, from, to } => Operation::RenameIndex { table, from, to },
        Change::IndexUnsure { table, from, to } => {
            let sql = |i: &Index| match &i.predicate {
                Some(p) => format!("({}) WHERE {p}", i.describe_columns()),
                None => format!("({})", i.describe_columns()),
            };
            return warn(format!(
                "Index `{}` on `{table}` may have changed: database has `{}`, entity `{}`. If so, rename it to recreate",
                to.name_on(&table),
                sql(&from),
                sql(&to)
            ));
        }
        Change::CheckPresent { table, column } => {
            return warn(format!(
                "Column `{table}.{column}` has a CHECK constraint; CHECKs aren't diffed, verify manually"
            ));
        }
    };
    operations.push(PlannedOperation { key, op });
}

fn describe(from: &Column, to: &Column, a: ColumnAspects) -> String {
    let mut parts = Vec::new();
    if a.ty {
        parts.push(format!("type {} → {}", from.ty.sql, to.ty.sql));
    }
    if a.nullable {
        parts.push(format!("nullable {} → {}", from.nullable, to.nullable));
    }
    if a.default {
        parts.push(format!("default {:?} → {:?}", from.default, to.default));
    }
    if a.auto_increment {
        parts.push(format!(
            "auto increment {} → {}",
            from.auto_increment, to.auto_increment
        ));
    }
    parts.join(", ")
}

/// Schema object an operation creates or relies on.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Object {
    Namespace(String),
    /// By name: Postgres renders enum columns unqualified.
    Enum(String),
    Table(TableId),
    Column(TableId, String),
}

fn provides(op: &Operation) -> Vec<Object> {
    match op {
        Operation::CreateNamespace(ns) => vec![Object::Namespace(ns.clone())],
        Operation::CreateEnum(e) => vec![Object::Enum(e.id.name.clone())],
        Operation::RenameEnum { to, .. } => vec![Object::Enum(to.name.clone())],
        Operation::CreateTable(t) => vec![Object::Table(t.id.clone())],
        Operation::RenameTable { to, .. } => vec![Object::Table(to.clone())],
        Operation::AddColumn { table, column } => {
            vec![Object::Column(table.clone(), column.name.clone())]
        }
        Operation::RenameColumn { table, to, .. } => {
            vec![Object::Column(table.clone(), to.clone())]
        }
        _ => vec![],
    }
}

fn table_obj(t: &TableId) -> Object {
    Object::Table(t.clone())
}

fn column_objs(t: &TableId, cs: &[String]) -> Vec<Object> {
    cs.iter()
        .map(|c| Object::Column(t.clone(), c.clone()))
        .collect()
}

fn enum_of(c: &Column) -> Object {
    Object::Enum(c.ty.sql.trim_end_matches("[]").to_owned())
}

/// FK columns plus target table and columns.
fn fk_refs(t: &TableId, fk: &ForeignKey) -> Vec<Object> {
    let mut out = column_objs(t, &fk.columns);
    out.push(table_obj(&fk.ref_table));
    out.extend(column_objs(&fk.ref_table, &fk.ref_columns));
    out
}

fn requires(op: &Operation) -> Vec<Object> {
    let namespace = |t: &TableId| t.namespace.clone().map(Object::Namespace);
    let mut out = Vec::new();
    match op {
        Operation::CreateTable(t) => {
            out.extend(namespace(&t.id));
            out.extend(t.columns.iter().map(enum_of));
            for fk in t.foreign_keys.iter().filter(|fk| fk.ref_table != t.id) {
                out.push(table_obj(&fk.ref_table));
                out.extend(column_objs(&fk.ref_table, &fk.ref_columns));
            }
        }
        Operation::RenameTable { to, .. } => out.extend(namespace(to)),
        Operation::AddColumn { table: t, column } => {
            out.push(table_obj(t));
            out.push(enum_of(column));
        }
        Operation::AddForeignKey { table: t, fk } => {
            out.push(table_obj(t));
            out.extend(fk_refs(t, fk));
        }
        Operation::CreateIndex { table: t, index }
        | Operation::RenameIndex {
            table: t,
            from: index,
            ..
        } => {
            out.push(table_obj(t));
            out.extend(column_objs(t, &index.columns));
        }
        Operation::AlterColumn { table: t, to, .. } => {
            out.push(table_obj(t));
            out.push(Object::Column(t.clone(), to.name.clone()));
        }
        Operation::RenameColumn { table: t, .. }
        | Operation::DropColumn { table: t, .. }
        | Operation::DropForeignKey { table: t, .. }
        | Operation::DropIndex { table: t, .. } => out.push(table_obj(t)),
        Operation::CreateNamespace(_)
        | Operation::CreateEnum(_)
        | Operation::RenameEnum { .. }
        | Operation::DropEnum(_)
        | Operation::DropTable(_) => {}
    }
    out
}

/// Objects still referenced when this drop is skipped.
fn retains(op: &Operation) -> Vec<Object> {
    match op {
        Operation::DropForeignKey { table: t, fk } => fk_refs(t, fk),
        Operation::DropTable(t) => t
            .foreign_keys
            .iter()
            .filter(|fk| fk.ref_table != t.id)
            .flat_map(|fk| fk_refs(&t.id, fk))
            .chain(t.columns.iter().map(enum_of))
            .collect(),
        Operation::DropColumn { column, .. } => vec![enum_of(column)],
        _ => vec![],
    }
}

/// Objects this drop removes; fails while still referenced.
fn removes(op: &Operation) -> Vec<Object> {
    match op {
        Operation::DropTable(t) => vec![table_obj(&t.id)],
        Operation::DropColumn { table: t, column } => {
            vec![Object::Column(t.clone(), column.name.clone())]
        }
        Operation::DropEnum(e) => vec![Object::Enum(e.id.name.clone())],
        _ => vec![],
    }
}

/// Withholds drops of `kept` objects, transitively, with warning.
fn keep_referenced(
    operations: &mut Vec<PlannedOperation>,
    mut kept: BTreeSet<Object>,
    warnings: &mut Vec<Warning>,
) {
    loop {
        let (blocked, rest): (Vec<_>, Vec<_>) = operations
            .drain(..)
            .partition(|o| removes(&o.op).iter().any(|obj| kept.contains(obj)));
        *operations = rest;
        if blocked.is_empty() {
            return;
        }
        for o in blocked {
            kept.extend(retains(&o.op));
            warnings.push(Warning {
                message: format!(
                    "{} kept: still used by a change left for manual migration",
                    o.key
                ),
                key: o.key,
            });
        }
    }
}

/// Excluded operation a kept one relies on ⇒ error listing dependents.
/// Skipped create leaves object missing; skipped drop leaves it referenced.
fn check_exclusions(
    operations: &[PlannedOperation],
    excluded: &BTreeSet<ChangeKey>,
) -> Result<(), DbErr> {
    let (skipped, kept): (Vec<_>, Vec<_>) =
        operations.iter().partition(|o| excluded.contains(&o.key));
    let by_object = |f: fn(&Operation) -> Vec<Object>| -> BTreeMap<Object, &ChangeKey> {
        skipped
            .iter()
            .flat_map(|o| f(&o.op).into_iter().map(move |obj| (obj, &o.key)))
            .collect()
    };
    let (missing, referenced) = (by_object(provides), by_object(retains));
    let mut dependents: BTreeMap<&ChangeKey, BTreeSet<&ChangeKey>> = BTreeMap::new();
    for o in kept {
        let blocked = requires(&o.op)
            .into_iter()
            .filter_map(|obj| missing.get(&obj))
            .chain(
                removes(&o.op)
                    .into_iter()
                    .filter_map(|obj| referenced.get(&obj)),
            );
        for &key in blocked {
            dependents.entry(key).or_default().insert(&o.key);
        }
    }
    if dependents.is_empty() {
        return Ok(());
    }
    let list: Vec<String> = dependents
        .iter()
        .map(|(k, d)| {
            let d: Vec<String> = d.iter().map(ToString::to_string).collect();
            format!("{k} is needed by: {}", d.join(", "))
        })
        .collect();
    Err(DbErr::Custom(format!(
        "Can't exclude changes kept ones depend on. {}",
        list.join("; ")
    )))
}

/// Namespace an index name must be unique in; `None` on MySQL, where it's the table.
fn index_scope(backend: DbBackend, table: &TableId) -> (Option<String>, Option<TableId>) {
    match backend {
        DbBackend::MySql => (None, Some(table.clone())),
        _ => (table.namespace.clone(), None),
    }
}

/// Index names `op` introduces.
fn new_index_names(op: &Operation) -> Vec<(&TableId, String)> {
    match op {
        Operation::CreateIndex { table, index }
        | Operation::RenameIndex {
            table, to: index, ..
        } => vec![(table, index.name_on(table))],
        Operation::CreateTable(t) => {
            let named = t.indexes.iter().filter(|i| i.name.is_some());
            named.map(|i| (&t.id, i.name_on(&t.id))).collect()
        }
        _ => vec![],
    }
}

/// Tables are dropped last: drop their indexes earlier if names are needed.
fn free_index_names(
    operations: &mut Vec<PlannedOperation>,
    live: &Snapshot,
    dropped: &BTreeSet<TableId>,
) {
    let needed: Vec<_> = operations
        .iter()
        .flat_map(|o| new_index_names(&o.op))
        .map(|(table, name)| (index_scope(live.backend, table), name))
        .collect();
    for table in dropped.iter().filter_map(|id| live.tables.get(id)) {
        let scope = index_scope(live.backend, &table.id);
        for index in &table.indexes {
            if needed
                .iter()
                .any(|(s, name)| *s == scope && index.is_named(name))
            {
                let change = Change::IndexRemoved {
                    table: table.id.clone(),
                    index: index.clone(),
                };
                operations.push(PlannedOperation {
                    key: change.key(),
                    op: Operation::DropIndex {
                        table: table.id.clone(),
                        index: index.clone(),
                    },
                });
            }
        }
    }
}

/// Withholds index drops a remaining FK relies on. FK of a dropped table is dropped first.
fn keep_fk_indexes(
    operations: &mut Vec<PlannedOperation>,
    live: &Snapshot,
    mappings: &Mappings,
    dropped: &BTreeSet<TableId>,
    excluded: &BTreeSet<ChangeKey>,
    warnings: &mut Vec<Warning>,
) {
    let mysql = live.backend == DbBackend::MySql;
    let sqlite = live.backend == DbBackend::Sqlite;
    let active = |o: &&PlannedOperation| !excluded.contains(&o.key);
    let fks: Vec<(TableId, ForeignKey)> = live
        .tables
        .values()
        .flat_map(|t| {
            let id = mappings.table(&t.id);
            let fks = t.foreign_keys.iter().map(|fk| map_fk(fk, &id, mappings));
            fks.map(|fk| (id.clone(), fk)).collect::<Vec<_>>()
        })
        .filter(|(id, fk)| {
            !operations.iter().filter(active).any(
                |o| matches!(&o.op, Operation::DropForeignKey { table, fk: f } if table == id && f == fk),
            )
        })
        .collect();
    let sorted = |columns: &[String]| columns.iter().cloned().collect::<BTreeSet<_>>();
    // MySQL needs index starting with FK columns on both sides, others unique target
    let serves = |index: &Index, columns: &[String]| match mysql {
        true => index.columns.starts_with(columns),
        false => {
            index.unique
                && !index.is_custom
                && index.predicate.is_none()
                && sorted(&index.columns) == sorted(columns)
        }
    };
    let mut fk_drops: Vec<PlannedOperation> = Vec::new();
    let mut kept: Vec<(TableId, String)> = Vec::new();
    for o in operations.iter().filter(active) {
        let Operation::DropIndex { table, index } = &o.op else {
            continue;
        };
        let drops = |i: &Index| {
            operations.iter().filter(active).any(
                |o| matches!(&o.op, Operation::DropIndex { table: t, index } if t == table && index.name == i.name),
            )
        };
        let live_table = live
            .tables
            .values()
            .find(|t| mappings.table(&t.id) == *table);
        let mut others: Vec<Index> = Vec::new();
        if let Some(t) = live_table {
            let map = |columns: &[String]| -> Vec<String> {
                columns.iter().map(|c| mappings.column(table, c)).collect()
            };
            others.extend(t.indexes.iter().filter(|i| !drops(i)).map(|i| Index {
                columns: map(&i.columns),
                ..i.clone()
            }));
            others.push(Index {
                name: None,
                columns: map(&t.primary_key),
                unique: true,
                predicate: None,
                is_custom: false,
                ..index.clone()
            });
        }
        // SQLite checks on writes only, so later create counts
        others.extend(
            operations
                .iter()
                .filter(active)
                .filter_map(|o| match &o.op {
                    Operation::CreateIndex { table: t, index } if sqlite && t == table => {
                        Some(index.clone())
                    }
                    _ => None,
                }),
        );
        for (id, fk) in &fks {
            let needs = |columns: &[String]| {
                serves(index, columns) && !others.iter().any(|i| serves(i, columns))
            };
            let used = fk.ref_table == *table && needs(&fk.ref_columns)
                || mysql && id == table && needs(&fk.columns);
            if !used {
                continue;
            }
            if dropped.contains(id) {
                let change = Change::ForeignKeyRemoved {
                    table: id.clone(),
                    fk: fk.clone(),
                };
                let key = change.key();
                if !sqlite && fk.name.is_some() && !fk_drops.iter().any(|o| o.key == key) {
                    fk_drops.push(PlannedOperation {
                        key,
                        op: Operation::DropForeignKey {
                            table: id.clone(),
                            fk: fk.clone(),
                        },
                    });
                }
                continue;
            }
            let name = index.name_on(table);
            warnings.push(Warning {
                key: o.key.clone(),
                message: format!(
                    "Index `{name}` on `{table}` kept: foreign key `{id}` ({}) → `{}` ({}) needs it. \
                     Change it manually",
                    fk.columns.join(", "),
                    fk.ref_table,
                    fk.ref_columns.join(", ")
                ),
            });
            kept.push((table.clone(), name));
            break;
        }
    }
    // Drop and its replacement of same name
    operations.retain(|o| match &o.op {
        Operation::DropIndex { table, index } | Operation::CreateIndex { table, index } => {
            !kept.contains(&(table.clone(), index.name_on(table)))
        }
        _ => true,
    });
    operations.extend(fk_drops);
}

fn warn_taken_index_names(
    operations: &[PlannedOperation],
    live: &Snapshot,
    mappings: &Mappings,
    warnings: &mut Vec<Warning>,
) {
    let mut taken = BTreeMap::new();
    for t in live.tables.values() {
        let id = mappings.table(&t.id);
        for name in t.indexes.iter().filter_map(|i| i.name.clone()) {
            taken.insert((index_scope(live.backend, &id), name), id.clone());
        }
    }
    for o in operations {
        if let Operation::DropIndex { table, index }
        | Operation::RenameIndex {
            table, from: index, ..
        } = &o.op
        {
            taken.remove(&(index_scope(live.backend, table), index.name_on(table)));
        }
    }
    for o in operations {
        for (table, name) in new_index_names(&o.op) {
            let key = (index_scope(live.backend, table), name.clone());
            if let Some(owner) = taken.insert(key, table.clone()) {
                warnings.push(Warning {
                    key: o.key.clone(),
                    message: format!(
                        "Index name `{name}` for `{table}` is already used on `{owner}`: migration will fail. Rename either index"
                    ),
                });
            }
        }
    }
}

/// Only next to index drops: excluded index may be absent in other databases.
fn warn_unmatched_excludes(
    operations: &[PlannedOperation],
    live: &Snapshot,
    warnings: &mut Vec<Warning>,
) {
    let drop = operations
        .iter()
        .find(|o| matches!(o.op, Operation::DropIndex { .. }));
    let Some(drop) = drop else { return };
    for name in &live.unmatched_excludes {
        warnings.push(Warning {
            key: drop.key.clone(),
            message: format!(
                "`exclude_index(\"{name}\")` matches no index, but indexes are being dropped; check for typo"
            ),
        });
    }
}

/// Renames before creates; drops of FKs/indexes before anything reusing their names;
/// other drops last.
fn rank(op: &Operation) -> u8 {
    match op {
        Operation::CreateNamespace(_) => 0,
        Operation::RenameEnum { .. } => 1,
        Operation::CreateEnum(_) => 2,
        Operation::RenameTable { .. } => 3,
        Operation::RenameColumn { .. } => 4,
        Operation::AddColumn { .. } => 5,
        Operation::AlterColumn { .. } => 6,
        Operation::DropForeignKey { .. } => 7,
        Operation::DropIndex { .. } => 8,
        Operation::RenameIndex { .. } => 9,
        Operation::CreateTable(_) => 10,
        Operation::CreateIndex { .. } => 11,
        Operation::AddForeignKey { .. } => 12,
        Operation::DropColumn { .. } => 13,
        Operation::DropTable(_) => 14,
        Operation::DropEnum(_) => 15,
    }
}

/// By rank; created tables parents first, dropped tables children first.
fn order(mut operations: Vec<PlannedOperation>) -> Vec<PlannedOperation> {
    operations.sort_by_key(|o| rank(&o.op));
    operations
        .chunk_by(|a, b| rank(&a.op) == rank(&b.op))
        .flat_map(|chunk| topo(chunk.to_vec()))
        .collect()
}

/// Stable topological sort by FK references and index names. Cycles keep input order.
fn topo(mut rest: Vec<PlannedOperation>) -> Vec<PlannedOperation> {
    let references =
        |a: &Table, b: &Table| a.id != b.id && a.foreign_keys.iter().any(|fk| fk.ref_table == b.id);
    // `a` must come after `b`
    let after = |a: &Operation, b: &Operation| match (a, b) {
        (Operation::CreateTable(a), Operation::CreateTable(b)) => references(a, b),
        (Operation::DropTable(a), Operation::DropTable(b)) => references(b, a),
        (Operation::RenameIndex { to, .. }, Operation::RenameIndex { from, .. }) => {
            to.name == from.name
        }
        _ => false,
    };
    let mut out = Vec::with_capacity(rest.len());
    while !rest.is_empty() {
        let next = (0..rest.len())
            .find(|&i| !rest.iter().any(|o| after(&rest[i].op, &o.op)))
            .unwrap_or(0);
        out.push(rest.remove(next));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::migrate::diff::Op;
    use crate::schema::migrate::fixtures::*;
    use crate::schema::migrate::summary::summarize;

    fn person() -> TableId {
        TableId::qualified("test", "person")
    }

    fn decisions(answers: &[(QuestionId, ChoiceId)]) -> Decisions {
        Decisions {
            answers: answers.iter().cloned().collect(),
        }
    }

    fn try_run(
        live: &Snapshot,
        entities: &Snapshot,
        answers: &[(QuestionId, ChoiceId)],
    ) -> Result<Plan, DbErr> {
        plan(live, entities, &decisions(answers), &BTreeSet::new())
    }

    fn run(live: &Snapshot, entities: &Snapshot, answers: &[(QuestionId, ChoiceId)]) -> Plan {
        try_run(live, entities, answers).unwrap()
    }

    fn ops(p: &Plan) -> Vec<String> {
        p.operations.iter().map(|o| summarize(&o.op)).collect()
    }

    fn question_ids(p: &Plan) -> Vec<QuestionId> {
        p.questions.iter().map(|q| q.id.clone()).collect()
    }

    fn rename_column(table: TableId, from: &str) -> QuestionId {
        QuestionId::RenameColumn {
            table,
            from: from.into(),
        }
    }

    fn rename_table(from: TableId) -> QuestionId {
        QuestionId::RenameTable { from }
    }

    fn to_column(name: &str) -> ChoiceId {
        ChoiceId::RenameColumn(name.into())
    }

    fn nullable(mut c: Column) -> Column {
        c.nullable = true;
        c
    }

    fn column_rename_pair() -> (Snapshot, Snapshot) {
        (
            snap(vec![table(person(), vec![int("id"), text("first_name")])]),
            snap(vec![table(person(), vec![int("id"), text("name")])]),
        )
    }

    /// Obvious 1:1 rename is still only asked, never applied.
    #[test]
    fn column_rename_asked_and_withheld() {
        let (live, entities) = column_rename_pair();
        let p = run(&live, &entities, &[]);
        assert_eq!(question_ids(&p), [rename_column(person(), "first_name")]);
        let choices: Vec<_> = p.questions[0].choices.iter().map(|c| &c.id).collect();
        assert_eq!(choices, [&to_column("name"), &ChoiceId::Unrelated]);
        assert!(p.operations.is_empty(), "{:?}", ops(&p));
        assert!(!p.is_complete());
    }

    #[test]
    fn column_rename_answered_keeps_namespace() {
        let (live, entities) = column_rename_pair();
        let p = run(
            &live,
            &entities,
            &[(rename_column(person(), "first_name"), to_column("name"))],
        );
        assert!(p.is_complete());
        assert_eq!(
            ops(&p),
            ["Rename column `test.person.first_name` to `name`"]
        );
    }

    #[test]
    fn column_unrelated_drops_and_adds() {
        let (live, entities) = column_rename_pair();
        let p = run(
            &live,
            &entities,
            &[(rename_column(person(), "first_name"), ChoiceId::Unrelated)],
        );
        assert!(p.is_complete());
        assert_eq!(
            ops(&p),
            [
                "Add column `test.person.name` varchar not null",
                "Drop column `test.person.first_name`"
            ]
        );
    }

    #[test]
    fn same_table_name_different_namespaces_not_paired() {
        let other = TableId::qualified("test1", "person");
        let live = snap(vec![
            table(person(), vec![int("id"), text("first_name")]),
            table(other.clone(), vec![int("id")]),
        ]);
        let entities = snap(vec![
            table(person(), vec![int("id")]),
            table(other, vec![int("id"), text("name")]),
        ]);
        let p = run(&live, &entities, &[]);
        assert!(p.is_complete());
        assert_eq!(
            ops(&p),
            [
                "Add column `test1.person.name` varchar not null",
                "Drop column `test.person.first_name`"
            ]
        );
    }

    fn shared_candidate_pair() -> (Snapshot, Snapshot) {
        (
            snap(vec![table(
                person(),
                vec![int("id"), text("first_name"), text("last_name")],
            )]),
            snap(vec![table(person(), vec![int("id"), text("name")])]),
        )
    }

    #[test]
    fn candidate_cannot_be_chosen_twice() {
        let (live, entities) = shared_candidate_pair();
        assert_eq!(run(&live, &entities, &[]).questions.len(), 2);
        let err = try_run(
            &live,
            &entities,
            &[
                (rename_column(person(), "first_name"), to_column("name")),
                (rename_column(person(), "last_name"), to_column("name")),
            ],
        );
        assert!(err.is_err());
    }

    /// Candidate shared with an open question stays withheld.
    #[test]
    fn shared_candidate_withheld_until_all_decided() {
        let (live, entities) = shared_candidate_pair();
        let p = run(
            &live,
            &entities,
            &[(rename_column(person(), "first_name"), ChoiceId::Unrelated)],
        );
        assert_eq!(question_ids(&p), [rename_column(person(), "last_name")]);
        assert_eq!(ops(&p), ["Drop column `test.person.first_name`"]);
    }

    #[test]
    fn mismatched_choice_rejected() {
        let (live, entities) = column_rename_pair();
        let err = try_run(
            &live,
            &entities,
            &[(
                rename_column(person(), "first_name"),
                ChoiceId::RenameTable(t("x")),
            )],
        );
        assert!(err.is_err());
    }

    /// Answers to questions not asked are reported, not applied.
    #[test]
    fn stale_answers_reported() {
        let (live, entities) = column_rename_pair();
        let p = run(
            &live,
            &entities,
            &[
                (rename_column(person(), "nope"), to_column("name")),
                (rename_table(t("gone")), ChoiceId::Unrelated),
            ],
        );
        assert_eq!(
            p.stale_answers,
            [rename_table(t("gone")), rename_column(person(), "nope")]
        );
        assert_eq!(question_ids(&p), [rename_column(person(), "first_name")]);
    }

    /// Entity changed after decisions file was written.
    #[test]
    fn answer_stale_after_entity_change() {
        let (live, _) = column_rename_pair();
        let entities = snap(vec![table(person(), vec![int("id"), text("title")])]);
        let answer = (rename_column(person(), "first_name"), to_column("name"));
        let p = run(&live, &entities, &[answer]);
        assert_eq!(p.stale_answers, [rename_column(person(), "first_name")]);
        assert_eq!(question_ids(&p), [rename_column(person(), "first_name")]);
        assert_eq!(p.questions[0].choices[0].id, to_column("title"));
    }

    #[test]
    fn table_rename_asked_then_answered() {
        let post = |name: &str| {
            let mut t = table(t(name), vec![int("id"), text("title")]);
            t.indexes.push(index(&["title"], false));
            t
        };
        let mut live = snap(vec![post("post")]);
        live.backend = DbBackend::MySql;
        let mut entities = snap(vec![post("post1")]);
        entities.backend = DbBackend::MySql;

        let p = run(&live, &entities, &[]);
        assert_eq!(question_ids(&p), [rename_table(t("post"))]);
        assert!(p.operations.is_empty(), "{:?}", ops(&p));

        let rename = (rename_table(t("post")), ChoiceId::RenameTable(t("post1")));
        assert_eq!(
            ops(&run(&live, &entities, &[rename])),
            ["Rename table `post` to `post1`"]
        );

        let unrelated = (rename_table(t("post")), ChoiceId::Unrelated);
        assert_eq!(
            ops(&run(&live, &entities, &[unrelated])),
            ["Create table `post1`", "Drop table `post`"]
        );
    }

    #[test]
    fn table_rename_and_namespace_move() {
        let from = TableId::qualified("test1", "person");
        let to = TableId::qualified("test", "person2");
        let live = snap(vec![table(from.clone(), vec![int("id"), text("name")])]);
        let entities = snap(vec![table(to.clone(), vec![int("id"), text("name")])]);
        assert_eq!(
            question_ids(&run(&live, &entities, &[])),
            [rename_table(from.clone())]
        );
        let p = run(
            &live,
            &entities,
            &[(rename_table(from), ChoiceId::RenameTable(to))],
        );
        assert_eq!(ops(&p), ["Rename table `test1.person` to `test.person2`"]);
    }

    #[test]
    fn namespace_move_not_paired_outside_postgres() {
        let mut live = snap(vec![table(TableId::qualified("x", "a"), vec![int("id")])]);
        live.backend = DbBackend::MySql;
        let mut entities = snap(vec![table(TableId::qualified("y", "a"), vec![int("id")])]);
        entities.backend = DbBackend::MySql;
        assert!(run(&live, &entities, &[]).is_complete());
    }

    #[test]
    fn table_with_little_overlap_not_paired() {
        let live = snap(vec![table(
            t("post"),
            vec![int("id"), text("a"), text("b")],
        )]);
        let entities = snap(vec![table(t("post1"), vec![int("x"), text("y")])]);
        let p = run(&live, &entities, &[]);
        assert!(p.is_complete());
        assert_eq!(ops(&p), ["Create table `post1`", "Drop table `post`"]);
    }

    /// Scenario 4: column added in a renamed table appears once table is answered.
    #[test]
    fn dependent_column_add_after_table_rename() {
        let live = snap(vec![table(
            t("cake"),
            vec![int("id"), text("name"), int("price")],
        )]);
        let entities = snap(vec![table(
            t("pastry"),
            vec![int("id"), text("name"), int("price"), nullable(int("size"))],
        )]);
        let p = run(&live, &entities, &[]);
        assert_eq!(question_ids(&p), [rename_table(t("cake"))]);
        assert!(p.operations.is_empty());

        let answer = (rename_table(t("cake")), ChoiceId::RenameTable(t("pastry")));
        let p = run(&live, &entities, &[answer]);
        assert!(p.is_complete());
        assert_eq!(
            ops(&p),
            [
                "Rename table `cake` to `pastry`",
                "Add column `pastry.size` integer"
            ]
        );
    }

    /// Column question inside a renamed table only exists after table answer.
    #[test]
    fn dependent_column_question_after_table_rename() {
        let live = snap(vec![table(
            t("cake"),
            vec![int("id"), text("name"), int("price")],
        )]);
        let entities = snap(vec![table(
            t("pastry"),
            vec![int("id"), text("title"), int("price")],
        )]);
        assert_eq!(
            question_ids(&run(&live, &entities, &[])),
            [rename_table(t("cake"))]
        );
        let table_answer = (rename_table(t("cake")), ChoiceId::RenameTable(t("pastry")));
        let p = run(&live, &entities, &[table_answer.clone()]);
        assert_eq!(question_ids(&p), [rename_column(t("pastry"), "name")]);
        assert_eq!(ops(&p), ["Rename table `cake` to `pastry`"]);

        let column_answer = (rename_column(t("pastry"), "name"), to_column("title"));
        let p = run(&live, &entities, &[table_answer, column_answer]);
        assert!(p.is_complete());
        assert_eq!(
            ops(&p),
            [
                "Rename table `cake` to `pastry`",
                "Rename column `pastry.name` to `title`"
            ]
        );
    }

    /// Scenario 5: FK pointing at renamed table is neither dropped nor re-added.
    #[test]
    fn fk_to_renamed_table_untouched() {
        let child = |parent: &str| {
            let mut t = table(t("slice"), vec![int("id"), int("cake_id")]);
            t.foreign_keys.push(fk("cake_id", TableId::new(parent)));
            t
        };
        let live = snap(vec![table(t("cake"), vec![int("id")]), child("cake")]);
        let entities = snap(vec![table(t("pastry"), vec![int("id")]), child("pastry")]);
        let answer = (rename_table(t("cake")), ChoiceId::RenameTable(t("pastry")));
        assert_eq!(
            ops(&run(&live, &entities, &[answer])),
            ["Rename table `cake` to `pastry`"]
        );
    }

    /// Scenario 9.
    #[test]
    fn swap_rejected() {
        let live = snap(vec![table(t("t"), vec![int("id"), text("a"), text("b")])]);
        let err = try_run(
            &live,
            &live,
            &[
                (rename_column(t("t"), "a"), to_column("b")),
                (rename_column(t("t"), "b"), to_column("a")),
            ],
        )
        .unwrap_err();
        assert!(err.to_string().contains("swaps"), "{err}");
    }

    #[test]
    fn renamed_from_applied() {
        let (live, mut entities) = column_rename_pair();
        entities.tables.get_mut(&person()).unwrap().columns[1].renamed_from =
            Some("first_name".into());
        let p = run(&live, &entities, &[]);
        assert!(p.is_complete());
        assert_eq!(
            ops(&p),
            ["Rename column `test.person.first_name` to `name`"]
        );
    }

    /// Scenario 10: source already gone ⇒ silent no-op.
    #[test]
    fn renamed_from_stale_is_noop() {
        let mut entities = snap(vec![table(person(), vec![int("id"), text("name")])]);
        entities.tables.get_mut(&person()).unwrap().columns[1].renamed_from =
            Some("first_name".into());
        let live = entities.clone();
        let p = run(&live, &entities, &[]);
        assert_eq!(p, Plan::default());
    }

    #[test]
    fn enum_rename_asked_then_answered() {
        let live = with_enum(snap(vec![]), enum_type("priority", &["low", "high"]));
        let entities = with_enum(snap(vec![]), enum_type("status", &["low", "high"]));
        let q = QuestionId::RenameEnum {
            from: enum_id("priority"),
        };
        let p = run(&live, &entities, &[]);
        assert_eq!(question_ids(&p), [q.clone()]);
        assert!(p.operations.is_empty());

        let p = run(
            &live,
            &entities,
            &[(q, ChoiceId::RenameEnum(enum_id("status")))],
        );
        assert_eq!(ops(&p), ["Rename enum `priority` to `status`"]);
    }

    #[test]
    fn enum_variants_changed_warns() {
        let live = with_enum(snap(vec![]), enum_type("mood", &["a"]));
        let entities = with_enum(snap(vec![]), enum_type("mood", &["a", "b"]));
        let p = run(&live, &entities, &[]);
        assert!(p.operations.is_empty());
        assert_eq!(p.warnings.len(), 1);
    }

    /// Scenario 11.
    #[test]
    fn not_null_without_default_warns() {
        let live = snap(vec![table(t("cake"), vec![int("id")])]);
        let entities = snap(vec![table(
            t("cake"),
            vec![int("id"), text("name"), nullable(text("note"))],
        )]);
        let p = run(&live, &entities, &[]);
        assert_eq!(
            ops(&p),
            [
                "Add column `cake.name` varchar not null",
                "Add column `cake.note` varchar"
            ]
        );
        let keys: Vec<_> = p.warnings.iter().map(|w| &w.key).collect();
        assert_eq!(
            keys,
            [&ChangeKey::Column {
                op: Op::Add,
                table: t("cake"),
                column: "name".into()
            }]
        );
    }

    #[test]
    fn nullability_and_default_altered() {
        let live = snap(vec![table(
            t("cake"),
            vec![int("id"), int("a"), nullable(int("b"))],
        )]);
        let mut a = nullable(int("a"));
        a.default = Some("0".into());
        let entities = snap(vec![table(t("cake"), vec![int("id"), a, int("b")])]);
        let p = run(&live, &entities, &[]);
        assert_eq!(
            ops(&p),
            [
                "Alter column `cake.a`: drop not null, set default 0",
                "Alter column `cake.b`: set not null"
            ]
        );
        // Only tightening can fail
        assert_eq!(p.warnings.len(), 1, "{:?}", p.warnings);
        assert!(p.warnings[0].message.contains("`cake.b` becomes NOT NULL"));
    }

    #[test]
    fn type_change_still_warns() {
        let live = snap(vec![table(t("cake"), vec![int("id"), int("a")])]);
        let entities = snap(vec![table(t("cake"), vec![int("id"), nullable(text("a"))])]);
        let p = run(&live, &entities, &[]);
        assert!(p.operations.is_empty(), "{:?}", ops(&p));
        assert!(p.warnings[0].message.contains("alter it manually"));
    }

    /// Scenario 12: FK on existing table and type change ⇒ warnings only.
    #[test]
    fn sqlite_fk_and_type_change_warn() {
        let mut live = snap(vec![
            table(t("cake"), vec![int("id")]),
            table(t("slice"), vec![int("id"), int("cake_id")]),
        ]);
        live.backend = DbBackend::Sqlite;
        let mut slice = table(t("slice"), vec![int("id"), text("cake_id")]);
        slice.foreign_keys.push(fk("cake_id", t("cake")));
        let mut entities = snap(vec![table(t("cake"), vec![int("id")]), slice]);
        entities.backend = DbBackend::Sqlite;
        let p = run(&live, &entities, &[]);
        assert!(p.operations.is_empty(), "{:?}", ops(&p));
        assert_eq!(p.warnings.len(), 2, "{:?}", p.warnings);
    }

    fn parent_child() -> Snapshot {
        let mut child = table(t("child"), vec![int("id"), int("parent_id")]);
        child.foreign_keys.push(fk("parent_id", t("parent")));
        snap(vec![child, table(t("parent"), vec![int("id")])])
    }

    #[test]
    fn tables_created_parents_first_dropped_children_first() {
        let empty = snap(vec![]);
        assert_eq!(
            ops(&run(&empty, &parent_child(), &[])),
            ["Create table `parent`", "Create table `child`"]
        );
        assert_eq!(
            ops(&run(&parent_child(), &empty, &[])),
            ["Drop table `child`", "Drop table `parent`"]
        );
    }

    fn named(name: &str, index: Index) -> Index {
        Index {
            name: Some(name.into()),
            ..index
        }
    }

    fn with_indexes(name: &str, indexes: Vec<Index>) -> Table {
        let mut t = table(t(name), vec![int("id"), text("name")]);
        t.indexes = indexes;
        t
    }

    /// Reused table name: old index renamed before new table creates its own.
    #[test]
    fn index_name_freed_by_rename() {
        let own = |table: &str| named(&format!("idx-{table}-name"), index(&["name"], false));
        let live = snap(vec![with_indexes("pie", vec![own("cake")])]);
        let entities = snap(vec![
            with_indexes("pie", vec![own("pie")]),
            with_indexes("cake", vec![own("cake")]),
        ]);
        let plan = run(&live, &entities, &[]);
        assert_eq!(
            ops(&plan),
            [
                "Rename index `idx-cake-name` on `pie` to `idx-pie-name`",
                "Create table `cake`"
            ]
        );
        assert!(plan.warnings.is_empty(), "{:?}", plan.warnings);
    }

    #[test]
    fn taken_index_name_warns() {
        let shared = || vec![named("shared", index(&["name"], false))];
        let live = snap(vec![with_indexes("pie", shared())]);
        let entities = snap(vec![
            with_indexes("pie", shared()),
            with_indexes("cake", shared()),
        ]);
        let plan = run(&live, &entities, &[]);
        assert_eq!(plan.warnings.len(), 1);
        assert!(plan.warnings[0].message.contains("already used on `pie`"));
    }

    /// Unique index used by FK: kept, unless FK goes away with its table.
    #[test]
    fn unique_index_kept_for_fk() {
        let cake = |unique: bool| {
            let unique = unique.then(|| named("uq", index(&["name"], true)));
            with_indexes("cake", unique.into_iter().collect())
        };
        let mut slice = table(t("slice"), vec![int("id"), text("cake_name")]);
        slice.foreign_keys.push(ForeignKey {
            name: Some("fk".into()),
            ref_columns: vec!["name".into()],
            ..fk("cake_name", t("cake"))
        });
        let live = snap(vec![cake(true), slice.clone()]);

        let plan = run(&live, &snap(vec![cake(false), slice]), &[]);
        assert!(plan.operations.is_empty());
        assert!(
            plan.warnings[0]
                .message
                .contains("Index `uq` on `cake` kept")
        );

        assert_eq!(
            ops(&run(&live, &snap(vec![cake(false)]), &[])),
            [
                "Drop foreign key `slice` (cake_name) → `cake` (name)",
                "Drop unique index `uq` on `cake` (name)",
                "Drop table `slice`"
            ]
        );
    }

    /// Changed index may keep its name: drop must run first.
    #[test]
    fn index_dropped_before_recreated() {
        let with_index = |unique| {
            let mut t = table(t("cake"), vec![int("id"), text("name")]);
            t.indexes.push(Index {
                name: Some("idx-cake-name".into()),
                ..index(&["name"], unique)
            });
            snap(vec![t])
        };
        assert_eq!(
            ops(&run(&with_index(false), &with_index(true), &[])),
            [
                "Drop index `idx-cake-name` on `cake` (name)",
                "Create unique index `idx-cake-name` on `cake` (name)"
            ]
        );
    }

    /// Scenario 17.
    #[test]
    fn exclusion_with_dependents_rejected() {
        let empty = snap(vec![]);
        let parent = ChangeKey::Table {
            op: Op::Add,
            id: t("parent"),
        };
        let child = ChangeKey::Table {
            op: Op::Add,
            id: t("child"),
        };
        let err = plan(
            &empty,
            &parent_child(),
            &Decisions::default(),
            &[parent.clone()].into(),
        )
        .unwrap_err();
        assert!(err.to_string().contains("child"), "{err}");

        let p = plan(
            &empty,
            &parent_child(),
            &Decisions::default(),
            &[parent, child].into(),
        )
        .unwrap();
        assert!(p.operations.is_empty());
    }

    fn excluding(live: &Snapshot, entities: &Snapshot, keys: &[ChangeKey]) -> Result<Plan, DbErr> {
        plan(
            live,
            entities,
            &Decisions::default(),
            &keys.iter().cloned().collect(),
        )
    }

    /// Kept FK still references parent; parent drop would fail.
    #[test]
    fn excluded_fk_drop_blocks_parent_drop() {
        let mut live = parent_child();
        live.tables.get_mut(&t("child")).unwrap().foreign_keys[0].name = Some("fk-child".into());
        let entities = snap(vec![table(t("child"), vec![int("id")])]);
        let drop_fk = ChangeKey::ForeignKey {
            op: Op::Remove,
            table: t("child"),
            columns: vec!["parent_id".into()],
            ref_table: t("parent"),
        };
        let drop_col = ChangeKey::Column {
            op: Op::Remove,
            table: t("child"),
            column: "parent_id".into(),
        };
        let drop_parent = ChangeKey::Table {
            op: Op::Remove,
            id: t("parent"),
        };
        let err = excluding(&live, &entities, &[drop_fk.clone()]).unwrap_err();
        let err = err.to_string();
        assert!(
            err.contains("Remove table `parent`")
                && err.contains("Remove column `child.parent_id`"),
            "{err}"
        );
        assert!(excluding(&live, &entities, &[drop_fk.clone(), drop_col.clone()]).is_err());
        let p = excluding(&live, &entities, &[drop_fk, drop_col, drop_parent]).unwrap();
        assert!(p.operations.is_empty());
    }

    #[test]
    fn excluded_child_drop_blocks_parent_drop() {
        let child = ChangeKey::Table {
            op: Op::Remove,
            id: t("child"),
        };
        let err = excluding(&parent_child(), &snap(vec![]), &[child]).unwrap_err();
        assert!(err.to_string().contains("Remove table `parent`"), "{err}");
    }

    #[test]
    fn excluded_column_drop_blocks_enum_drop() {
        let live = with_enum(
            snap(vec![table(
                t("cake"),
                vec![int("id"), enum_col("kind", "mood")],
            )]),
            enum_type("mood", &["a"]),
        );
        let entities = snap(vec![table(t("cake"), vec![int("id")])]);
        let column = ChangeKey::Column {
            op: Op::Remove,
            table: t("cake"),
            column: "kind".into(),
        };
        let err = excluding(&live, &entities, &[column]).unwrap_err();
        assert!(err.to_string().contains("Remove enum `mood`"), "{err}");
    }

    /// Type change is only warned about, so column still uses enum.
    #[test]
    fn enum_of_changed_column_not_dropped() {
        let live = with_enum(
            snap(vec![table(
                t("cake"),
                vec![int("id"), enum_col("kind", "mood")],
            )]),
            enum_type("mood", &["a"]),
        );
        let entities = snap(vec![table(t("cake"), vec![int("id"), text("kind")])]);
        let p = run(&live, &entities, &[]);
        assert_eq!(ops(&p), Vec::<String>::new());
    }

    /// Unnamed FK can't be dropped, so its column and target stay too.
    #[test]
    fn undroppable_fk_keeps_its_references() {
        let entities = snap(vec![table(t("child"), vec![int("id")])]);
        let p = run(&parent_child(), &entities, &[]);
        assert_eq!(ops(&p), Vec::<String>::new());
        let warnings: Vec<&str> = p.warnings.iter().map(|w| w.message.as_str()).collect();
        assert_eq!(warnings.len(), 3, "{warnings:?}");
        assert!(
            warnings[1..].iter().all(|w| w.contains("kept")),
            "{warnings:?}"
        );
    }

    #[test]
    fn exclusion_without_dependents_drops_operation() {
        let live = snap(vec![table(t("cake"), vec![int("id")])]);
        let entities = snap(vec![table(t("cake"), vec![int("id"), text("name")])]);
        let key = ChangeKey::Column {
            op: Op::Add,
            table: t("cake"),
            column: "name".into(),
        };
        let p = plan(&live, &entities, &Decisions::default(), &[key].into()).unwrap();
        assert!(p.operations.is_empty());
        assert!(p.warnings.is_empty());
    }
}
