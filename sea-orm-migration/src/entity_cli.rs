use chrono::Utc;
use clap::{Args, Parser, Subcommand};
use dotenvy::dotenv;
use sea_orm::{
    ChangeKey, ConnectOptions, Database, DatabaseConnection, DbBackend, Decisions, Plan,
    ScanOptions, Schema, Snapshot,
};
use std::collections::BTreeSet;
use std::error::Error;
use std::io::{BufRead, Write};
use std::path::PathBuf;

use crate::{
    EntitySet, MigratorTraitSelf,
    codegen::MigrationMetadata,
    fs::write_migration,
    protocol::{
        ChoiceView, OperationView, PROTOCOL, Planned, QuestionView, Request, Response, WarningView,
        line,
    },
    response::{ApiMeta, ApiResponse, SchemaData, fnv64_hex},
};

const VERSION: &str = env!("CARGO_PKG_VERSION");

type BoxErr = Box<dyn Error>;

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
    /// JSON-lines session for sea-orm-cli on stdin/stdout. Scans once.
    Session,

    /// Print one `planned` response. Never writes files.
    Plan(PlanArgs),

    /// Write a migration from a complete plan. Prints `generated` or `error`.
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

#[derive(Args)]
struct PlanArgs {
    /// JSON `Decisions` file
    #[arg(long)]
    decisions: Option<PathBuf>,

    /// JSON array of change keys to leave out
    #[arg(long)]
    exclude_file: Option<PathBuf>,
}

#[derive(Args)]
struct GenerateArgs {
    #[command(flatten)]
    plan: PlanArgs,

    /// Name for the migration (e.g. `add_users`)
    #[arg(required = true)]
    name: String,

    /// `plan_hash` of the reviewed `planned` response
    #[arg(long, required = true)]
    plan_hash: String,

    /// Path to the migration crate directory
    #[arg(long, default_value = "../migration")]
    migration_dir: String,

    /// Generate migration file based on Local time instead of UTC
    #[arg(long)]
    local_time: bool,
}

impl PlanArgs {
    fn read(&self) -> Result<(Decisions, Vec<ChangeKey>), BoxErr> {
        let decisions = match &self.decisions {
            Some(p) => serde_json::from_str(&std::fs::read_to_string(p)?)?,
            None => Decisions::default(),
        };
        let excluded = match &self.exclude_file {
            Some(p) => serde_json::from_str(&std::fs::read_to_string(p)?)?,
            None => Vec::new(),
        };
        Ok((decisions, excluded))
    }
}

/// Both snapshots, taken once; `generate` rescans the live side.
pub struct Engine {
    db: DatabaseConnection,
    current: Option<String>,
    opts: ScanOptions,
    entities: Snapshot,
    live: Snapshot,
}

impl Engine {
    /// Refuses while migrations are pending.
    pub async fn new<E, M>(
        entity_set: E,
        migrator: &M,
        db: DatabaseConnection,
    ) -> Result<Self, BoxErr>
    where
        E: EntitySet,
        M: MigratorTraitSelf,
    {
        let pending = migrator.get_pending_migrations(&db).await?;
        if !pending.is_empty() {
            let names: Vec<&str> = pending.iter().map(|m| m.name()).collect();
            return Err(format!(
                "{} pending migration(s) must be applied first:\n  {}\nRun `migrate up` first.",
                names.len(),
                names.join("\n  ")
            )
            .into());
        }
        let builder = entity_set
            .register(Schema::new(db.get_database_backend()).builder())
            .exclude(migrator.migration_table_name().to_string());
        let current = sea_orm::current_namespace(&db).await?;
        let opts = builder.scan_options();
        let entities = sea_orm::scan_entities(&builder, current.as_deref());
        let live = sea_orm::scan_database(&db, &entities, &opts).await?;
        Ok(Self {
            db,
            current,
            opts,
            entities,
            live,
        })
    }

    fn plan(
        &self,
        decisions: &Decisions,
        excluded: &[ChangeKey],
    ) -> Result<(Plan, Planned), BoxErr> {
        let excluded: BTreeSet<ChangeKey> = excluded.iter().cloned().collect();
        let plan = sea_orm::plan(&self.live, &self.entities, decisions, &excluded)?;
        let backend = self.entities.backend;
        let mut operations = Vec::new();
        for o in &plan.operations {
            let sql = sea_orm::render(std::slice::from_ref(o), backend, self.current.as_deref())?
                .into_iter()
                .map(|s| s.stmt.sql)
                .collect();
            operations.push(OperationView {
                key: serde_json::to_value(&o.key)?,
                summary: sea_orm::summarize(&o.op),
                sql,
                destructive: o.op.is_destructive(),
            });
        }
        let mut questions = Vec::new();
        for q in &plan.questions {
            let mut choices = Vec::new();
            for c in &q.choices {
                choices.push(ChoiceView {
                    id: serde_json::to_value(&c.id)?,
                    label: c.label.clone(),
                    destructive: c.destructive,
                });
            }
            questions.push(QuestionView {
                id: serde_json::to_value(&q.id)?,
                prompt: q.prompt.clone(),
                choices,
            });
        }
        let mut warnings = Vec::new();
        for w in &plan.warnings {
            warnings.push(WarningView {
                key: serde_json::to_value(&w.key)?,
                message: w.message.clone(),
            });
        }
        let stale_answers = plan
            .stale_answers
            .iter()
            .map(serde_json::to_value)
            .collect::<Result<_, _>>()?;
        let mut planned = Planned {
            operations,
            questions,
            warnings,
            stale_answers,
            plan_hash: String::new(),
        };
        planned.plan_hash = fnv64_hex(std::iter::once(serde_json::to_string(&planned)?.as_str()));
        Ok((plan, planned))
    }

    /// Rescans the live schema, so a changed database is refused via `plan_hash`.
    #[allow(clippy::too_many_arguments)]
    async fn generate(
        &mut self,
        name: &str,
        decisions: &Decisions,
        excluded: &[ChangeKey],
        plan_hash: &str,
        local_time: bool,
        migration_dir: &str,
    ) -> Result<Response, BoxErr> {
        if name.contains('-') {
            return Err("`-` cannot be used in migration name".into());
        }
        self.live = sea_orm::scan_database(&self.db, &self.entities, &self.opts).await?;
        let (plan, planned) = self.plan(decisions, excluded)?;
        if planned.plan_hash != plan_hash {
            return Err(
                "Plan changed since it was reviewed (database or entities changed); plan again"
                    .into(),
            );
        }
        if !plan.is_complete() {
            let open: Vec<&str> = plan.questions.iter().map(|q| q.prompt.as_str()).collect();
            return Err(format!("Open questions remain:\n  {}", open.join("\n  ")).into());
        }
        if !plan.stale_answers.is_empty() {
            return Err(format!("Stale answers: {:?}", plan.stale_answers).into());
        }
        if plan.operations.is_empty() {
            return Err("No schema changes detected. Migration file not generated.".into());
        }

        let backend = self.entities.backend;
        let stmts: Vec<_> = sea_orm::render(&plan.operations, backend, self.current.as_deref())?
            .into_iter()
            .map(|s| s.stmt)
            .collect();
        let changes: Vec<String> = plan
            .operations
            .iter()
            .map(|o| sea_orm::summarize(&o.op))
            .collect();
        let mut log = Vec::new();
        for (q, c) in &decisions.answers {
            log.push(format!(
                "decision: {} => {}",
                serde_json::to_string(q)?,
                serde_json::to_string(c)?
            ));
        }
        for k in excluded {
            log.push(format!("excluded: {}", serde_json::to_string(k)?));
        }

        let now = if local_time {
            chrono::Local::now().fixed_offset()
        } else {
            Utc::now().fixed_offset()
        };
        let migration_name = format!(
            "m{}_{}",
            now.format("%Y%m%d_%H%M%S"),
            name.trim().replace(' ', "_")
        );
        let generated_at = now.format("%Y-%m-%d %H:%M:%S %:z").to_string();
        let meta = MigrationMetadata {
            version: VERSION,
            generated_at: &generated_at,
            backend: backend_name(backend),
            changes: &changes,
            decisions: &log,
        };
        let filepath = write_migration(migration_dir, &migration_name, &stmts, &meta)?;
        Ok(Response::Generated {
            migration_name,
            filepath: filepath.display().to_string(),
            changes,
        })
    }
}

fn backend_name(backend: DbBackend) -> &'static str {
    match backend {
        DbBackend::MySql => "MySQL",
        DbBackend::Postgres => "PostgreSQL",
        DbBackend::Sqlite => "SQLite",
        _ => "Unknown",
    }
}

fn error(e: impl std::fmt::Display) -> Response {
    Response::Error {
        message: e.to_string(),
    }
}

/// Serve requests until `Shutdown` or EOF. First request must be `Hello`.
/// `engine` is built after the handshake, so its errors reach the CLI.
pub async fn run_session<F, Fut>(
    engine: F,
    input: impl BufRead,
    mut output: impl Write,
) -> std::io::Result<()>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<Engine, BoxErr>>,
{
    let mut emit = |r: Response| writeln!(output, "{}", line(&r)).and_then(|_| output.flush());
    let mut lines = input.lines();
    let Some(first) = lines.next() else {
        return Ok(());
    };
    match serde_json::from_str::<Request>(&first?) {
        Ok(Request::Hello { protocol }) if protocol == PROTOCOL => emit(Response::Hello {
            protocol: PROTOCOL,
            version: VERSION.to_owned(),
        })?,
        Ok(Request::Hello { protocol }) => {
            return emit(error(format!(
                "Protocol {protocol} not supported; this binary speaks {PROTOCOL}. \
                 Upgrade sea-orm-cli or sea-orm-migration so they match."
            )));
        }
        Ok(_) => return emit(error("First request must be `hello`")),
        Err(e) => return emit(error(format!("Invalid request: {e}"))),
    }
    let mut engine = match engine().await {
        Ok(engine) => engine,
        Err(e) => return emit(error(e)),
    };
    for l in lines {
        let l = l?;
        if l.trim().is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<Request>(&l) {
            Err(e) => error(format!("Invalid request: {e}")),
            Ok(Request::Hello { .. }) => error("Already greeted"),
            Ok(Request::Shutdown) => break,
            Ok(Request::Plan {
                decisions,
                excluded,
            }) => engine
                .plan(&decisions, &excluded)
                .map_or_else(error, |(_, p)| Response::Planned(p)),
            Ok(Request::Generate {
                name,
                decisions,
                excluded,
                plan_hash,
                local_time,
                migration_dir,
            }) => engine
                .generate(
                    &name,
                    &decisions,
                    &excluded,
                    &plan_hash,
                    local_time,
                    &migration_dir,
                )
                .await
                .unwrap_or_else(error),
        };
        emit(response)?;
    }
    Ok(())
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
    let connect = || {
        Database::connect(
            ConnectOptions::new(url)
                .set_schema_search_path(schema_path)
                .to_owned(),
        )
    };

    // Entity-first commands speak the protocol
    let one_shot = |r: Response| {
        let failed = matches!(r, Response::Error { .. });
        println!("{}", line(&r));
        if failed {
            std::process::exit(1);
        }
    };
    match cli.command {
        Some(Commands::Session) => {
            let engine = || async {
                let db = connect().await?;
                Engine::new(entity_set, &migrator, db).await
            };
            let stdin = std::io::stdin();
            if let Err(e) = run_session(engine, stdin.lock(), std::io::stdout()).await {
                eprintln!("Session I/O failed: {e}");
                std::process::exit(1);
            }
            return;
        }
        Some(Commands::Plan(args)) => {
            let result = async {
                let (decisions, excluded) = args.read()?;
                let engine = Engine::new(entity_set, &migrator, connect().await?).await?;
                engine.plan(&decisions, &excluded).map(|(_, p)| p)
            }
            .await;
            return one_shot(result.map_or_else(error, Response::Planned));
        }
        Some(Commands::Generate(args)) => {
            let result = async {
                let (decisions, excluded) = args.plan.read()?;
                let mut engine = Engine::new(entity_set, &migrator, connect().await?).await?;
                engine
                    .generate(
                        &args.name,
                        &decisions,
                        &excluded,
                        &args.plan_hash,
                        args.local_time,
                        &args.migration_dir,
                    )
                    .await
            }
            .await;
            return one_shot(result.unwrap_or_else(error));
        }
        _ => {}
    }

    let db = match connect().await {
        Ok(db) => db,
        Err(e) => {
            let meta = build_meta(&migrator, None);
            emit_err::<()>(meta, e);
            std::process::exit(1);
        }
    };
    let meta = build_meta(&migrator, None);
    macro_rules! respond {
        ($fut:expr) => {
            match $fut.await {
                Ok(data) => println!(
                    "{}",
                    serde_json::to_string(&ApiResponse::ok(meta, data)).unwrap()
                ),
                Err(e) => {
                    emit_err::<()>(meta, e);
                    std::process::exit(1);
                }
            }
        };
    }
    match cli.command {
        Some(Commands::Up { num }) => respond!(migrator.up(&db, num)),
        Some(Commands::Down { num }) => respond!(migrator.down(&db, Some(num))),
        Some(Commands::Fresh) => respond!(migrator.fresh(&db)),
        Some(Commands::Refresh) => respond!(migrator.refresh(&db)),
        Some(Commands::Reset) => respond!(migrator.reset(&db)),
        Some(Commands::Status) => respond!(migrator.status(&db)),
        None => respond!(migrator.up(&db, None)),
        Some(
            Commands::Session | Commands::Plan(_) | Commands::Generate(_) | Commands::Schema { .. },
        ) => {
            unreachable!("handled above")
        }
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
