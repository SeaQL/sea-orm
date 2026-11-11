//! Entity-first migrations: snapshot both schemas, diff, plan, render.
mod compat;
mod diff;
#[cfg(test)]
mod fixtures;
mod normalize;
mod operation;
mod planner;
mod render;
mod scan;
mod snapshot;
mod summary;
pub use diff::{Change, ChangeKey, ColumnAspects, Diff, Mappings, Op, diff};
pub use operation::Operation;
pub use planner::{
    Choice, ChoiceId, Decisions, Plan, PlannedOperation, Question, QuestionId, Warning, plan,
};
pub use render::{RenderedStatement, render};
pub use scan::{ScanOptions, current_namespace, scan_database, scan_entities};
pub use snapshot::*;
pub use summary::summarize;
