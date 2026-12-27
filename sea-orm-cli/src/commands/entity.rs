//! Entity-first commands for sea-orm-cli.

use std::io;
use std::path::PathBuf;
use std::process::Command;

use colored::Colorize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::BoxErr;
use crate::cli::{EntitySyncArgs, migration_name};
use crate::commands::session::{
    Decisions, Generated, OperationView, Planned, QuestionView, Session,
};
use crate::commands::subprocess::{SchemaData, cargo_run, manifest_path, run_subprocess_json};

/// Exit code: 0, or 3 when `--json` leaves questions open.
pub fn run_entity_sync(args: &EntitySyncArgs) -> Result<i32, BoxErr> {
    if !args.json {
        if let Some(g) = with_session(args, sync)? {
            print_generated(&g);
        }
        return Ok(0);
    }
    match with_session(args, sync_json) {
        Ok((out, code)) => {
            println!("{out}");
            Ok(code)
        }
        Err(e) => {
            println!(
                "{}",
                serde_json::json!({"status": "error", "message": e.to_string()})
            );
            Err(e)
        }
    }
}

/// Reads input files, runs `f` in a session, shuts it down.
fn with_session<T>(
    args: &EntitySyncArgs,
    f: impl FnOnce(&mut Session, &EntitySyncArgs, Decisions, Vec<Value>) -> Result<T, BoxErr>,
) -> Result<T, BoxErr> {
    let decisions = read_json(&args.decisions, "decisions")?;
    let excluded = read_json(&args.exclude, "exclude")?;
    check_migration_dir(&args.dir, &args.migration_dir)?;
    let cmd = cargo_run(
        &manifest_path(&args.dir)?,
        &["session"],
        args.database_url.as_deref(),
        args.database_schema.as_deref(),
    );
    let mut session = Session::spawn(cmd)?;
    let out = f(&mut session, args, decisions, excluded)?;
    session.shutdown()?;
    Ok(out)
}

/// Refuses a migration dir the entity crate doesn't build
fn check_migration_dir(entity_dir: &str, migration_dir: &str) -> Result<(), BoxErr> {
    let canon = |p: &str| std::fs::canonicalize(p).map_err(|e| format!("cannot open `{p}`: {e}"));
    let entity = canon(entity_dir)?;
    let migration = canon(migration_dir)?;
    if migration.starts_with(&entity) {
        return Ok(());
    }
    let manifest = entity.join("Cargo.toml");
    let out = Command::new("cargo")
        .args([
            "metadata",
            "--format-version",
            "1",
            "--no-deps",
            "--manifest-path",
        ])
        .arg(&manifest)
        .output()?;
    if !out.status.success() {
        return Err(format!(
            "cargo metadata failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        )
        .into());
    }
    let meta: Value = serde_json::from_slice(&out.stdout)?;
    let same = |a: &str, b: &PathBuf| std::fs::canonicalize(a).is_ok_and(|a| a == *b);
    let deps: Vec<(&str, &str)> = meta["packages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| {
            p["manifest_path"]
                .as_str()
                .is_some_and(|m| same(m, &manifest))
        })
        .flat_map(|p| p["dependencies"].as_array().into_iter().flatten())
        .filter_map(|d| Some((d["name"].as_str()?, d["path"].as_str()?)))
        .collect();
    if deps.iter().any(|(_, p)| same(p, &migration)) {
        return Ok(());
    }
    let listed: Vec<String> = deps.iter().map(|(n, p)| format!("{n} ({p})")).collect();
    Err(format!(
        "migration dir `{migration_dir}` is not a dependency of entity crate `{entity_dir}`, \
         so migrations generated there would go unseen. Pass --migration-dir as one of its \
         path dependencies: {}",
        listed.join(", ")
    )
    .into())
}

fn read_json<T: DeserializeOwned + Default>(
    path: &Option<String>,
    what: &str,
) -> Result<T, BoxErr> {
    let Some(p) = path else {
        return Ok(T::default());
    };
    let text =
        std::fs::read_to_string(p).map_err(|e| format!("cannot read {what} file {p}: {e}"))?;
    serde_json::from_str(&text).map_err(|e| format!("invalid {what} file {p}: {e}").into())
}

/// One plan, no prompts. Generates only with `--name`.
fn sync_json(
    session: &mut Session,
    args: &EntitySyncArgs,
    decisions: Decisions,
    excluded: Vec<Value>,
) -> Result<(Value, i32), BoxErr> {
    let planned = session.plan(&decisions, &excluded)?;
    check_stale(&planned)?;
    let tagged = |status: &str| -> Result<Value, BoxErr> {
        let mut v = serde_json::to_value(&planned)?;
        v["status"] = status.into();
        Ok(v)
    };
    if !planned.questions.is_empty() {
        return Ok((tagged("questions")?, 3));
    }
    if planned.operations.is_empty() {
        let status = if planned.warnings.is_empty() {
            "no_changes"
        } else {
            "manual"
        };
        return Ok((tagged(status)?, 0));
    }
    let Some(name) = &args.name else {
        return Ok((tagged("planned")?, 0));
    };
    // Generate only from plan agent reviewed
    let hash = args
        .plan_hash
        .as_deref()
        .ok_or("`--json --name` needs `--plan-hash`: take `plan_hash` from `--json --dry-run`")?;
    let g = session.generate(name, &decisions, &excluded, hash, &args.migration_dir)?;
    let mut v = tagged("generated")?;
    v["migration_name"] = g.migration_name.into();
    v["filepath"] = g.filepath.into();
    Ok((v, 0))
}

fn check_stale(planned: &Planned) -> Result<(), BoxErr> {
    if planned.stale_answers.is_empty() {
        return Ok(());
    }
    Err(format!(
        "answers no longer apply (question gone or choice not offered; entities or database \
         changed), remove them:\n  {}",
        join_json(&planned.stale_answers)
    )
    .into())
}

/// Question loop, review, name, generate. `None` when nothing to do or user quits.
fn sync(
    session: &mut Session,
    args: &EntitySyncArgs,
    mut decisions: Decisions,
    mut excluded: Vec<Value>,
) -> Result<Option<Generated>, BoxErr> {
    let from_file = args.decisions.is_some();
    let mut planned = session.plan(&decisions, &excluded)?;
    check_stale(&planned)?;
    while let Some(q) = planned.questions.first() {
        if from_file {
            let open: Vec<&str> = planned
                .questions
                .iter()
                .map(|q| q.prompt.as_str())
                .collect();
            return Err(format!(
                "decisions file leaves questions open:\n  {}\nRerun with --json for question and choice ids.",
                open.join("\n  ")
            )
            .into());
        }
        let Some(choice) = ask(q)? else {
            return Ok(aborted());
        };
        decisions.answers.push((q.id.clone(), choice));
        planned = session.plan(&decisions, &excluded)?;
    }
    if !from_file && !decisions.answers.is_empty() {
        println!();
        println!("{}", "Decisions (reuse with --decisions FILE):".bold());
        println!("{}", serde_json::to_string(&decisions)?);
    }

    if planned.operations.is_empty() {
        print_warnings(&planned);
        if planned.warnings.is_empty() {
            println!(
                "{}",
                "No schema changes detected. Nothing to migrate.".green()
            );
        } else {
            println!(
                "\n{}",
                "Nothing to generate; changes above need manual migration.".yellow()
            );
        }
        return Ok(None);
    }
    print_plan(&planned);

    if args.review_all {
        let before = excluded.len();
        let full = planned;
        // Rejections conflicting with kept changes ⇒ explain, review again
        planned = loop {
            let Some(rejected) = review(&full)? else {
                return Ok(aborted());
            };
            if rejected.is_empty() {
                break full;
            }
            let all = [excluded.as_slice(), &rejected].concat();
            match session.plan(&decisions, &all) {
                Ok(p) => {
                    excluded = all;
                    break p;
                }
                Err(e) => println!("\n{}\n{}", e.to_string().red(), "Review again.".yellow()),
            }
        };
        if excluded.len() > before {
            if planned.operations.is_empty() {
                println!("{}", "Every change excluded. Nothing to migrate.".yellow());
                return Ok(None);
            }
            print_plan(&planned);
        }
    }
    if args.dry_run {
        println!("\n{}", "Dry run: nothing written.".yellow());
        return Ok(None);
    }

    let name = match &args.name {
        Some(n) => n.clone(),
        None => loop {
            let input = read_line(&format!("{}", "Migration name (e.g. add_users): ".bold()))?;
            match migration_name(&input) {
                Ok(n) => break n,
                Err(e) => println!("  {}", format!("Migration name {e}.").yellow()),
            }
        },
    };
    if !args.no_confirm {
        let input = read_line(&format!(
            "{}",
            format!("Generate migration '{name}'? [Y/n]: ").bold()
        ))?;
        if matches!(input.to_lowercase().as_str(), "n" | "no") {
            return Ok(aborted());
        }
    }
    session
        .generate(
            &name,
            &decisions,
            &excluded,
            args.plan_hash.as_deref().unwrap_or(&planned.plan_hash),
            &args.migration_dir,
        )
        .map(Some)
}

pub fn run_entity_schema(dir: &str, database_backend: &str) -> Result<(), BoxErr> {
    let manifest = manifest_path(dir)?;
    let backend_arg = format!("--database-backend={database_backend}");
    let args = ["schema", backend_arg.as_str()];
    let (_, data) = run_subprocess_json::<SchemaData>(&manifest, &args, None, None)
        .map_err(|e| format!("schema failed: {e}"))?;
    for stmt in &data.statements {
        println!("{stmt};");
    }
    Ok(())
}

fn print_plan(planned: &Planned) {
    println!();
    println!(
        "{}",
        format!("Changes ({}):", planned.operations.len()).bold()
    );
    for op in &planned.operations {
        print_op(op);
        for sql in &op.sql {
            println!("      {}", sql.dimmed());
        }
    }
    print_warnings(planned);
}

fn print_op(op: &OperationView) {
    if op.destructive {
        println!("  {} {}", "-".red(), op.summary.red());
    } else {
        println!("  {} {}", "+".green(), op.summary);
    }
}

fn print_warnings(planned: &Planned) {
    if planned.warnings.is_empty() {
        return;
    }
    println!();
    println!(
        "{}",
        format!("Warnings ({}):", planned.warnings.len())
            .yellow()
            .bold()
    );
    for w in &planned.warnings {
        println!("  {} {}", "!".yellow(), w.message);
    }
}

/// Chosen choice id, `None` if user quits
fn ask(q: &QuestionView) -> Result<Option<Value>, BoxErr> {
    println!();
    println!("{}", q.prompt.yellow().bold());
    for (i, c) in q.choices.iter().enumerate() {
        let label = if c.destructive {
            c.label.red()
        } else {
            c.label.cyan()
        };
        println!("    {}) {label}", i + 1);
    }
    let n = q.choices.len();
    loop {
        let input = read_line(&format!("{}", format!("  Choice [1-{n}/q]: ").bold()))?;
        if matches!(input.to_lowercase().as_str(), "q" | "quit") {
            return Ok(None);
        }
        match input.parse::<usize>() {
            Ok(i) if (1..=n).contains(&i) => return Ok(Some(q.choices[i - 1].id.clone())),
            _ => println!(
                "  {}",
                format!("Please enter a number between 1 and {n}, or q.").yellow()
            ),
        }
    }
}

/// Walk every operation, prompting `[y/n/b/q]` for each.
/// Returns keys of rejected operations, `None` when the user quits.
fn review(planned: &Planned) -> Result<Option<Vec<Value>>, BoxErr> {
    println!();
    println!("{}", "Review changes:".bold());

    let ops = &planned.operations;
    let mut accepted: Vec<bool> = Vec::new();
    while accepted.len() < ops.len() {
        let op = &ops[accepted.len()];
        println!();
        print_op(op);
        for sql in &op.sql {
            println!("      {}", sql.dimmed());
        }
        for w in planned.warnings.iter().filter(|w| w.key == op.key) {
            println!("    {} {}", "!".yellow(), w.message.yellow());
        }
        match read_line(&format!("{}", "  [y]es/[n]o/[b]ack/[q]uit: ".bold()))?
            .to_lowercase()
            .as_str()
        {
            "y" | "yes" => accepted.push(true),
            "n" | "no" => accepted.push(false),
            "b" | "back" => {
                if accepted.pop().is_none() {
                    println!("  {}", "Nothing to go back to.".yellow());
                }
            }
            "q" | "quit" => return Ok(None),
            _ => println!("  {}", "Please enter y, n, b, or q.".yellow()),
        }
    }
    Ok(Some(
        ops.iter()
            .zip(accepted)
            .filter(|(_, a)| !a)
            .map(|(op, _)| op.key.clone())
            .collect(),
    ))
}

fn read_line(prompt: &str) -> Result<String, BoxErr> {
    read_line_or(prompt, "`sea-orm-cli entity sync --help` (--json)")
}

/// Trimmed line from stdin; EOF is an error pointing at `hint`, so loops can't spin.
pub(crate) fn read_line_or(prompt: &str, hint: &str) -> Result<String, BoxErr> {
    print!("{prompt}");
    io::Write::flush(&mut io::stdout())?;
    let mut input = String::new();
    if io::BufRead::read_line(&mut io::stdin().lock(), &mut input)? == 0 {
        println!();
        return Err(format!(
            "input ended (Ctrl-D or no terminal). For non-interactive use see {hint}"
        )
        .into());
    }
    Ok(input.trim().to_string())
}

fn aborted() -> Option<Generated> {
    println!("{}", "Aborted.".yellow());
    None
}

fn join_json(values: &[Value]) -> String {
    values
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n  ")
}

fn print_generated(result: &Generated) {
    println!();
    println!(
        "  {} {}",
        "Migration generated:".green().bold(),
        result.migration_name.bold()
    );
    println!("  File: {}", result.filepath.dimmed());
    println!("  Apply with `sea-orm-cli migrate up`");
    if !result.changes.is_empty() {
        println!(
            "  {}",
            format!("Changes ({}):", result.changes.len()).bold()
        );
        for change in &result.changes {
            println!("    {change}");
        }
    }
    println!();
}
