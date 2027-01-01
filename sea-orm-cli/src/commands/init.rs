use std::io::IsTerminal;
use std::path::Path;

use clap::ValueEnum;
use colored::Colorize;
use indoc::formatdoc;

use crate::BoxErr;
use crate::cli::{Database, InitArgs, Runtime, Workflow};
use crate::commands::entity::read_line_or;

/// Where prompt errors point for non-interactive use
const HINT: &str = "`sea-orm-cli init --help`";

/// Migration-first sample. Old timestamp sorts it before any migration the user adds
const SAMPLE_MIGRATION: &str = "m20220101_000001_create_post";

/// Runtime for every generated binary
const TOKIO: &str = r#"tokio = { version = "1", features = ["macros", "rt-multi-thread"] }"#;

pub fn run_init(args: &InitArgs) -> Result<(), BoxErr> {
    let setup = ProjectSetup::resolve(args)?;
    let root = Path::new(&args.path);
    let deps = Deps::new(args.sea_orm_path.as_deref())?;
    let files = project_files(&setup, &db_name(root)?, &deps);

    check_conflicts(root, &args.path, &files)?;
    write_files(root, &files)?;

    println!();
    println!("{}", "Done!".green().bold());
    // Lets a person or agent repeat this setup without prompts
    println!(
        "Equivalent command: sea-orm-cli init {} {}",
        args.path,
        setup.flags()
    );
    println!();
    println!("{}", "Next steps:".bold());
    println!("{}", steps(&setup));
    Ok(())
}

/// Every option settled, whether from flag, prompt or default.
struct ProjectSetup {
    workflow: Workflow,
    database: Database,
    runtime: Runtime,
    app: bool,
    sample: bool,
}

impl ProjectSetup {
    /// Flags win. Options left out are asked for, or defaulted with `--defaults`.
    /// No terminal and options left out ⇒ error naming them, so agents never block on a prompt.
    fn resolve(a: &InitArgs) -> Result<Self, BoxErr> {
        let missing: Vec<&str> = [
            ("--workflow", a.workflow.is_none()),
            ("--database", a.database.is_none()),
            ("--runtime", a.runtime.is_none()),
            ("--app", a.app.is_none()),
            ("--sample", a.sample.is_none()),
        ]
        .into_iter()
        .filter_map(|(flag, is_missing)| is_missing.then_some(flag))
        .collect();

        let ask = !missing.is_empty() && !a.defaults;
        if ask && !std::io::stdin().is_terminal() {
            return Err(format!(
                "no terminal to ask for {}; pass them or --defaults (see {HINT})",
                missing.join(", ")
            )
            .into());
        }

        Ok(Self {
            workflow: choose(a.workflow, "Workflow", ask)?,
            database: choose(a.database, "Database", ask)?,
            runtime: choose(a.runtime, "Async runtime and TLS", ask)?,
            app: confirm(
                a.app,
                "Add an `app` crate that connects to the database?",
                ask,
            )?,
            sample: confirm(a.sample, "Add a sample `post` entity?", ask)?,
        })
    }

    fn entity_first(&self) -> bool {
        self.workflow == Workflow::EntityFirst
    }

    /// Cargo feature choosing runtime and TLS, e.g. `runtime-tokio-rustls`.
    fn runtime_feature(&self) -> String {
        format!("runtime-{}", value_name(&self.runtime))
    }

    /// Cargo feature choosing the sqlx driver, e.g. `sqlx-postgres`.
    fn driver_feature(&self) -> String {
        format!("sqlx-{}", value_name(&self.database))
    }

    /// Flags that reproduce this setup.
    fn flags(&self) -> String {
        format!(
            "--workflow {} --database {} --runtime {} --app {} --sample {}",
            value_name(&self.workflow),
            value_name(&self.database),
            value_name(&self.runtime),
            self.app,
            self.sample
        )
    }
}

/// `given`, else a numbered prompt over `T`'s values when `ask`, else `T::default()`.
/// Empty input picks the default.
fn choose<T: ValueEnum + Default + PartialEq + Clone>(
    given: Option<T>,
    title: &str,
    ask: bool,
) -> Result<T, BoxErr> {
    if let Some(v) = given {
        return Ok(v);
    }
    if !ask {
        return Ok(T::default());
    }

    // Names and descriptions come from the clap value enum, same as `--help`
    let options = T::value_variants();
    let default = options.iter().position(|v| *v == T::default()).unwrap_or(0);
    println!();
    println!("{}", title.bold());
    for (i, v) in options.iter().enumerate() {
        let pv = v.to_possible_value().expect("no skipped variants");
        let help = pv.get_help().map(|h| format!(": {h}")).unwrap_or_default();
        println!("    {}) {}{help}", i + 1, pv.get_name().cyan());
    }

    let n = options.len();
    let prompt = format!("  Choice [1-{n}, default {}]: ", default + 1);
    loop {
        let input = read_line_or(&prompt.bold().to_string(), HINT)?;
        if input.is_empty() {
            return Ok(options[default].clone());
        }
        match input.parse::<usize>() {
            Ok(i) if (1..=n).contains(&i) => return Ok(options[i - 1].clone()),
            _ => println!(
                "  {}",
                format!("Please enter a number between 1 and {n}.").yellow()
            ),
        }
    }
}

/// `given`, else a `[Y/n]` prompt when `ask`, else yes.
fn confirm(given: Option<bool>, question: &str, ask: bool) -> Result<bool, BoxErr> {
    if let Some(v) = given {
        return Ok(v);
    }
    if !ask {
        return Ok(true);
    }

    println!();
    let prompt = format!("{question} [Y/n]: ").bold().to_string();
    loop {
        match read_line_or(&prompt, HINT)?.to_lowercase().as_str() {
            "" | "y" | "yes" => return Ok(true),
            "n" | "no" => return Ok(false),
            _ => println!("  {}", "Please enter y or n.".yellow()),
        }
    }
}

/// CLI spelling of a value, e.g. `entity-first`.
fn value_name<T: ValueEnum>(v: &T) -> String {
    v.to_possible_value()
        .expect("no skipped variants")
        .get_name()
        .to_owned()
}

/// Project directory name as identifier, used as database name in `.env`.
fn db_name(root: &Path) -> Result<String, BoxErr> {
    // `.` has no file name; resolve it to the real directory first
    let dir = if root.exists() {
        std::fs::canonicalize(root)?
    } else {
        root.to_path_buf()
    };
    let name = dir
        .file_name()
        .ok_or_else(|| format!("cannot name a database after `{}`", root.display()))?
        .to_string_lossy()
        .to_lowercase()
        .replace(|c: char| !c.is_ascii_alphanumeric(), "_");
    Ok(name)
}

/// One generated file.
struct File {
    /// Relative to project root.
    path: &'static str,
    content: String,
    /// Files a project may already have (README, `.env`, `.gitignore`): existing one is kept.
    /// Any other existing file is a conflict.
    keep_existing: bool,
}

impl File {
    fn new(path: &'static str, content: impl Into<String>) -> Self {
        Self {
            path,
            content: content.into(),
            keep_existing: false,
        }
    }

    fn keep_existing(path: &'static str, content: impl Into<String>) -> Self {
        Self {
            keep_existing: true,
            ..Self::new(path, content)
        }
    }
}

/// Errors listing generated crate files that already exist; nothing is written then.
fn check_conflicts(root: &Path, shown_root: &str, files: &[File]) -> Result<(), BoxErr> {
    let taken: Vec<&str> = files
        .iter()
        .filter(|f| !f.keep_existing && root.join(f.path).exists())
        .map(|f| f.path)
        .collect();
    if taken.is_empty() {
        return Ok(());
    }
    Err(format!(
        "`{shown_root}` already has: {}; init only sets up a new project",
        taken.join(", ")
    )
    .into())
}

fn write_files(root: &Path, files: &[File]) -> Result<(), BoxErr> {
    for file in files {
        let path = root.join(file.path);
        let shown = path.display().to_string();
        // Only `keep_existing` files can exist here; `check_conflicts` refused the rest
        if path.exists() {
            println!("Kept existing `{}`", shown.dimmed());
            continue;
        }
        println!("Creating file `{}`", shown.dimmed());
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&path, &file.content)?;
    }
    Ok(())
}

/// Dependency lines for sea-orm crates.
struct Deps {
    /// Same major.minor as this CLI, so generated code matches its commands.
    version: String,
    /// sea-orm checkout from `--sea-orm-path`; `None` = crates.io.
    local: Option<String>,
}

impl Deps {
    fn new(local: Option<&str>) -> Result<Self, BoxErr> {
        // Absolute: Cargo resolves relative paths from each manifest, not from cwd
        let local = match local {
            Some(p) => Some(
                std::fs::canonicalize(p)
                    .map_err(|e| format!("cannot open `{p}`: {e}"))?
                    .display()
                    .to_string(),
            ),
            None => None,
        };
        let version = format!(
            "{}.{}.0",
            env!("CARGO_PKG_VERSION_MAJOR"),
            env!("CARGO_PKG_VERSION_MINOR")
        );
        Ok(Self { version, local })
    }

    /// E.g. `sea-orm = { version = "2.0.0", features = ["sqlx-postgres"] }`.
    fn line(&self, krate: &str, features: &[&str]) -> String {
        let mut fields = vec![format!(r#"version = "{}""#, self.version)];
        if !features.is_empty() {
            let quoted: Vec<String> = features.iter().map(|f| format!(r#""{f}""#)).collect();
            fields.push(format!("features = [{}]", quoted.join(", ")));
        }
        if let Some(checkout) = &self.local {
            // sea-orm is the checkout root; other crates are subdirectories of it
            let path = match krate {
                "sea-orm" => checkout.clone(),
                _ => format!("{checkout}/{krate}"),
            };
            fields.push(format!(r#"path = "{path}""#));
        }
        format!("{krate} = {{ {} }}", fields.join(", "))
    }
}

/// Every file of the project, in creation order.
fn project_files(s: &ProjectSetup, name: &str, deps: &Deps) -> Vec<File> {
    let mut files = vec![workspace_manifest(s)];
    files.extend(entity_crate(s, deps));
    files.extend(migration_crate(s, deps));
    if s.app {
        files.extend(app_crate(s, deps));
    }
    files.extend(root_files(s, name));
    files
}

/// Root `Cargo.toml`: virtual workspace of the generated crates.
fn workspace_manifest(s: &ProjectSetup) -> File {
    let members = if s.app {
        r#""entity", "migration", "app""#
    } else {
        r#""entity", "migration""#
    };
    File::new(
        "Cargo.toml",
        formatdoc! {r#"
            [workspace]
            members = [{members}]
            resolver = "3"
        "#},
    )
}

/// `Cargo.toml` of workspace member `name`.
fn crate_manifest(name: &str, deps: &[String]) -> String {
    formatdoc! {r#"
        [package]
        name = "{name}"
        version = "0.1.0"
        edition = "2024"
        publish = false

        [dependencies]
        {deps}
    "#, deps = deps.join("\n")}
}

/// Entity-first: library plus binary for `sea-orm-cli entity`; needs `migration` and
/// sea-orm-migration's `entity-first` feature. Migration-first: plain library that
/// `sea-orm-cli generate entity` fills.
fn entity_crate(s: &ProjectSetup, deps: &Deps) -> Vec<File> {
    let (runtime, driver) = (s.runtime_feature(), s.driver_feature());
    let manifest_deps = if s.entity_first() {
        vec![
            r#"migration = { path = "../migration" }"#.to_owned(),
            deps.line("sea-orm", &[]),
            deps.line("sea-orm-migration", &["entity-first", &runtime, &driver]),
            TOKIO.to_owned(),
        ]
    } else {
        vec![deps.line("sea-orm", &[])]
    };

    let mut files = vec![
        File::new(
            "entity/Cargo.toml",
            crate_manifest("entity", &manifest_deps),
        ),
        File::new("entity/src/lib.rs", entity_lib(s)),
    ];
    if s.entity_first() {
        files.push(File::new(
            "entity/src/main.rs",
            include_str!("../../template/init/entity_main.rs"),
        ));
    }
    if s.sample {
        files.push(File::new(
            "entity/src/post.rs",
            include_str!("../../template/init/post.rs"),
        ));
    }
    files
}

/// `entity/src/lib.rs`: module list. Entity-first also declares `Entities`, the set
/// `entity sync` diffs against the database.
fn entity_lib(s: &ProjectSetup) -> String {
    if !s.entity_first() {
        return match s.sample {
            true => "pub mod post;\n".to_owned(),
            false => "// Entities from `sea-orm-cli generate entity` go here\n".to_owned(),
        };
    }
    let (modules, register) = match s.sample {
        true => ("pub mod post;\n\n", "builder.register(post::Entity)"),
        false => ("", "builder"),
    };
    formatdoc! {"
        {modules}/// Entities `sea-orm-cli entity sync` compares with the database. Register each one here.
        pub struct Entities;

        impl sea_orm_migration::EntitySet for Entities {{
            fn register(
                self,
                builder: sea_orm_migration::SchemaBuilder,
            ) -> sea_orm_migration::SchemaBuilder {{
                {register}
            }}
        }}
    "}
}

/// Migrations plus their CLI binary. Only migration-first gets a sample migration:
/// entity-first writes its first one with `entity sync`.
fn migration_crate(s: &ProjectSetup, deps: &Deps) -> Vec<File> {
    let (runtime, driver) = (s.runtime_feature(), s.driver_feature());
    let manifest_deps = [
        deps.line("sea-orm-migration", &[&runtime, &driver]),
        TOKIO.to_owned(),
    ];

    let sample = s.sample && !s.entity_first();
    let (module, entry) = match sample {
        true => (
            format!("mod {SAMPLE_MIGRATION};\n\n"),
            format!("Box::new({SAMPLE_MIGRATION}::Migration)"),
        ),
        false => (String::new(), String::new()),
    };
    // `entity sync` and `migrate generate` add their migrations to this `vec!`
    let lib = formatdoc! {"
        pub use sea_orm_migration::prelude::*;

        {module}pub struct Migrator;

        #[async_trait::async_trait]
        impl MigratorTrait for Migrator {{
            fn migrations() -> Vec<Box<dyn MigrationTrait>> {{
                vec![{entry}]
            }}
        }}
    "};

    let mut files = vec![
        File::new(
            "migration/Cargo.toml",
            crate_manifest("migration", &manifest_deps),
        ),
        File::new("migration/src/lib.rs", lib),
        File::new(
            "migration/src/main.rs",
            include_str!("../../template/migration/src/main.rs"),
        ),
    ];
    if sample {
        files.push(File::new(
            "migration/src/m20220101_000001_create_post.rs",
            include_str!("../../template/init/create_post.rs"),
        ));
    }
    files
}

/// Binary that reads `DATABASE_URL` from `.env` and connects; with the sample it counts posts.
fn app_crate(s: &ProjectSetup, deps: &Deps) -> Vec<File> {
    let (runtime, driver) = (s.runtime_feature(), s.driver_feature());
    let manifest_deps = [
        r#"entity = { path = "../entity" }"#.to_owned(),
        deps.line("sea-orm", &[&runtime, &driver]),
        r#"dotenvy = "0.15""#.to_owned(),
        TOKIO.to_owned(),
    ];
    let main = match s.sample {
        true => include_str!("../../template/init/app_main.rs"),
        false => include_str!("../../template/init/app_main_empty.rs"),
    };
    vec![
        File::new("app/Cargo.toml", crate_manifest("app", &manifest_deps)),
        File::new("app/src/main.rs", main),
    ]
}

/// `.env`, `.gitignore` and `README.md`; an existing one is kept.
fn root_files(s: &ProjectSetup, name: &str) -> Vec<File> {
    // Placeholder credentials; first README step says to check them
    let url = match s.database {
        Database::Postgres => format!("postgres://postgres:postgres@localhost/{name}"),
        Database::Mysql => format!("mysql://root:password@localhost/{name}"),
        Database::Sqlite => format!("sqlite://{name}.sqlite?mode=rwc"),
    };

    // `.env` holds credentials, so it stays out of git
    let mut gitignore = String::from("/target\n.env\n");
    if s.database == Database::Sqlite {
        gitignore.push_str("*.sqlite\n");
    }

    let summary = match s.workflow {
        Workflow::EntityFirst => "entity-first: entities are the source of truth",
        Workflow::MigrationFirst => "migration-first: migrations are the source of truth",
    };
    let readme = formatdoc! {"
        # {name}

        SeaORM project, {summary}.

        ## Workflow

        {steps}
    ", steps = steps(s)};

    vec![
        File::keep_existing(".env", format!("DATABASE_URL={url}\n")),
        File::keep_existing(".gitignore", gitignore),
        File::keep_existing("README.md", readme),
    ]
}

/// Numbered workflow commands, printed after init and written to README.
fn steps(s: &ProjectSetup) -> String {
    let mut steps = vec![match s.database {
        Database::Sqlite => {
            "Check DATABASE_URL in `.env`; the SQLite file is created on first connect"
        }
        _ => "Set DATABASE_URL in `.env` and create that database",
    }];
    match s.workflow {
        Workflow::EntityFirst => steps.extend([
            "Define entities in `entity/src/` and register them in `Entities` (`entity/src/lib.rs`)",
            "`sea-orm-cli entity sync`: diff entities against the database and write a migration \
             (no terminal: see `sea-orm-cli entity sync --help`)",
            "`sea-orm-cli migrate up`: apply it",
        ]),
        Workflow::MigrationFirst => steps.extend([
            "Write migrations in `migration/src/`; `sea-orm-cli migrate generate NAME` adds one",
            "`sea-orm-cli migrate up`: apply them",
            "`sea-orm-cli generate entity -o entity/src -l --entity-format dense`: \
             regenerate entities from the database",
        ]),
    }
    if s.app {
        steps.push("`cargo run -p app`");
    }
    steps
        .iter()
        .enumerate()
        .map(|(i, step)| format!("{}. {step}", i + 1))
        .collect::<Vec<_>>()
        .join("\n")
}
