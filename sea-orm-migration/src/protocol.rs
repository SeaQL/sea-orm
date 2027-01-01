//! JSON-lines protocol between the user's migration binary and sea-orm-cli.
//!
//! Every protocol line on stdout is [`PREFIX`] + one [`Response`]; other stdout
//! lines are user noise. Ids and keys are opaque to the CLI: it echoes them back.

use sea_orm::{ChangeKey, Decisions};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Bumped on any incompatible change.
pub const PROTOCOL: u32 = 1;

/// Marks protocol lines on stdout.
pub const PREFIX: &str = "@@seaorm ";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    Hello {
        protocol: u32,
    },
    Plan {
        #[serde(default, deserialize_with = "named::decisions")]
        decisions: Decisions,
        #[serde(default, deserialize_with = "named::excluded")]
        excluded: Vec<ChangeKey>,
    },
    /// Refused if questions remain, answers are stale, or the plan no longer
    /// hashes to `plan_hash` (database or entities changed).
    Generate {
        name: String,
        #[serde(default, deserialize_with = "named::decisions")]
        decisions: Decisions,
        #[serde(default, deserialize_with = "named::excluded")]
        excluded: Vec<ChangeKey>,
        plan_hash: String,
        #[serde(default)]
        local_time: bool,
        migration_dir: String,
    },
    Shutdown,
}

/// Field name in errors, so a bad answer names its file.
mod named {
    use super::*;
    use serde::{Deserializer, de::Error};

    pub fn decisions<'de, D: Deserializer<'de>>(d: D) -> Result<Decisions, D::Error> {
        Decisions::deserialize(d).map_err(|e| D::Error::custom(format!("decisions: {e}")))
    }

    pub fn excluded<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<ChangeKey>, D::Error> {
        Vec::deserialize(d).map_err(|e| D::Error::custom(format!("excluded: {e}")))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Response {
    Hello {
        protocol: u32,
        version: String,
    },
    Planned(Planned),
    Generated {
        migration_name: String,
        filepath: String,
        changes: Vec<String>,
    },
    Error {
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Planned {
    pub operations: Vec<OperationView>,
    /// Open; plan complete when empty.
    pub questions: Vec<QuestionView>,
    pub warnings: Vec<WarningView>,
    /// Answers matching no current question.
    pub stale_answers: Vec<Value>,
    /// Pass to `Generate` unchanged.
    pub plan_hash: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OperationView {
    /// `ChangeKey`; send back in `excluded` to leave it out.
    pub key: Value,
    pub summary: String,
    pub sql: Vec<String>,
    /// Loses data.
    pub destructive: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuestionView {
    /// `QuestionId`; send back paired with a choice id in `decisions.answers`.
    pub id: Value,
    pub prompt: String,
    pub choices: Vec<ChoiceView>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChoiceView {
    pub id: Value,
    pub label: String,
    pub destructive: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WarningView {
    pub key: Value,
    pub message: String,
}

/// Protocol line for `response`.
pub fn line(response: &Response) -> String {
    format!(
        "{PREFIX}{}",
        serde_json::to_string(response).expect("protocol types serialize")
    )
}
