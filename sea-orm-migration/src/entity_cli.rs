use chrono::Utc;
use clap::{Args, Parser, Subcommand};
use dotenvy::dotenv;
use sea_orm::{
    ConnectOptions, Database, DbBackend, InterpretResult, Resolution, Schema, Unresolved,
    interpret_changes,
};
use std::collections::{HashMap, HashSet};

use crate::{
    EntitySet, MigratorTraitSelf,
    codegen::MigrationMetadata,
    fs::write_migration,
    response::{
        ApiMeta, ApiResponse, DiffData, GenerateData, SchemaData, UnresolvedJson, WarningJson,
        fnv64_hex,
    },
    summary::summarize,
};

const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Parser)]
#[command(
    name = "entity",
    about = "Entity-first migration tool for SeaORM",
    version
)]
struct Cli {
    #[arg(
        global = true,
        short = 'u',
        long,
        env = "DATABASE_URL",
        help = "Database URL"
    )]
    database_url: Option<String>,

    #[arg(
        global = true,
        short = 's',
        long,
        env = "DATABASE_SCHEMA",
        long_help = "Database schema\n \
                    - For MySQL and SQLite, this argument is ignored.\n \
                    - For PostgreSQL, this argument is optional with default value 'public'.\n"
    )]
    database_schema: Option<String>,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Discover schema changes between entity definitions and the live database.
    ///
    /// Returns JSON with discovered SQL statements, warnings, and possible
    /// renames (`unresolved`) that must be resolved before calling `generate`.
    /// Never writes any files. Always includes dangerous operations (dropped
    /// tables/columns, etc.) — review the output before generating.
    Diff,

    /// Generate a migration file from entity definitions.
    ///
    /// Requires that `diff` was run first. Pass the `schema_hash` from the diff
    /// output via `--schema-hash` so stale calls are rejected. Every unresolved
    /// change reported by `diff` must be resolved via `--resolve`.
    Generate(GenerateArgs),

    /// Preview the schema as defined by the registered entities, as SQL DDL statements.
    ///
    /// Does not connect to any database. Returns a JSON object with a `statements` array
    /// of CREATE TABLE / CREATE TYPE / CREATE INDEX SQL strings, rendered for the
    /// target database backend (specified via `--database-backend`).
    Schema {
        /// Database backend to render SQL for (postgres, mysql, sqlite)
        #[arg(long, default_value = "postgres")]
        database_backend: String,
    },

    #[command(
        about = "Drop all tables from the database, then reapply all migrations",
        display_order = 30
    )]
    Fresh,
    #[command(
        about = "Rollback all applied migrations, then reapply all migrations",
        display_order = 40
    )]
    Refresh,
    #[command(about = "Rollback all applied migrations", display_order = 50)]
    Reset,
    #[command(about = "Check the status of all migrations", display_order = 60)]
    Status,
    #[command(about = "Apply pending migrations", display_order = 70)]
    Up {
        #[arg(short, long, help = "Number of pending migrations to apply")]
        num: Option<u32>,
    },
    #[command(about = "Rollback applied migrations", display_order = 80)]
    Down {
        #[arg(
            short,
            long,
            default_value = "1",
            help = "Number of applied migrations to roll back",
            display_order = 90
        )]
        num: u32,
    },
}

/// Everything `generate` needs, kept as one value so it can travel from the
/// CLI parser to [`run_generate`] without an argument list nobody can read.
#[derive(Args)]
struct GenerateArgs {
    /// Path to the migration crate directory
    #[arg(long, default_value = "../migration")]
    migration_dir: String,

    /// Name for the migration (e.g. `add_users`)
    #[arg(required = true)]
    name: String,

    /// Schema hash from the preceding `diff` output — used to detect staleness
    #[arg(long, required = true)]
    schema_hash: String,

    #[arg(
        long,
        default_value = "true",
        help = "Generate migration file based on Utc time",
        conflicts_with = "local_time",
        display_order = 1001
    )]
    universal_time: bool,

    #[arg(
        long,
        help = "Generate migration file based on Local time",
        conflicts_with = "universal_time",
        display_order = 1002
    )]
    local_time: bool,

    /// Resolve `diff` `unresolved[N]`: rename to `candidates[K]`, or `drop`
    /// for unrelated drop + create
    #[arg(long = "resolve", value_name = "N:K|N:drop")]
    resolves: Vec<String>,

    /// Exclude a statement reported by `diff` from the generated migration,
    /// identified by its position in the `diff` `statements`/`changes` array
    #[arg(long = "exclude", value_name = "INDEX")]
    excludes: Vec<usize>,
}

/// Parse `--resolve N:K|N:drop`.
fn parse_resolve(s: &str) -> Result<(usize, Resolution), String> {
    let invalid = || format!("invalid --resolve value '{s}': expected N:K or N:drop");
    let (index, choice) = s.split_once(':').ok_or_else(invalid)?;
    let index = index.parse().map_err(|_| invalid())?;
    let resolution = match choice {
        "drop" => Resolution::Unrelated,
        k => Resolution::Rename(k.parse().map_err(|_| invalid())?),
    };
    Ok((index, resolution))
}

/// Run the entity-first CLI with the given entity set and migrator.
///
/// Call this from your entity crate's `main.rs`:
///
/// ```rust,ignore
/// #[tokio::main]
/// async fn main() {
///     sea_orm_migration::entity_cli::run_cli(Entities, migration::Migrator).await;
/// }
/// ```
pub async fn run_cli<E, M>(entity_set: E, migrator: M)
where
    E: EntitySet,
    M: MigratorTraitSelf,
{
    dotenv().ok();
    let cli = Cli::parse();

    // Handle commands that don't need a DB connection first.
    if let Some(Commands::Schema { database_backend }) = cli.command {
        let meta = build_meta(&migrator, None);
        match run_schema(entity_set, &database_backend) {
            Ok(data) => println!(
                "{}",
                serde_json::to_string(&ApiResponse::ok(meta, data)).unwrap()
            ),
            Err(e) => {
                emit_err::<()>(meta, e);
                std::process::exit(1);
            }
        }
        return;
    }

    let url = cli
        .database_url
        .expect("Environment variable 'DATABASE_URL' not set");
    let schema_path = cli.database_schema.unwrap_or_else(|| "public".to_owned());

    let db = match Database::connect(
        ConnectOptions::new(url)
            .set_schema_search_path(schema_path)
            .to_owned(),
    )
    .await
    {
        Ok(db) => db,
        Err(e) => {
            let meta = build_meta(&migrator, None);
            emit_err::<()>(meta, e);
            std::process::exit(1);
        }
    };

    let migration_table = migrator.migration_table_name().to_string();

    match cli.command {
        Some(Commands::Schema { .. }) => unreachable!("handled above"),
        Some(Commands::Diff) => {
            let meta = build_meta(&migrator, None);
            let pending = match migrator.get_pending_migrations(&db).await {
                Ok(p) => p,
                Err(e) => {
                    emit_err::<()>(meta, e);
                    std::process::exit(1);
                }
            };
            if !pending.is_empty() {
                let names: Vec<String> = pending.iter().map(|m| m.name().to_owned()).collect();
                emit_err::<()>(
                    meta,
                    format!(
                        "{} pending migration(s) must be applied before running diff:\n  {}\nRun `migrate up` first.",
                        names.len(),
                        names.join("\n  ")
                    ),
                );
                std::process::exit(1);
            }
            match run_diff(entity_set, &db, &migration_table).await {
                Ok(data) => println!(
                    "{}",
                    serde_json::to_string(&ApiResponse::ok(meta, data)).unwrap()
                ),
                Err(e) => {
                    emit_err::<()>(meta, e);
                    std::process::exit(1);
                }
            }
        }

        Some(Commands::Generate(args)) => {
            let meta = build_meta(&migrator, None);
            match run_generate(entity_set, &db, &args, &migration_table).await {
                Ok(data) => println!(
                    "{}",
                    serde_json::to_string(&ApiResponse::ok(meta, data)).unwrap()
                ),
                Err(e) => {
                    emit_err::<()>(meta, e);
                    std::process::exit(1);
                }
            }
        }

        migrate_cmd => {
            let meta = build_meta(&migrator, None);
            match migrate_cmd {
                Some(Commands::Up { num }) => match migrator.up(&db, num).await {
                    Ok(data) => println!(
                        "{}",
                        serde_json::to_string(&ApiResponse::ok(meta, data)).unwrap()
                    ),
                    Err(e) => {
                        emit_err::<()>(meta, e);
                        std::process::exit(1);
                    }
                },
                Some(Commands::Down { num }) => match migrator.down(&db, Some(num)).await {
                    Ok(data) => println!(
                        "{}",
                        serde_json::to_string(&ApiResponse::ok(meta, data)).unwrap()
                    ),
                    Err(e) => {
                        emit_err::<()>(meta, e);
                        std::process::exit(1);
                    }
                },
                Some(Commands::Fresh) => match migrator.fresh(&db).await {
                    Ok(data) => println!(
                        "{}",
                        serde_json::to_string(&ApiResponse::ok(meta, data)).unwrap()
                    ),
                    Err(e) => {
                        emit_err::<()>(meta, e);
                        std::process::exit(1);
                    }
                },
                Some(Commands::Refresh) => match migrator.refresh(&db).await {
                    Ok(data) => println!(
                        "{}",
                        serde_json::to_string(&ApiResponse::ok(meta, data)).unwrap()
                    ),
                    Err(e) => {
                        emit_err::<()>(meta, e);
                        std::process::exit(1);
                    }
                },
                Some(Commands::Reset) => match migrator.reset(&db).await {
                    Ok(data) => println!(
                        "{}",
                        serde_json::to_string(&ApiResponse::ok(meta, data)).unwrap()
                    ),
                    Err(e) => {
                        emit_err::<()>(meta, e);
                        std::process::exit(1);
                    }
                },
                Some(Commands::Status) => match migrator.status(&db).await {
                    Ok(data) => println!(
                        "{}",
                        serde_json::to_string(&ApiResponse::ok(meta, data)).unwrap()
                    ),
                    Err(e) => {
                        emit_err::<()>(meta, e);
                        std::process::exit(1);
                    }
                },
                None => match migrator.up(&db, None).await {
                    Ok(data) => println!(
                        "{}",
                        serde_json::to_string(&ApiResponse::ok(meta, data)).unwrap()
                    ),
                    Err(e) => {
                        emit_err::<()>(meta, e);
                        std::process::exit(1);
                    }
                },
                Some(Commands::Diff)
                | Some(Commands::Generate { .. })
                | Some(Commands::Schema { .. }) => unreachable!(),
            }
        }
    }
}

/// Discover schema changes. Never writes anything.
async fn run_diff<E: EntitySet>(
    entity_set: E,
    db: &sea_orm::DatabaseConnection,
    protected_table: &str,
) -> Result<DiffData, Box<dyn std::error::Error>> {
    let backend = db.get_database_backend();

    //TODO: in discover backend is only need for its type, which is a waste

    // Get written schema
    let schema = Schema::new(backend); // Doesn't need a connection
    let builder = entity_set
        .register(schema.builder())
        .exclude(protected_table);

    // Discover changes from existing database
    let change_set = builder.discover(db).await?;
    let result = interpret_changes(&change_set, backend, &HashMap::new())?;

    let statements: Vec<String> = result
        .statements
        .iter()
        .map(|planned| planned.stmt.sql.clone())
        .collect();
    let changes = summarize(
        &result
            .statements
            .iter()
            .map(|planned| planned.stmt.clone())
            .collect::<Vec<_>>(),
    );

    let warnings = result
        .warnings
        .iter()
        .map(|w| WarningJson {
            kind: format!("{:?}", w.kind),
            message: w.message.clone(),
        })
        .collect();

    Ok(DiffData {
        changes,
        statements,
        warnings,
        unresolved: result.unresolved.iter().map(unresolved_json).collect(),
        schema_hash: diff_hash(&result),
    })
}

/// Hash of everything `generate` relies on matching `diff`.
fn diff_hash(result: &InterpretResult) -> String {
    let unresolved: Vec<String> = result.unresolved.iter().map(|u| format!("{u:?}")).collect();
    fnv64_hex(
        result
            .statements
            .iter()
            .map(|planned| planned.stmt.sql.as_str())
            .chain(unresolved.iter().map(String::as_str)),
    )
}

fn unresolved_json(unresolved: &Unresolved) -> UnresolvedJson {
    let (kind, from, candidates) = match unresolved {
        Unresolved::Column {
            table,
            from,
            candidates,
        } => ("column", format!("{table}.{from}"), candidates.clone()),
        Unresolved::Table { from, candidates } => (
            "table",
            from.to_string(),
            candidates.iter().map(ToString::to_string).collect(),
        ),
        Unresolved::Enum { from, candidates } => ("enum", from.clone(), candidates.clone()),
    };
    UnresolvedJson {
        kind: kind.to_owned(),
        from,
        candidates,
    }
}

/// Build the entity-defined schema as SQL DDL without connecting to a database.
fn run_schema<E: EntitySet>(
    entity_set: E,
    database_backend: &str,
) -> Result<SchemaData, Box<dyn std::error::Error>> {
    let backend = match database_backend {
        "postgres" | "postgresql" => DbBackend::Postgres,
        "mysql" => DbBackend::MySql,
        "sqlite" => DbBackend::Sqlite,
        other => {
            return Err(format!(
                "Unknown database backend: {other}. Use postgres, mysql, or sqlite."
            )
            .into());
        }
    };
    let schema = Schema::new(backend);
    let builder = entity_set.register(schema.builder());
    let statements = builder
        .schema_statements()
        .into_iter()
        .map(|s| s.sql)
        .collect();
    Ok(SchemaData { statements })
}

/// Generate and write a migration file.
async fn run_generate<E: EntitySet>(
    entity_set: E,
    db: &sea_orm::DatabaseConnection,
    args: &GenerateArgs,
    protected_table: &str,
) -> Result<GenerateData, Box<dyn std::error::Error>> {
    let GenerateArgs {
        migration_dir,
        name,
        schema_hash: expected_schema_hash,
        local_time,
        universal_time: _,
        resolves,
        excludes,
    } = args;

    if name.contains('-') {
        return Err("`-` cannot be used in migration name".into());
    }

    let backend = db.get_database_backend();
    let schema = Schema::new(backend);
    let builder = entity_set
        .register(schema.builder())
        .exclude(protected_table);

    let change_set = builder.discover(db).await?;
    let diff = interpret_changes(&change_set, backend, &HashMap::new())?;

    let current_hash = diff_hash(&diff);
    if &current_hash != expected_schema_hash {
        return Err(format!(
            "Schema hash mismatch: expected {expected_schema_hash}, got {current_hash}. \
             Re-run `diff` to get a fresh schema hash."
        )
        .into());
    }

    let mut resolutions = HashMap::new();
    for resolve in resolves {
        let (index, resolution) = parse_resolve(resolve)?;
        if resolutions.insert(index, resolution).is_some() {
            return Err(format!("--resolve given twice for unresolved change {index}").into());
        }
    }

    let missing: Vec<String> = diff
        .unresolved
        .iter()
        .enumerate()
        .filter(|(i, _)| !resolutions.contains_key(i))
        .map(|(i, u)| {
            let u = unresolved_json(u);
            format!(
                "[{i}] {} {} -> [{}]",
                u.kind,
                u.from,
                u.candidates.join(", ")
            )
        })
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "Unresolved changes remain. Provide --resolve for each:\n  {}",
            missing.join("\n  ")
        )
        .into());
    }

    let mut result = interpret_changes(&change_set, backend, &resolutions)?;

    // --exclude indices are positions in the `diff`-reported statement list
    let mut exclude_ids = HashSet::new();
    for &idx in excludes {
        let planned = diff.statements.get(idx).ok_or_else(|| {
            format!(
                "--exclude {idx} is out of range (diff reported {} statements)",
                diff.statements.len()
            )
        })?;
        exclude_ids.insert(planned.id);
    }
    result.exclude(&exclude_ids);

    let stmts: Vec<_> = result
        .statements
        .into_iter()
        .map(|planned| planned.stmt)
        .collect();

    if stmts.is_empty() {
        return Err("No schema changes detected. Migration file not generated.".into());
    }

    let (timestamp, generated_at) = if *local_time {
        let now = chrono::Local::now();
        (
            now.format("%Y%m%d_%H%M%S").to_string(),
            now.format("%Y-%m-%d %H:%M:%S %Z").to_string(),
        )
    } else {
        let now = Utc::now();
        (
            now.format("%Y%m%d_%H%M%S").to_string(),
            now.format("%Y-%m-%d %H:%M:%S UTC").to_string(),
        )
    };

    let name_clean = name.trim().replace(' ', "_");
    let migration_name = format!("m{timestamp}_{name_clean}");
    let backend_name = match backend {
        DbBackend::MySql => "MySQL",
        DbBackend::Postgres => "PostgreSQL",
        DbBackend::Sqlite => "SQLite",
        _ => "Unknown",
    };

    let changes = summarize(&stmts);
    let meta = MigrationMetadata {
        version: VERSION,
        generated_at: &generated_at,
        backend: backend_name,
        changes: &changes,
    };

    let filepath = write_migration(migration_dir, &migration_name, &stmts, &meta)?;

    Ok(GenerateData {
        migration_name,
        filepath: filepath.display().to_string(),
        changes,
    })
}

fn build_meta<M: MigratorTraitSelf>(migrator: &M, schema_hash: Option<String>) -> ApiMeta {
    ApiMeta {
        version: VERSION.to_string(),
        migrations_hash: Some(migrator.migrations_hash()),
        schema_hash,
    }
}

fn emit_err<T: serde::Serialize>(meta: ApiMeta, error: impl std::fmt::Display) {
    println!(
        "{}",
        serde_json::to_string(&ApiResponse::<T>::err(meta, error.to_string())).unwrap()
    );
}
