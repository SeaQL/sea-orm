//! Client side of sea-orm-migration's `session` protocol.
//!
//! Mirrors `sea_orm_migration::protocol` with generic fields only: keys and ids
//! are opaque JSON echoed back. The wire format is the contract.

use std::error::Error;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Protocol version this CLI speaks.
pub const PROTOCOL: u32 = 1;

/// Marks protocol lines on the child's stdout.
const PREFIX: &str = "@@seaorm ";

type BoxErr = Box<dyn Error>;

/// Answers so far. JSON: `{"answers": [[question, choice], ...]}`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Decisions {
    pub answers: Vec<(Value, Value)>,
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Request<'a> {
    Hello {
        protocol: u32,
    },
    Plan {
        decisions: &'a Decisions,
        excluded: &'a [Value],
    },
    Generate {
        name: &'a str,
        decisions: &'a Decisions,
        excluded: &'a [Value],
        plan_hash: &'a str,
        local_time: bool,
        migration_dir: &'a str,
    },
    Shutdown,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Response {
    Hello { protocol: u32, version: String },
    Planned(Planned),
    Generated(Generated),
    Error { message: String },
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Planned {
    pub operations: Vec<OperationView>,
    pub questions: Vec<QuestionView>,
    pub warnings: Vec<WarningView>,
    #[serde(skip_serializing)]
    pub stale_answers: Vec<Value>,
    #[serde(skip_serializing)]
    pub plan_hash: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct OperationView {
    pub key: Value,
    pub summary: String,
    pub sql: Vec<String>,
    pub destructive: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct QuestionView {
    pub id: Value,
    pub prompt: String,
    pub choices: Vec<ChoiceView>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ChoiceView {
    pub id: Value,
    pub label: String,
    pub destructive: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct WarningView {
    pub message: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Generated {
    pub migration_name: String,
    pub filepath: String,
    pub changes: Vec<String>,
}

/// Running `session` child. Killed on drop unless shut down.
pub struct Session {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Session {
    /// Spawns `cmd` (stdin/stdout piped) and handshakes.
    pub fn spawn(mut cmd: Command) -> Result<Self, BoxErr> {
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|e| format!("Failed to run subprocess: {e}"))?;
        let mut session = Self {
            stdin: child.stdin.take().expect("piped"),
            stdout: BufReader::new(child.stdout.take().expect("piped")),
            child,
        };
        let hello = session
            .call(&Request::Hello { protocol: PROTOCOL })
            .map_err(|e| {
                format!(
                    "{e}\nIf it says `unrecognized subcommand 'session'`, sea-orm-migration is \
                     older than sea-orm-cli {}; upgrade it to match.",
                    env!("CARGO_PKG_VERSION")
                )
            })?;
        check_hello(hello)?;
        Ok(session)
    }

    pub fn plan(&mut self, decisions: &Decisions, excluded: &[Value]) -> Result<Planned, BoxErr> {
        match self.call(&Request::Plan {
            decisions,
            excluded,
        })? {
            Response::Planned(p) => Ok(p),
            r => Err(unexpected(r)),
        }
    }

    pub fn generate(
        &mut self,
        name: &str,
        decisions: &Decisions,
        excluded: &[Value],
        plan_hash: &str,
        migration_dir: &str,
    ) -> Result<Generated, BoxErr> {
        match self.call(&Request::Generate {
            name,
            decisions,
            excluded,
            plan_hash,
            local_time: false,
            migration_dir,
        })? {
            Response::Generated(g) => Ok(g),
            r => Err(unexpected(r)),
        }
    }

    /// Sends `Shutdown` and waits for exit.
    pub fn shutdown(mut self) -> Result<(), BoxErr> {
        send(&mut self.stdin, &Request::Shutdown)?;
        let status = self.child.wait()?;
        if !status.success() {
            return Err(format!("Session exited with {status}").into());
        }
        Ok(())
    }

    /// `Error` responses become `Err`.
    fn call(&mut self, request: &Request) -> Result<Response, BoxErr> {
        send(&mut self.stdin, request)?;
        match receive(&mut self.stdout)? {
            Response::Error { message } => Err(message.into()),
            r => Ok(r),
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // No-op if already exited
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn send(w: &mut impl Write, request: &Request) -> Result<(), BoxErr> {
    writeln!(w, "{}", serde_json::to_string(request)?)?;
    w.flush()?;
    Ok(())
}

/// Next protocol response; other lines (user prints) go to stderr.
fn receive(r: &mut impl BufRead) -> Result<Response, BoxErr> {
    let mut line = String::new();
    loop {
        line.clear();
        if r.read_line(&mut line)? == 0 {
            return Err("Session exited before responding; see output above".into());
        }
        match line.trim_end().strip_prefix(PREFIX) {
            Some(json) => {
                return serde_json::from_str(json)
                    .map_err(|e| format!("Invalid response from session: {e}").into());
            }
            None => eprint!("{line}"),
        }
    }
}

fn check_hello(response: Response) -> Result<(), BoxErr> {
    match response {
        Response::Hello { protocol, .. } if protocol == PROTOCOL => Ok(()),
        Response::Hello { protocol, version } => Err(format!(
            "Protocol mismatch: sea-orm-cli speaks {PROTOCOL}, sea-orm-migration {version} speaks \
             {protocol}. Upgrade so they match."
        )
        .into()),
        r => Err(unexpected(r)),
    }
}

fn unexpected(r: Response) -> BoxErr {
    format!("Unexpected response from session: {r:?}").into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn noise_skipped() {
        let out = "Compiling...\nhello from user code\n@@seaorm {\"type\":\"hello\",\"protocol\":1,\"version\":\"2.0.0\"}\n";
        let r = receive(&mut Cursor::new(out)).unwrap();
        assert!(check_hello(r).is_ok());
    }

    #[test]
    fn eof_is_error() {
        let err = receive(&mut Cursor::new("panicked at main.rs\n")).unwrap_err();
        assert!(err.to_string().contains("exited before responding"));
    }

    #[test]
    fn protocol_mismatch() {
        let out = "@@seaorm {\"type\":\"hello\",\"protocol\":2,\"version\":\"3.0.0\"}\n";
        let r = receive(&mut Cursor::new(out)).unwrap();
        let err = check_hello(r).unwrap_err().to_string();
        assert!(
            err.contains("speaks 1") && err.contains("3.0.0 speaks 2"),
            "{err}"
        );
    }

    #[test]
    fn error_from_child_is_reported() {
        let out = "@@seaorm {\"type\":\"error\",\"message\":\"Protocol 1 not supported\"}\n";
        let r = receive(&mut Cursor::new(out)).unwrap();
        assert!(matches!(r, Response::Error { message } if message.contains("not supported")));
    }

    #[test]
    fn requests_match_wire_format() {
        let decisions = Decisions {
            answers: vec![(
                serde_json::json!({"RenameTable": {"from": "cake"}}),
                serde_json::json!("Unrelated"),
            )],
        };
        let excluded = [serde_json::json!({"k": 1})];
        let json = serde_json::to_value(Request::Plan {
            decisions: &decisions,
            excluded: &excluded,
        })
        .unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "type": "plan",
                "decisions": {"answers": [[{"RenameTable": {"from": "cake"}}, "Unrelated"]]},
                "excluded": [{"k": 1}],
            })
        );
        let shutdown = serde_json::to_string(&Request::Shutdown).unwrap();
        assert_eq!(shutdown, r#"{"type":"shutdown"}"#);
    }

    #[test]
    fn planned_parses() {
        let out = r#"@@seaorm {"type":"planned","operations":[{"key":{"Table":"x"},"summary":"Create table `x`","sql":["CREATE TABLE x"],"destructive":false}],"questions":[],"warnings":[{"key":null,"message":"w"}],"stale_answers":[],"plan_hash":"abc"}"#;
        let Response::Planned(p) = receive(&mut Cursor::new(out)).unwrap() else {
            panic!("not planned");
        };
        assert_eq!(p.operations[0].sql, ["CREATE TABLE x"]);
        assert_eq!(p.plan_hash, "abc");
    }
}
