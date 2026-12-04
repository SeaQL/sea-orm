//! Entity-first commands for sea-orm-cli.

use std::error::Error;
use std::io;

use colored::Colorize;
use serde_json::Value;

use crate::cli::EntitySyncArgs;
use crate::commands::session::{Decisions, Generated, Planned, QuestionView, Session};
use crate::commands::subprocess::{SchemaData, cargo_run, manifest_path, run_subprocess_json};

type BoxErr = Box<dyn Error>;

pub fn run_entity_sync(args: &EntitySyncArgs) -> Result<(), BoxErr> {
    let manifest = manifest_path(&args.dir);
    let cmd = cargo_run(
        &manifest,
        &["session"],
        args.database_url.as_deref(),
        args.database_schema.as_deref(),
    );
    let mut session = Session::spawn(cmd)?;
    let generated = sync(&mut session, args)?;
    session.shutdown()?;
    if let Some(g) = generated {
        print_generated(&g);
    }
    Ok(())
}

/// Question loop, review, name, generate. `None` when nothing to do or user quits.
fn sync(session: &mut Session, args: &EntitySyncArgs) -> Result<Option<Generated>, BoxErr> {
    let from_file = args.decisions.is_some();
    let mut decisions = match &args.decisions {
        Some(p) => serde_json::from_str(&std::fs::read_to_string(p)?)
            .map_err(|e| format!("invalid decisions file {p}: {e}"))?,
        None => Decisions::default(),
    };
    let mut planned = session.plan(&decisions, &[])?;
    if !planned.stale_answers.is_empty() {
        return Err(format!(
            "decisions match no current question (entities or database changed):\n  {}",
            join_json(&planned.stale_answers)
        )
        .into());
    }
    while let Some(q) = planned.questions.first() {
        if from_file {
            let open: Vec<&str> = planned
                .questions
                .iter()
                .map(|q| q.prompt.as_str())
                .collect();
            return Err(format!(
                "decisions file leaves questions open:\n  {}",
                open.join("\n  ")
            )
            .into());
        }
        let choice = ask(q)?;
        decisions.answers.push((q.id.clone(), choice));
        planned = session.plan(&decisions, &[])?;
    }
    if !from_file && !decisions.answers.is_empty() {
        println!();
        println!("{}", "Decisions (reuse with --decisions FILE):".bold());
        println!("{}", serde_json::to_string(&decisions)?);
    }

    if planned.operations.is_empty() {
        print_warnings(&planned);
        println!(
            "{}",
            "No schema changes detected. Nothing to migrate.".green()
        );
        return Ok(None);
    }
    print_plan(&planned);

    let mut excluded = Vec::new();
    if args.review_all {
        let full = planned;
        // Rejections conflicting with kept changes ⇒ explain, review again
        planned = loop {
            let Some(rejected) = review(&full)? else {
                return Ok(aborted());
            };
            if rejected.is_empty() {
                break full;
            }
            match session.plan(&decisions, &rejected) {
                Ok(p) => {
                    excluded = rejected;
                    break p;
                }
                Err(e) => println!("\n{}\n{}", e.to_string().red(), "Review again.".yellow()),
            }
        };
        if !excluded.is_empty() {
            if planned.operations.is_empty() {
                println!("{}", "Every change excluded. Nothing to migrate.".yellow());
                return Ok(None);
            }
            print_plan(&planned);
        }
    }

    let name = match &args.name {
        Some(n) => n.clone(),
        None => {
            let input = read_line(&format!("{}", "Migration name (e.g. add_users): ".bold()))?;
            if input.is_empty() {
                return Err("migration name cannot be empty".into());
            }
            input
        }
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
            &planned.plan_hash,
            &args.migration_dir,
        )
        .map(Some)
}

pub fn run_entity_schema(dir: &str, database_backend: &str) -> Result<(), BoxErr> {
    let manifest = manifest_path(dir);
    let backend_arg = format!("--database-backend={database_backend}");
    let args = ["schema", backend_arg.as_str()];
    let (_, data) = run_subprocess_json::<SchemaData>(&manifest, &args, None, None)
        .map_err(|e| format!("schema failed: {e}"))?;
    for stmt in &data.statements {
        println!("{stmt}");
    }
    Ok(())
}

pub fn run_entity_init(_dir: &str) -> Result<(), BoxErr> {
    println!("Entity crate scaffolding is not yet implemented.");
    Ok(())
}

fn print_plan(planned: &Planned) {
    println!();
    println!(
        "{}",
        format!("Changes ({}):", planned.operations.len()).bold()
    );
    for op in &planned.operations {
        if op.destructive {
            println!("  {} {}", "-".red(), op.summary.red());
        } else {
            println!("  {} {}", "+".green(), op.summary);
        }
        for sql in &op.sql {
            println!("      {}", sql.dimmed());
        }
    }
    print_warnings(planned);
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

/// Chosen choice id.
fn ask(q: &QuestionView) -> Result<Value, BoxErr> {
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
        let input = read_line(&format!("{}", format!("  Choice [1-{n}]: ").bold()))?;
        match input.parse::<usize>() {
            Ok(i) if (1..=n).contains(&i) => return Ok(q.choices[i - 1].id.clone()),
            _ => println!(
                "  {}",
                format!("Please enter a number between 1 and {n}.").yellow()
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
        println!("  {}", op.summary);
        for sql in &op.sql {
            println!("    {}", sql.dimmed());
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

/// Trimmed line from stdin; EOF is an error so loops can't spin.
fn read_line(prompt: &str) -> Result<String, BoxErr> {
    print!("{prompt}");
    io::Write::flush(&mut io::stdout())?;
    let mut input = String::new();
    if io::BufRead::read_line(&mut io::stdin().lock(), &mut input)? == 0 {
        return Err("stdin closed".into());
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
    if !result.changes.is_empty() {
        println!(
            "  {}",
            format!("Changes ({}):", result.changes.len()).bold()
        );
        for change in &result.changes {
            println!("    - {change}");
        }
    }
    println!();
}
