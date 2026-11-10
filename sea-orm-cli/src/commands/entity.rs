//! Entity-first commands for sea-orm-cli.

use std::error::Error;
use std::io;

use colored::Colorize;

use crate::cli::EntitySyncArgs;
use crate::commands::subprocess::{
    DiffData, GenerateData, SchemaData, manifest_path, run_subprocess_json,
};

pub fn run_entity_sync(args: &EntitySyncArgs) -> Result<(), Box<dyn Error>> {
    let manifest = manifest_path(&args.dir);
    let database_url = args.database_url.as_deref();
    let database_schema = args.database_schema.as_deref();

    let diff_args = ["diff"];

    let (_, diff) =
        run_subprocess_json::<DiffData>(&manifest, &diff_args, database_url, database_schema)
            .map_err(|e| format!("diff failed: {e}"))?;

    let plan = match run_sync(diff, args)? {
        SyncDecision::Quit => {
            println!("{}", "Aborted.".yellow());
            return Ok(());
        }
        SyncDecision::Generate(plan) => plan,
    };

    let migration_dir = &args.migration_dir;
    let mut gen_args = vec![
        "generate".to_string(),
        plan.migration_name,
        format!("--migration-dir={migration_dir}"),
        format!("--schema-hash={}", plan.schema_hash),
    ];
    for (idx, choice) in &plan.resolutions {
        let choice = choice.map_or("drop".to_owned(), |k| k.to_string());
        gen_args.push(format!("--resolve={idx}:{choice}"));
    }
    for idx in &plan.excluded_statements {
        gen_args.push(format!("--exclude={idx}"));
    }

    let gen_args_ref: Vec<&str> = gen_args.iter().map(String::as_str).collect();

    let (_, result) = run_subprocess_json::<GenerateData>(
        &manifest,
        &gen_args_ref,
        database_url,
        database_schema,
    )
    .map_err(|e| format!("generate failed: {e}"))?;

    print_generate_result(&result);

    Ok(())
}

pub fn run_entity_schema(dir: &str, database_backend: &str) -> Result<(), Box<dyn Error>> {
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

pub fn run_entity_init(_dir: &str) -> Result<(), Box<dyn Error>> {
    println!("Entity crate scaffolding is not yet implemented.");
    Ok(())
}

/// Everything `generate` needs once the user has settled every open question.
#[derive(Debug)]
struct GeneratePlan {
    schema_hash: String,
    migration_name: String,
    /// Per `diff.unresolved` index: chosen candidate, `None` for drop.
    resolutions: Vec<(usize, Option<usize>)>,
    excluded_statements: Vec<usize>,
}

enum SyncDecision {
    Quit,
    Generate(GeneratePlan),
}

fn run_sync(diff: DiffData, args: &EntitySyncArgs) -> Result<SyncDecision, Box<dyn Error>> {
    if diff.statements.is_empty() && diff.unresolved.is_empty() {
        println!(
            "{}",
            "No schema changes detected. Nothing to migrate.".green()
        );
        return Ok(SyncDecision::Quit);
    }

    println!("{}", format!("Changes ({}):", diff.changes.len()).bold());
    for change in &diff.changes {
        println!("  {} {change}", "-".yellow());
    }

    println!();
    println!(
        "{}",
        format!("SQL statements ({}):", diff.statements.len()).bold()
    );
    for stmt in &diff.statements {
        println!("  {}", stmt.dimmed());
    }

    if !diff.warnings.is_empty() {
        println!();
        println!(
            "{}",
            format!("Warnings ({}):", diff.warnings.len())
                .yellow()
                .bold()
        );
        for w in &diff.warnings {
            println!("  {} {}", format!("[{}]", w.kind).yellow(), w.message);
        }
    }

    let mut rename_map = std::collections::HashMap::new();
    for flag in &args.renames {
        let (from, to) = flag
            .split_once(':')
            .filter(|(from, to)| !from.is_empty() && !to.is_empty())
            .ok_or_else(|| format!("invalid --rename value '{flag}': expected from:to"))?;
        rename_map.insert(from, to);
    }

    if !diff.unresolved.is_empty() {
        println!();
        println!(
            "{}",
            format!("Possible renames ({}):", diff.unresolved.len())
                .yellow()
                .bold()
        );
    }

    let mut resolutions = Vec::new();
    for (idx, unresolved) in diff.unresolved.iter().enumerate() {
        let choice = if let Some(&to) = rename_map.get(unresolved.from.as_str()) {
            let k = unresolved
                .candidates
                .iter()
                .position(|c| c == to)
                .ok_or_else(|| {
                    format!(
                        "--rename {}:{to} is invalid: '{to}' is not among the candidates: {}",
                        unresolved.from,
                        unresolved.candidates.join(", ")
                    )
                })?;
            Some(k)
        } else if !args.renames.is_empty() {
            return Err(format!(
                "unresolved {} {} (candidates: {}): provide --rename={}:<new>",
                unresolved.kind,
                unresolved.from,
                unresolved.candidates.join(", "),
                unresolved.from,
            )
            .into());
        } else {
            println!(
                "  {} {} was removed.",
                unresolved.kind,
                format!("'{}'", unresolved.from).yellow()
            );
            println!("  {}", "Renamed to:".bold());
            for (i, c) in unresolved.candidates.iter().enumerate() {
                println!("    {}) {}", i + 1, c.cyan());
            }
            println!(
                "    {}) {}",
                (unresolved.candidates.len() + 1).to_string().red(),
                "none (drop it, create candidates)".red()
            );
            prompt_rename_choice(unresolved.candidates.len())?
        };
        resolutions.push((idx, choice));
    }

    let excluded_statements = if args.review_all {
        let Some(excluded) = run_change_review(&diff)? else {
            return Ok(SyncDecision::Quit);
        };
        excluded
    } else {
        Vec::new()
    };

    let migration_name = match args.name.as_deref() {
        Some(n) => n.to_string(),
        None => {
            print!("{}", "Migration name (e.g. add_users): ".bold());
            io::Write::flush(&mut io::stdout())?;
            let mut input = String::new();
            io::BufRead::read_line(&mut io::stdin().lock(), &mut input)?;
            let input = input.trim().to_string();
            if input.is_empty() {
                return Err("migration name cannot be empty".into());
            }
            input
        }
    };

    if !args.no_confirm {
        print!(
            "{}",
            format!("Generate migration '{migration_name}'? [Y/n]: ").bold()
        );
        io::Write::flush(&mut io::stdout())?;
        let mut input = String::new();
        io::BufRead::read_line(&mut io::stdin().lock(), &mut input)?;
        let input = input.trim().to_lowercase();
        if input == "n" || input == "no" {
            return Ok(SyncDecision::Quit);
        }
    }

    Ok(SyncDecision::Generate(GeneratePlan {
        schema_hash: diff.schema_hash,
        migration_name,
        resolutions,
        excluded_statements,
    }))
}

/// Walk every change, prompting `[y/n/b/q]` for each.
/// Returns indices of rejected changes, `None` when the user quits.
fn run_change_review(diff: &DiffData) -> Result<Option<Vec<usize>>, Box<dyn Error>> {
    if diff.changes.is_empty() {
        return Ok(Some(Vec::new()));
    }

    println!();
    println!("{}", "Review changes:".bold());

    let mut decisions: Vec<bool> = Vec::new();
    while decisions.len() < diff.changes.len() {
        let idx = decisions.len();
        println!();
        println!("  {}", diff.changes[idx]);
        println!("    {}", diff.statements[idx].dimmed());

        print!("{}", "  [y]es/[n]o/[b]ack/[q]uit: ".bold());
        io::Write::flush(&mut io::stdout())?;
        let mut input = String::new();
        io::BufRead::read_line(&mut io::stdin().lock(), &mut input)?;

        match input.trim().to_lowercase().as_str() {
            "y" | "yes" => decisions.push(true),
            "n" | "no" => decisions.push(false),
            "b" | "back" => {
                if decisions.pop().is_none() {
                    println!("  {}", "Nothing to go back to.".yellow());
                }
            }
            "q" | "quit" => return Ok(None),
            _ => println!("  {}", "Please enter y, n, b, or q.".yellow()),
        }
    }

    Ok(Some(
        decisions
            .iter()
            .enumerate()
            .filter(|(_, accepted)| !**accepted)
            .map(|(idx, _)| idx)
            .collect(),
    ))
}

/// Candidate index, or `None` for drop
fn prompt_rename_choice(candidates: usize) -> Result<Option<usize>, Box<dyn Error>> {
    let drop_option = candidates + 1;
    loop {
        print!("{}", format!("  Choice [1-{drop_option}]: ").bold());
        io::Write::flush(&mut io::stdout())?;
        let mut input = String::new();
        io::BufRead::read_line(&mut io::stdin().lock(), &mut input)?;
        match input.trim().parse::<usize>() {
            Ok(n) if n >= 1 && n <= candidates => return Ok(Some(n - 1)),
            Ok(n) if n == drop_option => return Ok(None),
            _ => {
                println!(
                    "  {}",
                    format!("Please enter a number between 1 and {drop_option}.").yellow()
                );
            }
        }
    }
}

fn print_generate_result(result: &GenerateData) {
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
            println!("    {} {change}", "+".green());
        }
    }
    println!();
}
