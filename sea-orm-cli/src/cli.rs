use clap::{ArgAction, ArgGroup, Args, Parser, Subcommand, ValueEnum};
use colored::Colorize;
#[cfg(feature = "cli")]
use dotenvy::dotenv;
use std::ffi::OsStr;
#[cfg(feature = "cli")]
use std::path::Path;

#[cfg(feature = "cli")]
use crate::commands::entity::{run_entity_schema, run_entity_sync};
#[cfg(feature = "cli")]
use crate::commands::init::run_init;
#[cfg(feature = "codegen")]
use crate::run_generate_command;
#[cfg(feature = "cli")]
use crate::{handle_error, run_migrate_command};

#[derive(Parser, Debug)]
#[command(
    version,
    author,
    help_template = r#"{before-help}{name} {version}
{about-with-newline}
{usage-heading} {usage}

{all-args}{after-help}
"#,
    about = r#"
   ____                 ___   ____   __  __        /\
  / ___|   ___   __ _  / _ \ |  _ \ |  \/  |      {.-}
  \___ \  / _ \ / _` || | | || |_) || |\/| |     ;_.-'\
   ___) ||  __/| (_| || |_| ||  _ < | |  | |    {    _.}_
  |____/  \___| \__,_| \___/ |_| \_\|_|  |_|     \.-' /  `,
                                                  \  |    /
  An async & dynamic ORM for Rust                  \ |  ,/
  ===============================                   \|_/

  Getting Started
    - Documentation: https://www.sea-ql.org/SeaORM
    - Tutorial: https://www.sea-ql.org/sea-orm-tutorial
    - Examples: https://github.com/SeaQL/sea-orm/tree/master/examples
    - Cookbook: https://www.sea-ql.org/sea-orm-cookbook

  Join our Discord server to chat with others in the SeaQL community!
    - Invitation: https://discord.com/invite/uCPdDXzbdv

  SeaQL Community Survey 2025
    - Link: https://www.sea-ql.org/community-survey/

  If you like what we do, consider starring, sharing and contributing!"#
)]
pub struct Cli {
    #[arg(global = true, short, long, help = "Show debug messages")]
    pub verbose: bool,

    #[command(subcommand)]
    pub command: Commands,
}

#[allow(clippy::large_enum_variant)]
#[derive(Subcommand, PartialEq, Eq, Debug)]
pub enum Commands {
    #[command(
        about = "Set up a starter project: entity, migration and app crates",
        after_help = "Options not given are asked for. Without a terminal, pass all of them or --defaults.",
        display_order = 5
    )]
    Init(InitArgs),
    #[command(
        about = "Codegen related commands",
        arg_required_else_help = true,
        display_order = 10
    )]
    Generate {
        #[command(subcommand)]
        command: GenerateSubcommands,
    },
    #[command(
        about = "Entity-first workflow commands",
        arg_required_else_help = true,
        display_order = 15
    )]
    Entity {
        #[command(subcommand)]
        command: EntitySubcommands,
    },
    #[command(about = "Migration related commands", display_order = 20)]
    Migrate {
        #[arg(
            global = true,
            short = 'd',
            long,
            env = "MIGRATION_DIR",
            help = "Migration script directory.
If your migrations are in their own crate,
you can provide the root of that crate.
If your migrations are in a submodule of your app,
you should provide the directory of that submodule.",
            default_value = "./migration"
        )]
        migration_dir: String,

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
            help = "Database URL",
            hide_env_values = true
        )]
        database_url: Option<String>,

        #[command(subcommand)]
        command: Option<MigrateSubcommands>,
    },
}

#[derive(Subcommand, PartialEq, Eq, Debug)]
pub enum MigrateSubcommands {
    #[command(about = "Initialize migration directory", display_order = 10)]
    Init,
    #[command(about = "Generate a new, empty migration", display_order = 20)]
    Generate {
        #[arg(required = true, help = "Name of the new migration")]
        migration_name: String,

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
            help = "Number of applied migrations to be rolled back",
            display_order = 90
        )]
        num: u32,
    },
}

/// Everything `entity sync` needs, kept as one value so it can travel from the
/// CLI parser to `run_entity_sync` without an argument list nobody can read.
#[derive(Args, PartialEq, Eq, Debug)]
pub struct EntitySyncArgs {
    // TODO: add a help message in case default value fails
    #[arg(
        short = 'd',
        long,
        env = "ENTITY_DIR",
        help = "Path to the entity crate root directory",
        default_value = "./entity"
    )]
    pub dir: String,

    #[arg(
        long,
        env = "MIGRATION_DIR",
        help = "Path to the migration crate root directory",
        default_value = "./migration"
    )]
    pub migration_dir: String,

    #[arg(
        short = 'u',
        long,
        env = "DATABASE_URL",
        help = "Database URL",
        hide_env_values = true
    )]
    pub database_url: Option<String>,

    #[arg(
        short = 's',
        long,
        env = "DATABASE_SCHEMA",
        long_help = "Database schema\n \
                    - For MySQL and SQLite, this argument is ignored.\n \
                    - For PostgreSQL, this argument is optional with default value 'public'.\n"
    )]
    pub database_schema: Option<String>,

    /// Name for the generated migration (e.g. add_users). Prompted interactively if omitted.
    #[arg(
        long,
        value_parser = migration_name,
        help = "Name for the generated migration (e.g. add_users)"
    )]
    pub name: Option<String>,

    /// Answers from a previous run (printed after questions). Non-interactive: open questions are an error.
    #[arg(long, value_name = "FILE")]
    pub decisions: Option<String>,

    /// JSON array of change keys (`operations[].key` in `--json` output) to leave out.
    #[arg(long, value_name = "FILE")]
    pub exclude: Option<String>,

    /// Print one JSON object to stdout and never prompt. Without `--name`, nothing is written.
    #[arg(long, default_value_t = false, conflicts_with = "review_all")]
    pub json: bool,

    /// Skip the Y/n confirmation prompt and generate the migration immediately.
    #[arg(long, default_value_t = false)]
    pub no_confirm: bool,

    /// Interactively review every change, excluding rejected ones from the migration.
    #[arg(long, default_value_t = false)]
    pub review_all: bool,

    /// Show proposed migration and stop; nothing is written.
    #[arg(long, default_value_t = false, conflicts_with_all = ["name", "no_confirm"])]
    pub dry_run: bool,

    /// `plan_hash` of reviewed `--json` plan; generation refused if plan changed since. Required with `--json --name`.
    #[arg(long, value_name = "HASH", requires = "name")]
    pub plan_hash: Option<String>,
}

#[derive(Subcommand, PartialEq, Eq, Debug)]
pub enum EntitySubcommands {
    #[command(
        about = "Diff entity definitions against the live database and interactively generate a migration",
        display_order = 10,
        after_help = r#"Non-interactive use (scripts, agents):
  1. sea-orm-cli entity sync --json --dry-run [--decisions answers.json] [--exclude excluded.json]
     Prints one JSON object; `status` is:
       questions   open questions (exit code 3)
       planned     complete plan; nothing written
       manual      nothing to generate; `warnings` need manual migration
       no_changes  nothing to migrate
       generated   migration written (only with --name)
       error       `message` says why (exit code 1)
  2. For each question append [question.id, choice.id] to `answers` in answers.json
     (start from {"answers": []}) and rerun: answers can reveal new questions.
  3. To leave a change out, add its `operations[].key` to the array in excluded.json.
  4. Review `operations` and `warnings`, then rerun with --name NAME --plan-hash HASH
     (`plan_hash` from step 1) to write the migration. Apply it with `sea-orm-cli migrate up`."#
    )]
    Sync(EntitySyncArgs),

    #[command(
        about = "Preview the schema as defined by registered entities, without connecting to a database",
        display_order = 15
    )]
    Schema {
        #[arg(
            short = 'd',
            long,
            env = "ENTITY_DIR",
            help = "Path to the entity crate root directory",
            default_value = "./entity"
        )]
        dir: String,

        #[arg(
            long,
            default_value = "postgres",
            help = "Database backend to render SQL for (postgres, mysql, sqlite)"
        )]
        database_backend: String,
    },
}

/// Options left out are asked for; without a terminal that is an error unless `--defaults`.
#[derive(Args, PartialEq, Eq, Debug)]
pub struct InitArgs {
    /// Directory to set up; created if missing
    #[arg(default_value = ".")]
    pub path: String,

    #[arg(long, value_enum)]
    pub workflow: Option<Workflow>,

    #[arg(long, value_enum)]
    pub database: Option<Database>,

    #[arg(long, value_enum)]
    pub runtime: Option<Runtime>,

    /// Add an `app` crate that connects to the database
    #[arg(long, value_name = "BOOL")]
    pub app: Option<bool>,

    /// Add a sample `post` entity (and its migration when migration-first)
    #[arg(long, value_name = "BOOL")]
    pub sample: Option<bool>,

    /// Use defaults for options not given instead of asking
    #[arg(long, default_value_t = false)]
    pub defaults: bool,

    /// Depend on a local sea-orm checkout instead of crates.io (development)
    #[arg(long, hide = true)]
    pub sea_orm_path: Option<String>,
}

/// First variant is the default.
#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum, Default)]
pub enum Workflow {
    /// Entities are the source of truth; `entity sync` writes migrations from them
    #[default]
    EntityFirst,
    /// Migrations are written by hand; `generate entity` derives entities from the database
    MigrationFirst,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum, Default)]
pub enum Database {
    #[default]
    Postgres,
    Mysql,
    Sqlite,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum, Default)]
pub enum Runtime {
    /// tokio, TLS via rustls
    #[default]
    TokioRustls,
    /// tokio, TLS via the system library (OpenSSL, Schannel, Security.framework)
    TokioNativeTls,
    /// tokio, no TLS
    Tokio,
}

#[allow(clippy::large_enum_variant)] //TODO: later
#[derive(Subcommand, PartialEq, Eq, Debug)]
pub enum GenerateSubcommands {
    #[command(about = "Generate entities from existing database")]
    #[command(group(ArgGroup::new("formats").args(&["compact_format", "expanded_format", "frontend_format"])))]
    #[command(group(ArgGroup::new("group-tables").args(&["tables", "include_hidden_tables"])))]
    Entity {
        #[arg(long, help = "Which format to generate entity files in")]
        entity_format: Option<String>,

        #[arg(long, help = "Generate entity file of compact format")]
        compact_format: bool,

        #[arg(long, help = "Generate entity file of expanded format")]
        expanded_format: bool,

        #[arg(long, help = "Generate entity file of frontend format")]
        frontend_format: bool,

        #[arg(
            long,
            help = "Generate entity file for hidden tables (i.e. table name starts with an underscore)"
        )]
        include_hidden_tables: bool,

        #[arg(
            short = 't',
            long,
            value_delimiter = ',',
            help = "Generate entity file for specified tables only (comma separated)"
        )]
        tables: Vec<String>,

        #[arg(
            long,
            value_delimiter = ',',
            default_value = "seaql_migrations",
            help = "Skip generating entity file for specified tables (comma separated)"
        )]
        ignore_tables: Vec<String>,

        #[arg(
            long,
            default_value = "1",
            help = "The maximum amount of connections to use when connecting to the database."
        )]
        max_connections: u32,

        #[arg(
            long,
            default_value = "30",
            long_help = "Acquire timeout in seconds of the connection used for schema discovery"
        )]
        acquire_timeout: u64,

        #[arg(
            short = 'o',
            long,
            default_value = "./",
            help = "Entity file output directory"
        )]
        output_dir: String,

        #[arg(
            short = 's',
            long,
            env = "DATABASE_SCHEMA",
            long_help = "Database schema\n \
                        - For MySQL, this argument is ignored.\n \
                        - For PostgreSQL, this argument is optional with default value 'public'."
        )]
        database_schema: Option<String>,

        #[arg(
            short = 'u',
            long,
            env = "DATABASE_URL",
            help = "Database URL",
            hide_env_values = true
        )]
        database_url: String,

        #[arg(
            long,
            default_value = "all",
            help = "Generate prelude.rs file (all, none, all-allow-unused-imports)"
        )]
        with_prelude: String,

        #[arg(
            long,
            default_value = "none",
            help = "Automatically derive serde Serialize / Deserialize traits for the entity (none, \
                serialize, deserialize, both)"
        )]
        with_serde: String,

        #[arg(
            long,
            help = "Generate a serde field attribute, '#[serde(skip_deserializing)]', for the primary key fields to skip them during deserialization, this flag will be affective only when '--with-serde' is 'both' or 'deserialize'"
        )]
        serde_skip_deserializing_primary_key: bool,

        #[arg(
            long,
            default_value = "false",
            help = "Opt-in to add skip attributes to hidden columns (i.e. when 'with-serde' enabled and column name starts with an underscore)"
        )]
        serde_skip_hidden_column: bool,

        #[arg(
            long,
            default_value = "false",
            long_help = "Automatically derive the Copy trait on generated enums.\n\
            Enums generated from a database don't have associated data by default, and as such can \
            derive Copy.
            "
        )]
        with_copy_enums: bool,

        #[arg(
            long,
            default_value_t,
            value_enum,
            help = "The datetime crate to use for generating entities."
        )]
        date_time_crate: DateTimeCrate,

        #[arg(
            long,
            default_value_t,
            value_enum,
            help = "The primitive type to use for big integer."
        )]
        big_integer_type: BigIntegerType,

        #[arg(
            long,
            short = 'l',
            default_value = "false",
            help = "Generate index file as `lib.rs` instead of `mod.rs`."
        )]
        lib: bool,

        #[arg(
            long,
            help = "Add extra derive macros to generated model struct, e.g. `--model-extra-derives ts_rs::Ts` or `--model-extra-derives ts_rs::Ts,CustomDerive`"
        )]
        model_extra_derives: Vec<String>,

        #[arg(
            long,
            help = r#"Add extra attributes to generated model struct, no need for `#[]`, e.g. `--model-extra-attributes 'serde(rename_all = "camelCase")'` or pass multiple attributes in one argument: `--model-extra-attributes 'serde(rename_all = "camelCase"),ts(export)'`"#
        )]
        model_extra_attributes: Vec<String>,

        #[arg(
            long,
            help = "Add extra derive macros to generated enums, e.g. `--enum-extra-derives ts_rs::Ts` or `--enum-extra-derives ts_rs::Ts,CustomDerive`"
        )]
        enum_extra_derives: Vec<String>,

        #[arg(
            long,
            help = r#"Add extra attributes to generated enums, no need for `#[]`, e.g. `--enum-extra-attributes 'serde(rename_all = "camelCase")'` or pass multiple attributes in one argument: `--enum-extra-attributes 'serde(rename_all = "camelCase"),ts(export)'`"#
        )]
        enum_extra_attributes: Vec<String>,

        #[arg(
            long,
            help = "Add extra derive macros to generated column enum, e.g. `--column-extra-derives async_graphql::Enum` or `--column-extra-derives async_graphql::Enum,Eq,PartialEq`"
        )]
        column_extra_derives: Vec<String>,

        #[arg(
            long,
            default_value = "false",
            long_help = "Generate helper Enumerations that are used by Seaography."
        )]
        seaography: bool,

        #[arg(
            long,
            default_value = "true",
            default_missing_value = "true",
            num_args = 0..=1,
            require_equals = true,
            action = ArgAction::Set,
            long_help = "Generate empty ActiveModelBehavior impls."
        )]
        impl_active_model_behavior: bool,

        #[arg(
            long = "experimental-preserve-user-modifications",
            alias = "preserve-user-modifications",
            default_value = "false",
            default_missing_value = "true",
            num_args = 0..=1,
            require_equals = true,
            action = ArgAction::Set,
            long_help = indoc::indoc! { "
                Experimental!: Preserve user modifications when regenerating entity files.
                Only supports:
                    - Extra derives and attributes of `Model` and `Relation`
                    - Impl blocks of `ActiveModelBehavior`
                Deprecated alias: `--preserve-user-modifications`"
            }
        )]
        preserve_user_modifications: bool,

        #[arg(
            long,
            default_value_t,
            value_enum,
            help = "Control how the codegen version is displayed in the top banner of the generated file."
        )]
        banner_version: BannerVersion,

        #[arg(
            long,
            default_value = "false",
            help = "Also generate a Mermaid ER diagram as `entities.mermaid` in the output directory"
        )]
        er_diagram: bool,
    },
    #[command(about = "Preview the current database schema as SQL DDL statements")]
    Schema {
        #[arg(
            short = 'u',
            long,
            env = "DATABASE_URL",
            help = "Database URL",
            hide_env_values = true
        )]
        database_url: String,

        #[arg(
            short = 's',
            long,
            env = "DATABASE_SCHEMA",
            long_help = "Database schema\n \
                        - For MySQL, this argument is ignored.\n \
                        - For PostgreSQL, this argument is optional with default value 'public'."
        )]
        database_schema: Option<String>,

        #[arg(
            short = 't',
            long,
            value_delimiter = ',',
            help = "Preview schema for specified tables only (comma separated)"
        )]
        tables: Vec<String>,

        #[arg(
            long,
            value_delimiter = ',',
            default_value = "seaql_migrations",
            help = "Skip tables from schema preview (comma separated)"
        )]
        ignore_tables: Vec<String>,

        #[arg(
            long,
            default_value = "1",
            help = "The maximum amount of connections to use when connecting to the database."
        )]
        max_connections: u32,

        #[arg(
            long,
            default_value = "30",
            long_help = "Acquire timeout in seconds of the connection used for schema discovery"
        )]
        acquire_timeout: u64,
    },
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum, Default)]
pub enum DateTimeCrate {
    #[default]
    Chrono,
    Time,
    Jiff,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum, Default)]
pub enum BigIntegerType {
    #[default]
    I64,
    I32,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum, Default)]
pub enum BannerVersion {
    Off,
    Major,
    #[default]
    Minor,
    Patch,
}

pub(crate) fn migration_name(s: &str) -> Result<String, String> {
    if s.trim().is_empty() {
        return Err("cannot be empty".into());
    }
    if s.contains('-') {
        return Err("cannot contain `-`; use `_`".into());
    }
    Ok(s.to_owned())
}

fn is_deprecated_preserve_user_modifications_flag(arg: &OsStr) -> bool {
    arg.to_str()
        .is_some_and(|arg| arg.starts_with("--preserve-user-modifications"))
}

/// Use this to build a local, version-controlled `sea-orm-cli` in dependent projects
/// (see [example use case](https://github.com/SeaQL/sea-orm/discussions/1889)).
#[cfg(feature = "cli")]
pub async fn main() {
    dotenv().ok();

    let (cli, deprecated_preserve_user_modifications_flag_used) = {
        let mut args: Vec<_> = std::env::args_os().collect();

        // Cargo injects `sea` as argv[1] when invoking `cargo-sea`.
        if let [program, subcommand, ..] = args.as_slice()
            && Path::new(program).file_stem() == Some(OsStr::new("cargo-sea"))
            && subcommand == "sea"
        {
            args.remove(1);
        }

        let deprecated_preserve_user_modifications_flag_used = args
            .iter()
            .skip(1)
            .any(|arg| is_deprecated_preserve_user_modifications_flag(arg));

        (
            Cli::parse_from(args),
            deprecated_preserve_user_modifications_flag_used,
        )
    };
    if deprecated_preserve_user_modifications_flag_used {
        eprintln!(
            "{}: `--preserve-user-modifications` is deprecated; use `--experimental-preserve-user-modifications` instead.",
            "warning".yellow().bold()
        );
    }
    let verbose = cli.verbose;

    match cli.command {
        Commands::Init(args) => run_init(&args).unwrap_or_else(handle_error),
        Commands::Generate { command } => {
            #[cfg(feature = "codegen")]
            run_generate_command(command, verbose)
                .await
                .unwrap_or_else(handle_error);
            #[cfg(not(feature = "codegen"))]
            {
                let _ = command;
                eprintln!(
                    "{} `generate` requires the `codegen` feature.",
                    "Error:".red().bold()
                );
                std::process::exit(1);
            }
        }
        Commands::Entity { command } => match command {
            EntitySubcommands::Sync(args) => match run_entity_sync(&args) {
                Ok(code) => std::process::exit(code),
                Err(e) => {
                    eprintln!("{} {e}", "Error:".red().bold());
                    std::process::exit(1);
                }
            },
            EntitySubcommands::Schema {
                dir,
                database_backend,
            } => {
                if let Err(e) = run_entity_schema(&dir, &database_backend) {
                    eprintln!("{} {e}", "Error:".red().bold());
                    std::process::exit(1);
                }
            }
        },
        Commands::Migrate {
            migration_dir,
            database_schema,
            database_url,
            command,
        } => run_migrate_command(
            command,
            &migration_dir,
            database_schema,
            database_url,
            verbose,
        )
        .unwrap_or_else(handle_error),
    }
}
