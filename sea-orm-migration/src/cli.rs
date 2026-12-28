use std::{error::Error, fmt::Display, future::Future, pin::Pin, process::exit};

use clap::Parser;
use dotenvy::dotenv;
use tracing_subscriber::{EnvFilter, prelude::*};

use sea_orm::{ConnectOptions, Database, DbConn, DbErr};
use sea_orm_cli::{MigrateSubcommands, run_migrate_generate, run_migrate_init};

use super::MigratorTraitSelf;

const MIGRATION_DIR: &str = "./";

fn run_db_command<'a, M>(
    migrator: &'a M,
    db: &'a DbConn,
    command: Option<MigrateSubcommands>,
) -> Pin<Box<dyn Future<Output = Result<(), DbErr>> + Send + 'a>>
where
    M: MigratorTraitSelf,
{
    match command {
        Some(MigrateSubcommands::Fresh) => migrator.fresh(db),
        Some(MigrateSubcommands::Refresh) => migrator.refresh(db),
        Some(MigrateSubcommands::Reset) => migrator.reset(db),
        Some(MigrateSubcommands::Status) => migrator.status(db),
        Some(MigrateSubcommands::Up { num }) => migrator.up(db, num),
        Some(MigrateSubcommands::Down { num }) => migrator.down(db, Some(num)),
        _ => migrator.up(db, None),
    }
}

async fn run_cli_with_connection_inner<Fut>(
    migrator: impl MigratorTraitSelf,
    make_connection: impl FnOnce(Option<String>, Option<String>) -> Fut,
) -> Result<(), Box<dyn Error>>
where
    Fut: Future<Output = Result<DbConn, DbErr>>,
{
    dotenv().ok();
    let Cli {
        verbose,
        database_schema,
        database_url,
        command,
    } = Cli::parse();

    setup_tracing(verbose);
    if run_non_db_command(command.as_ref())? {
        return Ok(());
    }

    let db = make_connection(database_url, database_schema)
        .await
        .expect("Fail to acquire database connection");
    // Drop the migrator before the connection.
    let migrator = migrator;
    run_db_command(&migrator, &db, command).await?;
    Ok(())
}

/// Same as [`run_cli`] where you provide the function to create the [`DbConn`].
///
/// This allows configuring the database connection as you see fit.
/// E.g. you can change settings in [`ConnectOptions`] or you can load sqlite
/// extensions.
pub async fn run_cli_with_connection<M, F, Fut>(migrator: M, make_connection: F)
where
    M: MigratorTraitSelf,
    F: FnOnce(ConnectOptions) -> Fut,
    Fut: Future<Output = Result<DbConn, DbErr>>,
{
    run_cli_with_connection_inner(migrator, move |database_url, database_schema| {
        let url = database_url.expect("Environment variable 'DATABASE_URL' not set");
        let schema = database_schema.unwrap_or_else(|| "public".to_owned());
        let mut options = ConnectOptions::new(url);
        options.set_schema_search_path(schema);
        make_connection(options)
    })
    .await
    .unwrap_or_else(handle_error);
}

pub async fn run_cli<M>(migrator: M)
where
    M: MigratorTraitSelf,
{
    run_cli_with_connection(migrator, Database::connect).await;
}

/// Same as [`run_cli`] where you provide a fully customized way to create the
/// [`DbConn`].
///
/// This allows loading database configuration from sources other than CLI
/// arguments or environment variables.
pub async fn run_cli_with_custom_connection(
    migrator: impl MigratorTraitSelf,
    make_connection: impl AsyncFnOnce() -> Result<DbConn, DbErr>,
) {
    run_cli_with_connection_inner(migrator, move |_, _| make_connection())
        .await
        .unwrap_or_else(handle_error);
}

pub async fn run_migrate<M>(
    migrator: M,
    db: &DbConn,
    command: Option<MigrateSubcommands>,
    verbose: bool,
) -> Result<(), Box<dyn Error>>
where
    M: MigratorTraitSelf,
{
    setup_tracing(verbose);
    if run_non_db_command(command.as_ref())? {
        return Ok(());
    }
    run_db_command(&migrator, db, command).await?;
    Ok(())
}

fn run_non_db_command(command: Option<&MigrateSubcommands>) -> Result<bool, Box<dyn Error>> {
    match command {
        Some(MigrateSubcommands::Init) => {
            run_migrate_init(MIGRATION_DIR)?;
            Ok(true)
        }
        Some(MigrateSubcommands::Generate {
            migration_name,
            universal_time: _,
            local_time,
        }) => {
            run_migrate_generate(MIGRATION_DIR, migration_name, !*local_time)?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

fn setup_tracing(verbose: bool) {
    let filter = match verbose {
        true => "debug",
        false => "sea_orm_migration=info",
    };

    let filter_layer = EnvFilter::try_new(filter).unwrap();

    if verbose {
        let fmt_layer = tracing_subscriber::fmt::layer();
        tracing_subscriber::registry()
            .with(filter_layer)
            .with(fmt_layer)
            .init()
    } else {
        let fmt_layer = tracing_subscriber::fmt::layer()
            .with_target(false)
            .with_level(false)
            .without_time();
        tracing_subscriber::registry()
            .with(filter_layer)
            .with(fmt_layer)
            .init()
    };
}

#[derive(Parser)]
#[command(version)]
pub struct Cli {
    #[arg(short = 'v', long, global = true, help = "Show debug messages")]
    verbose: bool,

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

    #[arg(
        global = true,
        short = 'u',
        long,
        env = "DATABASE_URL",
        help = "Database URL"
    )]
    database_url: Option<String>,

    #[command(subcommand)]
    command: Option<MigrateSubcommands>,
}

fn handle_error<E>(error: E)
where
    E: Display,
{
    eprintln!("{error}");
    exit(1);
}
