//! MySQL analogue of `entity_first_multi_schema.rs`. On MySQL, `schema_name`
//! addresses a separate *database* on the same server rather than a
//! namespace inside one database, so these tests exercise the
//! cross-database scan, live against a real MySQL server.
//!
//! Unlike PostgreSQL, planning does not create a missing `schema_name`
//! database on MySQL, so there is no "create missing schema from scratch"
//! test here; every database an entity references must already exist.
//!
//! Also unlike PostgreSQL, scanning never covers every database on
//! the server: a MySQL server commonly hosts other applications'/tests'
//! databases, and there is no safe way to tell those apart from ones this
//! app used to own. So MySQL orphan detection is limited to databases a
//! *currently* registered entity's `schema_name` points at — a `schema_name`
//! rename leaves the old database untouched rather than risking a scan (and
//! potential drops) across the whole server.
//!
//! Requires a real MySQL connection via `DATABASE_URL`.
#![cfg(all(feature = "entity-first", feature = "sqlx-mysql"))]

use sea_orm::{ConnectOptions, ConnectionTrait, Database, DatabaseConnection, DbErr, Schema};
use sea_orm_migration::{EntitySet, SchemaBuilder};

#[path = "common/plan.rs"]
mod plan;
use plan::{apply_plan, plan_builder};

fn builder(db: &DatabaseConnection) -> SchemaBuilder {
    Schema::new(db.get_database_backend()).builder()
}

// ---------------------------------------------------------------------------
// Entities
// ---------------------------------------------------------------------------

/// `widget` v1, pinned to database `entity_first_mysql_schema_a`.
mod widget_v1 {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(schema_name = "entity_first_mysql_schema_a", table_name = "widget")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub name: String,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

/// `widget` v2 — adds a `description` column, same database + table as v1.
mod widget_v2 {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(schema_name = "entity_first_mysql_schema_a", table_name = "widget")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub name: String,
        pub description: String,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

/// `gadget`, pinned to a different non-default database, `entity_first_mysql_schema_b`.
mod gadget {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(schema_name = "entity_first_mysql_schema_b", table_name = "gadget")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub label: String,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

/// `thing` — no `schema_name`, lives in the connection's own (default) database.
mod thing {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "thing")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub value: String,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

/// Also named `widget`, but pinned to `entity_first_mysql_schema_b`, used to
/// simulate a `schema_name` rename away from `entity_first_mysql_schema_a`.
mod widget_in_schema_b {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(schema_name = "entity_first_mysql_schema_b", table_name = "widget")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub tag: String,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

/// `origin` — no `schema_name`, used as the "before" side of a same-database
/// table rename test (MySQL builds renames via `RENAME TABLE`, unlike
/// Postgres/SQLite's `ALTER TABLE ... RENAME TO`).
mod origin_v1 {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "origin")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub name: String,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

/// Same columns as `origin_v1`, different table name, same (default)
/// database — the "after" side of the rename.
mod destination {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "destination")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub name: String,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

struct FullSet;
impl EntitySet for FullSet {
    fn register(self, builder: SchemaBuilder) -> SchemaBuilder {
        builder
            .register(widget_v1::Entity)
            .register(gadget::Entity)
            .register(thing::Entity)
    }
}

struct FullSetV2;
impl EntitySet for FullSetV2 {
    fn register(self, builder: SchemaBuilder) -> SchemaBuilder {
        builder
            .register(widget_v2::Entity)
            .register(gadget::Entity)
            .register(thing::Entity)
    }
}

// ---------------------------------------------------------------------------
// DB setup helpers
// ---------------------------------------------------------------------------

const SCHEMA_A: &str = "entity_first_mysql_schema_a";
const SCHEMA_B: &str = "entity_first_mysql_schema_b";

/// `widget_v1`/`widget_v2`/`gadget`/`widget_in_schema_b` all pin their
/// `schema_name` to the two literal databases above at compile time, so
/// unlike `db_name` they can't be made unique per test. Every test that goes
/// through `fresh_multi_schema_db` must hold this lock for its entire body —
/// otherwise two tests running in parallel (the default) race to drop/recreate
/// the same shared `SCHEMA_A`/`SCHEMA_B` databases out from under each other.
static SCHEMA_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Connects to a fresh, empty database (dropped + recreated) with the two
/// non-default "schema" databases used by these tests also dropped + recreated.
async fn fresh_multi_schema_db(db_name: &str) -> Result<DatabaseConnection, DbErr> {
    let url = std::env::var("DATABASE_URL").expect("Environment variable 'DATABASE_URL' not set");
    let base_url = match url.rfind('/') {
        Some(pos) if pos > "mysql://".len() => url[..pos].to_owned(),
        _ => url.clone(),
    };

    let root = Database::connect(ConnectOptions::new(url.clone())).await?;
    for name in [db_name, SCHEMA_A, SCHEMA_B] {
        root.execute_unprepared(&format!("DROP DATABASE IF EXISTS `{name}`"))
            .await?;
        root.execute_unprepared(&format!("CREATE DATABASE `{name}`"))
            .await?;
    }

    Database::connect(ConnectOptions::new(format!("{base_url}/{db_name}"))).await
}

async fn schema_exists(db: &DatabaseConnection, schema: &str) -> Result<bool, DbErr> {
    use sea_orm::ExprTrait;
    use sea_orm::sea_query::{Expr, Query};

    let row = db
        .query_one(
            &Query::select()
                .expr(Expr::cust("COUNT(*) > 0"))
                .from(("information_schema", "schemata"))
                .and_where(Expr::col("schema_name").eq(schema))
                .to_owned(),
        )
        .await?
        .unwrap();
    row.try_get_by_index(0).map_err(DbErr::from)
}

async fn table_exists_in_schema(
    db: &DatabaseConnection,
    schema: &str,
    table: &str,
) -> Result<bool, DbErr> {
    use sea_orm::ExprTrait;
    use sea_orm::sea_query::{Condition, Expr, Query};

    let row = db
        .query_one(
            &Query::select()
                .expr(Expr::cust("COUNT(*) > 0"))
                .from(("information_schema", "tables"))
                .cond_where(
                    Condition::all()
                        .add(Expr::col("table_schema").eq(schema))
                        .add(Expr::col("table_name").eq(table)),
                )
                .to_owned(),
        )
        .await?
        .unwrap();
    row.try_get_by_index(0).map_err(DbErr::from)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Plan on empty (but pre-created) databases creates every table, each
/// qualified against its entity's own `schema_name` database.
#[tokio::test]
#[cfg(feature = "sqlx-mysql")]
async fn test_plan_creates_tables_in_correct_databases() -> Result<(), DbErr> {
    let _guard = SCHEMA_LOCK.lock().await;
    let db = fresh_multi_schema_db("entity_first_mysql_multi_schema_discover").await?;

    let planned = plan_builder(&db, &FullSet.register(builder(&db)), &Default::default()).await?;
    let creates = planned
        .sql
        .iter()
        .filter(|s| s.contains("CREATE TABLE"))
        .count();
    assert_eq!(creates, 3, "widget + gadget + thing: {:?}", planned.sql);

    let sql_all = planned.sql.join(" ");
    assert!(
        sql_all.contains(&format!("`{SCHEMA_A}`.`widget`")),
        "{sql_all}"
    );
    assert!(
        sql_all.contains(&format!("`{SCHEMA_B}`.`gadget`")),
        "{sql_all}"
    );

    Ok(())
}

/// Applying a multi-database plan twice: second plan sees the first's tables.
#[tokio::test]
#[cfg(feature = "sqlx-mysql")]
async fn test_apply_multi_schema_twice_is_idempotent() -> Result<(), DbErr> {
    let _guard = SCHEMA_LOCK.lock().await;
    let db = fresh_multi_schema_db("entity_first_mysql_multi_schema_sync").await?;

    apply_plan(&db, &FullSet.register(builder(&db))).await?;
    let second = apply_plan(&db, &FullSet.register(builder(&db))).await?;
    assert!(second.sql.is_empty(), "{:?}", second.sql);

    assert!(table_exists_in_schema(&db, SCHEMA_A, "widget").await?);
    assert!(table_exists_in_schema(&db, SCHEMA_B, "gadget").await?);
    assert!(table_exists_in_schema(&db, "entity_first_mysql_multi_schema_sync", "thing").await?);

    Ok(())
}

/// Column added to an entity in another database is `ADD COLUMN`, not `CREATE TABLE`.
#[tokio::test]
#[cfg(feature = "sqlx-mysql")]
async fn test_plan_detects_added_column_in_non_default_schema() -> Result<(), DbErr> {
    let _guard = SCHEMA_LOCK.lock().await;
    let db = fresh_multi_schema_db("entity_first_mysql_multi_schema_column").await?;
    builder(&db).register(widget_v1::Entity).apply(&db).await?;

    let planned = plan_builder(&db, &FullSetV2.register(builder(&db)), &Default::default()).await?;
    let sql_all = planned.sql.join(" ");
    assert!(
        sql_all.contains("ADD COLUMN") && sql_all.contains("description"),
        "should ADD COLUMN description on schema_a.widget: {sql_all}"
    );
    assert!(
        !planned
            .sql
            .iter()
            .any(|s| s.contains("CREATE TABLE") && s.contains("widget")),
        "widget must not be re-created: {sql_all}"
    );

    Ok(())
}

/// Entity's `schema_name` changed (schema_a -> schema_b). Unlike PostgreSQL,
/// schema_a is no longer referenced, so it is not scanned: no question, no
/// drop, old table untouched.
#[tokio::test]
#[cfg(feature = "sqlx-mysql")]
async fn test_plan_ignores_orphan_after_schema_rename() -> Result<(), DbErr> {
    let _guard = SCHEMA_LOCK.lock().await;
    let db = fresh_multi_schema_db("entity_first_mysql_multi_schema_rename").await?;
    builder(&db).register(widget_v1::Entity).apply(&db).await?;
    assert!(table_exists_in_schema(&db, SCHEMA_A, "widget").await?);

    let planned = plan_builder(
        &db,
        &builder(&db).register(widget_in_schema_b::Entity),
        &Default::default(),
    )
    .await?;
    assert!(planned.plan.is_complete(), "{:?}", planned.plan.questions);
    assert!(
        !planned.sql.iter().any(|s| s.contains(SCHEMA_A)),
        "schema_a must not be scanned or dropped: {:?}",
        planned.sql
    );
    assert!(table_exists_in_schema(&db, SCHEMA_A, "widget").await?);

    Ok(())
}

/// Table renamed within one database ⇒ MySQL `RENAME TABLE`, no CREATE+DROP.
#[tokio::test]
#[cfg(feature = "sqlx-mysql")]
async fn test_table_rename_same_database() -> Result<(), DbErr> {
    let _guard = SCHEMA_LOCK.lock().await;
    let db = fresh_multi_schema_db("entity_first_mysql_rename").await?;
    builder(&db).register(origin_v1::Entity).apply(&db).await?;

    let target = builder(&db).register(destination::Entity);
    let planned = plan_builder(&db, &target, &Default::default()).await?;
    assert!(
        matches!(
            &planned.plan.questions[..],
            [q] if q.choices[0].id == sea_orm::ChoiceId::RenameTable(sea_orm::TableId::new("destination"))
        ),
        "{:?}",
        planned.plan.questions
    );

    let renamed = plan_builder(&db, &target, &planned.first_choice()).await?;
    assert_eq!(renamed.sql, ["RENAME TABLE `origin` TO `destination`"]);
    for sql in &renamed.sql {
        db.execute_unprepared(sql).await?;
    }
    let again = plan_builder(&db, &target, &Default::default()).await?;
    assert!(
        again.sql.is_empty() && again.plan.is_complete(),
        "{again:?}"
    );

    Ok(())
}

/// A database no registered entity references is never scanned, even
/// without `.exclude_schema(...)`.
#[tokio::test]
#[cfg(feature = "sqlx-mysql")]
async fn test_unreferenced_schema_never_scanned_for_orphans() -> Result<(), DbErr> {
    let _guard = SCHEMA_LOCK.lock().await;
    let db = fresh_multi_schema_db("entity_first_mysql_multi_schema_exclude").await?;

    let url = std::env::var("DATABASE_URL").expect("Environment variable 'DATABASE_URL' not set");
    let base_url = match url.rfind('/') {
        Some(pos) if pos > "mysql://".len() => url[..pos].to_owned(),
        _ => url.clone(),
    };
    let root = Database::connect(ConnectOptions::new(url.clone())).await?;
    root.execute_unprepared("DROP DATABASE IF EXISTS `entity_first_mysql_foreign_schema`")
        .await?;
    root.execute_unprepared("CREATE DATABASE `entity_first_mysql_foreign_schema`")
        .await?;
    let foreign_db = Database::connect(ConnectOptions::new(format!(
        "{base_url}/entity_first_mysql_foreign_schema"
    )))
    .await?;
    foreign_db
        .execute_unprepared("CREATE TABLE foreign_table (id INT NOT NULL)")
        .await?;
    assert!(schema_exists(&db, "entity_first_mysql_foreign_schema").await?);

    let planned = plan_builder(
        &db,
        &builder(&db).register(thing::Entity),
        &Default::default(),
    )
    .await?;
    assert!(
        !format!("{:?}", planned.plan).contains("entity_first_mysql_foreign_schema"),
        "a database no entity references must never be scanned: {:?}",
        planned.plan
    );

    Ok(())
}
