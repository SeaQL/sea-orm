//! Shared helper for invoking user crates via `cargo run` and parsing their
//! JSON API responses.

use std::{
    error::Error,
    path::Path,
    process::{Command, ExitStatus, Stdio},
};

use serde::Deserialize;
use serde::de::DeserializeOwned;

// ---------------------------------------------------------------------------
// Mirror of sea_orm_migration::response types
// We re-declare them here so sea-orm-cli does not need to depend on
// sea-orm-migration as a library — the contract is the JSON wire format.
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct ApiResponse<T> {
    pub ok: bool,
    pub error: Option<String>,
    pub meta: ApiMeta,
    pub data: Option<T>,
}

#[derive(Debug, Deserialize)]
pub struct ApiMeta {
    pub version: String,
    pub migrations_hash: Option<String>,
}

// --- entity-first ---

/// Output of `schema` — entity-defined schema as SQL DDL, no DB connection needed.
#[derive(Debug, Deserialize)]
pub struct SchemaData {
    pub statements: Vec<String>,
}

// --- migration-first ---

#[derive(Debug, Deserialize)]
pub struct StatusData {
    pub migrations: Vec<MigrationEntry>,
}

#[derive(Debug, Deserialize)]
pub struct MigrationEntry {
    pub name: String,
    pub status: String,
}

#[derive(Debug, Deserialize)]
pub struct AppliedData {
    pub applied: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct RolledBackData {
    pub rolled_back: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct LifecycleData {
    pub rolled_back: Vec<String>,
    pub applied: Vec<String>,
}

/// `<dir>/Cargo.toml`; error when missing.
pub fn manifest_path(dir: &str) -> Result<String, String> {
    let path = Path::new(dir).join("Cargo.toml");
    if !path.is_file() {
        return Err(format!("`{dir}` is not a crate root: no Cargo.toml"));
    }
    Ok(path.display().to_string())
}

/// Error from calling a user crate subprocess.
#[derive(Debug)]
pub enum SubprocessError {
    /// The cargo invocation itself failed (non-zero exit, or IO error).
    Spawn(String),
    /// The subprocess produced no output on stdout.
    NoOutput(ExitStatus),
    /// stdout was not valid JSON.
    InvalidJson(String),
    /// The JSON parsed but `ok = false`.
    ApiError(ApiMeta, String),
    /// `ok = true` but `data` was null.
    MissingData,
    /// The API version returned by the subprocess does not match what we expect.
    VersionMismatch { expected: String, got: String },
}

impl std::fmt::Display for SubprocessError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Spawn(e) => write!(f, "Failed to run subprocess: {e}"),
            Self::NoOutput(status) => {
                write!(
                    f,
                    "Subprocess produced no output ({status}); see errors above"
                )
            }
            Self::InvalidJson(e) => write!(f, "Invalid JSON from subprocess: {e}"),
            Self::ApiError(_, msg) => write!(f, "API error: {msg}"),
            Self::MissingData => write!(f, "API returned ok=true but no data"),
            Self::VersionMismatch { expected, got } => write!(
                f,
                "Version mismatch: CLI expects {expected}, subprocess returned {got}. \
                 Rebuild your crate with the matching sea-orm-migration version."
            ),
        }
    }
}

impl Error for SubprocessError {}

const EXPECTED_VERSION: &str = env!("CARGO_PKG_VERSION");

/// `cargo run --manifest-path <manifest> -- <args>`; stderr inherited, warnings silenced.
pub fn cargo_run(
    manifest: &str,
    args: &[&str],
    env_database_url: Option<&str>,
    env_database_schema: Option<&str>,
) -> Command {
    let mut cmd = Command::new("cargo");
    cmd.args(["run", "--manifest-path", manifest, "--"]);
    cmd.args(args);
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::inherit());

    if let Some(url) = env_database_url {
        cmd.env("DATABASE_URL", url);
    }
    if let Some(schema) = env_database_schema {
        cmd.env("DATABASE_SCHEMA", schema);
    }

    // Append to existing RUSTFLAGS; unchanged flags reuse user's build artifacts
    let existing = std::env::var("RUSTFLAGS").unwrap_or_default();
    let new_flags = if existing.is_empty() {
        "-A warnings".to_string()
    } else if existing.contains("-A warnings") {
        existing
    } else {
        format!("{existing} -A warnings")
    };
    cmd.env("RUSTFLAGS", new_flags);
    cmd
}

/// Run `cargo run --manifest-path <manifest> -- <args>` with the given env
/// vars, capture stdout, parse as `ApiResponse<T>`, and return the data.
///
/// Performs a version check on `meta.version` and returns
/// [`SubprocessError::VersionMismatch`] if they differ.
pub fn run_subprocess_json<T: DeserializeOwned>(
    manifest: &str,
    args: &[&str],
    env_database_url: Option<&str>,
    env_database_schema: Option<&str>,
) -> Result<(ApiMeta, T), SubprocessError> {
    let output = cargo_run(manifest, args, env_database_url, env_database_schema)
        .output()
        .map_err(|e| SubprocessError::Spawn(e.to_string()))?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let line = stdout.lines().last().unwrap_or("").trim();

    if line.is_empty() {
        return Err(SubprocessError::NoOutput(output.status));
    }

    // Parse the envelope first (without T) to get meta even on error
    let raw: serde_json::Value =
        serde_json::from_str(line).map_err(|e| SubprocessError::InvalidJson(e.to_string()))?;

    let meta_val = raw.get("meta").cloned().unwrap_or(serde_json::Value::Null);
    let meta: ApiMeta = serde_json::from_value(meta_val)
        .map_err(|e| SubprocessError::InvalidJson(e.to_string()))?;

    // Version check
    if meta.version != EXPECTED_VERSION {
        return Err(SubprocessError::VersionMismatch {
            expected: EXPECTED_VERSION.to_string(),
            got: meta.version,
        });
    }

    let ok = raw.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
    if !ok {
        let error = raw
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown error")
            .to_string();
        return Err(SubprocessError::ApiError(meta, error));
    }

    let data_val = raw.get("data").cloned().unwrap_or(serde_json::Value::Null);
    let data: T = serde_json::from_value(data_val)
        .map_err(|e| SubprocessError::InvalidJson(e.to_string()))?;

    Ok((meta, data))
}
