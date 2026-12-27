//! Entity-first planning across multiple non-default PostgreSQL schemas:
//! tables outside `public` must be seen, diffed, moved and protected.
//!
//! Requires a real PostgreSQL connection via `DATABASE_URL`, since SQLite has
//! no concept of multiple schemas.
#![cfg(all(feature = "entity-first", feature = "sqlx-postgres"))]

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

/// `widget` v1, pinned to schema `entity_first_schema_a`.
mod widget_v1 {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(schema_name = "entity_first_schema_a", table_name = "widget")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub name: String,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

/// `widget` v2 — adds a `description` column, same schema + table as v1.
mod widget_v2 {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(schema_name = "entity_first_schema_a", table_name = "widget")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub name: String,
        pub description: String,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

/// `gadget`, pinned to a different non-default schema, `entity_first_schema_b`.
mod gadget {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(schema_name = "entity_first_schema_b", table_name = "gadget")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub label: String,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

/// `thing` — no `schema_name`, lives in the connection's default (`public`) schema.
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

/// Also named `widget`, but pinned to schema `entity_first_schema_b` with a
/// different column set. Used to prove discovery doesn't conflate same-named
/// tables living in different schemas.
mod widget_in_schema_b {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(schema_name = "entity_first_schema_b", table_name = "widget")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub tag: String,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

/// Same table name (`widget`) and same columns as `widget_v1`, but pinned to
/// `entity_first_schema_b` instead of `entity_first_schema_a` — a pure
/// schema move (no rename), with an identical column signature so table-move
/// detection should actually match it (unlike `widget_in_schema_b` above).
mod widget_moved {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(schema_name = "entity_first_schema_b", table_name = "widget")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub name: String,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

/// Same columns as `widget_v1`, but both a different table name (`sprocket`)
/// *and* a different schema (`entity_first_schema_b`) — a combined
/// rename + schema move.
mod sprocket_renamed_and_moved {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(schema_name = "entity_first_schema_b", table_name = "sprocket")]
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

struct CollisionSet;
impl EntitySet for CollisionSet {
    fn register(self, builder: SchemaBuilder) -> SchemaBuilder {
        builder
            .register(widget_v1::Entity)
            .register(widget_in_schema_b::Entity)
    }
}

// ---------------------------------------------------------------------------
// DB setup helpers
// ---------------------------------------------------------------------------

/// Connects to a fresh, empty database (dropped + recreated) with the two
/// non-default schemas used by these tests already in place.
async fn fresh_multi_schema_db(db_name: &str) -> Result<DatabaseConnection, DbErr> {
    let url = std::env::var("DATABASE_URL").expect("Environment variable 'DATABASE_URL' not set");
    // Strip the existing `/<database>` path segment (if any) so we can swap in `db_name`.
    let base_url = match url.rfind('/') {
        Some(pos) if pos > "postgres://".len() => url[..pos].to_owned(),
        _ => url.clone(),
    };

    let root = Database::connect(ConnectOptions::new(url.clone())).await?;
    root.execute_unprepared(&format!(r#"DROP DATABASE IF EXISTS "{db_name}""#))
        .await?;
    root.execute_unprepared(&format!(r#"CREATE DATABASE "{db_name}""#))
        .await?;

    let db = Database::connect(ConnectOptions::new(format!("{base_url}/{db_name}"))).await?;
    db.execute_unprepared("CREATE SCHEMA IF NOT EXISTS entity_first_schema_a")
        .await?;
    db.execute_unprepared("CREATE SCHEMA IF NOT EXISTS entity_first_schema_b")
        .await?;
    Ok(db)
}

/// Connects to a fresh, empty database (dropped + recreated) with *no*
/// schemas pre-created — used to verify `discover`/`sync` provision the
/// namespaces themselves rather than assuming they already exist.
async fn fresh_db_no_schemas(db_name: &str) -> Result<DatabaseConnection, DbErr> {
    let url = std::env::var("DATABASE_URL").expect("Environment variable 'DATABASE_URL' not set");
    let base_url = match url.rfind('/') {
        Some(pos) if pos > "postgres://".len() => url[..pos].to_owned(),
        _ => url.clone(),
    };

    let root = Database::connect(ConnectOptions::new(url.clone())).await?;
    root.execute_unprepared(&format!(r#"DROP DATABASE IF EXISTS "{db_name}""#))
        .await?;
    root.execute_unprepared(&format!(r#"CREATE DATABASE "{db_name}""#))
        .await?;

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

/// Plan on an empty (but schema-created) database creates every table,
/// each qualified with its entity's own `schema_name`.
#[tokio::test]
#[cfg(feature = "sqlx-postgres")]
async fn test_plan_creates_tables_in_correct_schemas() -> Result<(), DbErr> {
    let db = fresh_multi_schema_db("entity_first_multi_schema_discover").await?;

    let planned = plan_builder(&db, &FullSet.register(builder(&db)), &Default::default()).await?;
    let creates = planned
        .sql
        .iter()
        .filter(|s| s.to_uppercase().contains("CREATE TABLE"))
        .count();
    assert_eq!(creates, 3, "widget + gadget + thing: {:?}", planned.sql);

    let sql_all = planned.sql.join(" ");
    assert!(
        sql_all.contains(r#""entity_first_schema_a"."widget""#),
        "{sql_all}"
    );
    assert!(
        sql_all.contains(r#""entity_first_schema_b"."gadget""#),
        "{sql_all}"
    );
    assert!(
        sql_all.contains(r#""thing""#) && !sql_all.contains(r#"."thing""#),
        "thing should be unqualified (default schema): {sql_all}"
    );

    Ok(())
}

/// Applying a multi-schema plan twice: second plan sees the first's tables.
#[tokio::test]
#[cfg(feature = "sqlx-postgres")]
async fn test_apply_multi_schema_twice_is_idempotent() -> Result<(), DbErr> {
    let db = fresh_multi_schema_db("entity_first_multi_schema_sync").await?;

    apply_plan(&db, &FullSet.register(builder(&db))).await?;
    let second = apply_plan(&db, &FullSet.register(builder(&db))).await?;
    assert!(second.sql.is_empty(), "{:?}", second.sql);

    assert!(table_exists_in_schema(&db, "entity_first_schema_a", "widget").await?);
    assert!(table_exists_in_schema(&db, "entity_first_schema_b", "gadget").await?);
    assert!(table_exists_in_schema(&db, "public", "thing").await?);

    Ok(())
}

/// Column added to an entity in a non-default schema is `ADD COLUMN`, not `CREATE TABLE`.
#[tokio::test]
#[cfg(feature = "sqlx-postgres")]
async fn test_plan_detects_added_column_in_non_default_schema() -> Result<(), DbErr> {
    let db = fresh_multi_schema_db("entity_first_multi_schema_column").await?;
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

/// Same table name in two schemas: each diffed against its own, no spurious diff.
#[tokio::test]
#[cfg(feature = "sqlx-postgres")]
async fn test_plan_no_cross_schema_name_collision() -> Result<(), DbErr> {
    let db = fresh_multi_schema_db("entity_first_multi_schema_collision").await?;
    CollisionSet.register(builder(&db)).apply(&db).await?;

    assert!(table_exists_in_schema(&db, "entity_first_schema_a", "widget").await?);
    assert!(table_exists_in_schema(&db, "entity_first_schema_b", "widget").await?);

    let planned = plan_builder(
        &db,
        &CollisionSet.register(builder(&db)),
        &Default::default(),
    )
    .await?;
    assert!(planned.sql.is_empty(), "{:?}", planned.sql);
    assert!(planned.plan.is_complete(), "{:?}", planned.plan.questions);

    Ok(())
}

/// Missing non-default schemas are created first, then their tables.
#[tokio::test]
#[cfg(feature = "sqlx-postgres")]
async fn test_plan_creates_missing_schema_from_scratch() -> Result<(), DbErr> {
    let db = fresh_db_no_schemas("entity_first_multi_schema_missing_schema").await?;

    assert!(!schema_exists(&db, "entity_first_schema_a").await?);
    assert!(!schema_exists(&db, "entity_first_schema_b").await?);

    apply_plan(&db, &FullSet.register(builder(&db))).await?;

    assert!(schema_exists(&db, "entity_first_schema_a").await?);
    assert!(schema_exists(&db, "entity_first_schema_b").await?);
    assert!(table_exists_in_schema(&db, "entity_first_schema_a", "widget").await?);
    assert!(table_exists_in_schema(&db, "entity_first_schema_b", "gadget").await?);

    Ok(())
}

/// Plan creates missing namespaces first and summarizes them.
#[tokio::test]
#[cfg(feature = "sqlx-postgres")]
async fn test_plan_includes_missing_schema() -> Result<(), DbErr> {
    let db = fresh_db_no_schemas("entity_first_multi_schema_interpret").await?;

    let planned = plan_builder(&db, &FullSet.register(builder(&db)), &Default::default()).await?;
    let sql_all = planned.sql.join(" ");
    assert!(
        sql_all.contains(r#"CREATE SCHEMA IF NOT EXISTS "entity_first_schema_a""#),
        "{sql_all}"
    );
    assert!(
        sql_all.contains(r#"CREATE SCHEMA IF NOT EXISTS "entity_first_schema_b""#),
        "{sql_all}"
    );
    assert!(
        planned
            .sql
            .first()
            .is_some_and(|s| s.to_uppercase().contains("CREATE SCHEMA")),
        "CREATE SCHEMA must be the first statement, got: {sql_all}"
    );

    let changes: Vec<String> = planned
        .plan
        .operations
        .iter()
        .map(|o| sea_orm::summarize(&o.op))
        .collect();
    for ns in ["entity_first_schema_a", "entity_first_schema_b"] {
        assert!(
            changes.contains(&format!("Create namespace `{ns}`")),
            "{changes:?}"
        );
    }

    Ok(())
}

/// Entity's `schema_name` changed (schema_a -> schema_b): asked as a move;
/// answered unrelated, schema_a's copy is an orphan and dropped. Every schema
/// is scanned, not just ones current entities reference.
#[tokio::test]
#[cfg(feature = "sqlx-postgres")]
async fn test_plan_detects_orphan_after_schema_rename() -> Result<(), DbErr> {
    let db = fresh_multi_schema_db("entity_first_multi_schema_rename").await?;
    builder(&db).register(widget_v1::Entity).apply(&db).await?;

    let target = builder(&db).register(widget_in_schema_b::Entity);
    let planned = plan_builder(&db, &target, &Default::default()).await?;
    assert_eq!(
        planned.plan.questions.len(),
        1,
        "{:?}",
        planned.plan.questions
    );

    let unrelated = plan_builder(&db, &target, &planned.unrelated()).await?;
    let sql_all = unrelated.sql.join(" ");
    assert!(
        sql_all.contains("DROP TABLE") && sql_all.contains(r#""entity_first_schema_a"."widget""#),
        "should drop orphaned schema_a.widget: {sql_all}"
    );

    Ok(())
}

/// Same table, other schema: answered as move ⇒ `SET SCHEMA`, no CREATE+DROP.
#[tokio::test]
#[cfg(feature = "sqlx-postgres")]
async fn test_table_schema_move() -> Result<(), DbErr> {
    let db = fresh_multi_schema_db("entity_first_multi_schema_move").await?;
    builder(&db).register(widget_v1::Entity).apply(&db).await?;

    let target = builder(&db).register(widget_moved::Entity);
    let planned = plan_builder(&db, &target, &Default::default()).await?;
    assert!(
        matches!(
            &planned.plan.questions[..],
            [q] if q.choices[0].id
                == sea_orm::ChoiceId::RenameTable(sea_orm::TableId::qualified("entity_first_schema_b", "widget"))
        ),
        "{:?}",
        planned.plan.questions
    );

    let moved = plan_builder(&db, &target, &planned.first_choice()).await?;
    let sql_all = moved.sql.join(" ");
    assert_eq!(
        moved.sql,
        [r#"ALTER TABLE "entity_first_schema_a"."widget" SET SCHEMA "entity_first_schema_b""#],
        "{sql_all}"
    );
    for sql in &moved.sql {
        db.execute_unprepared(sql).await?;
    }
    assert!(table_exists_in_schema(&db, "entity_first_schema_b", "widget").await?);

    Ok(())
}

/// Renamed and moved at once ⇒ `RENAME TO`, then `SET SCHEMA`.
#[tokio::test]
#[cfg(feature = "sqlx-postgres")]
async fn test_table_rename_and_schema_move() -> Result<(), DbErr> {
    let db = fresh_multi_schema_db("entity_first_multi_schema_rename_move").await?;
    builder(&db).register(widget_v1::Entity).apply(&db).await?;

    let target = builder(&db).register(sprocket_renamed_and_moved::Entity);
    let planned = plan_builder(&db, &target, &Default::default()).await?;
    assert_eq!(
        planned.plan.questions.len(),
        1,
        "{:?}",
        planned.plan.questions
    );

    let moved = plan_builder(&db, &target, &planned.first_choice()).await?;
    assert_eq!(
        moved.sql,
        [
            r#"ALTER TABLE "entity_first_schema_a"."widget" RENAME TO "sprocket""#,
            r#"ALTER TABLE "entity_first_schema_a"."sprocket" SET SCHEMA "entity_first_schema_b""#,
        ]
    );
    for sql in &moved.sql {
        db.execute_unprepared(sql).await?;
    }
    assert!(table_exists_in_schema(&db, "entity_first_schema_b", "sprocket").await?);

    Ok(())
}

/// `.exclude_schema(...)` keeps another application's schema out of the scan,
/// so its tables are never proposed for drops.
#[tokio::test]
#[cfg(feature = "sqlx-postgres")]
async fn test_exclude_schema_protects_foreign_schema_from_orphan_scan() -> Result<(), DbErr> {
    let db = fresh_multi_schema_db("entity_first_multi_schema_exclude").await?;

    db.execute_unprepared("CREATE SCHEMA IF NOT EXISTS entity_first_foreign_schema")
        .await?;
    db.execute_unprepared(
        r#"CREATE TABLE entity_first_foreign_schema.foreign_table ("id" integer NOT NULL)"#,
    )
    .await?;

    // Seen as orphan, or as a rename candidate of `thing`: either way in the plan
    let planned = plan_builder(
        &db,
        &builder(&db).register(thing::Entity),
        &Default::default(),
    )
    .await?;
    assert!(
        format!("{:?}", planned.plan).contains("foreign_table"),
        "sanity check: without exclude_schema the foreign table is seen: {:?}",
        planned.plan
    );

    let excluded = builder(&db)
        .register(thing::Entity)
        .exclude_schema("entity_first_foreign_schema");
    let planned = plan_builder(&db, &excluded, &Default::default()).await?;
    assert!(
        !format!("{:?}", planned.plan).contains("entity_first_foreign_schema"),
        "excluded schema must never be scanned: {:?}",
        planned.plan
    );

    Ok(())
}
