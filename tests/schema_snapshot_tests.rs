//! Round trip: apply entities to empty DB, scan both sides, snapshots must be equal.
#![allow(unused_imports, dead_code)]
pub mod common {
    #[cfg(not(feature = "sync"))]
    pub mod runtime;
    pub mod setup;
    pub use setup::TestContext;
}

use crate::common::TestContext;
use sea_orm::{ConnectionTrait, DbBackend, DbErr, SchemaBuilder};

mod rt_kind {
    use sea_orm::entity::prelude::*;

    #[derive(Debug, Clone, PartialEq, Eq, EnumIter, DeriveActiveEnum)]
    #[sea_orm(rs_type = "String", db_type = "Enum", enum_name = "rt_kind")]
    pub enum Kind {
        #[sea_orm(string_value = "small")]
        Small,
        #[sea_orm(string_value = "large")]
        Large,
    }
}

mod rt_parent {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "rt_parent")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        #[sea_orm(unique)]
        pub code: String,
        #[sea_orm(indexed)]
        pub label: String,
        #[sea_orm(column_type = "Text", nullable)]
        pub note: Option<String>,
        #[sea_orm(column_type = "String(StringLen::N(64))")]
        pub short: String,
        pub flag: bool,
        #[sea_orm(default_value = 7)]
        pub count: i64,
        #[sea_orm(default_value = "hello")]
        pub greeting: String,
        #[sea_orm(default_value = true)]
        pub active: bool,
        #[sea_orm(default_value = 1.5)]
        pub weight: f64,
        #[sea_orm(default_expr = "Expr::current_timestamp()")]
        pub stamp: DateTimeWithTimeZone,
        pub small: i16,
        pub ratio: f64,
        pub price: Decimal,
        #[sea_orm(column_type = "Decimal(Some((10, 4)))")]
        pub precise: Decimal,
        pub uid: Uuid,
        pub data: Json,
        pub created: DateTime,
        pub created_tz: DateTimeWithTimeZone,
        pub day: Date,
        pub at: Time,
        pub bytes: Vec<u8>,
        pub kind: super::rt_kind::Kind,
        #[sea_orm(self_ref, relation_enum = "Parent", from = "parent_id", to = "id")]
        pub parent: BelongsTo<Option<Entity>>,
        pub parent_id: Option<i32>,
        #[sea_orm(has_many)]
        pub children: HasMany<super::rt_child::Entity>,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

mod rt_child {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "rt_child")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub parent_id: i32,
        #[sea_orm(primary_key, auto_increment = false)]
        pub pos: i32,
        #[sea_orm(unique_key = "child_name")]
        pub name: String,
        #[sea_orm(unique_key = "child_name")]
        pub tag: String,
        #[sea_orm(belongs_to, from = "parent_id", to = "id", on_delete = "Cascade")]
        pub parent: BelongsTo<super::rt_parent::Entity>,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

/// Used only as array element.
mod rt_mood {
    use sea_orm::entity::prelude::*;

    #[derive(Debug, Clone, PartialEq, Eq, EnumIter, DeriveActiveEnum)]
    #[sea_orm(rs_type = "String", db_type = "Enum", enum_name = "rt_mood")]
    pub enum Mood {
        #[sea_orm(string_value = "happy")]
        Happy,
        #[sea_orm(string_value = "sad")]
        Sad,
    }
}

/// Postgres only: arrays, jsonb, non-current namespace, cross-namespace FK.
mod rt_pg {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(schema_name = "rt_ns", table_name = "rt_pg")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub tags: Vec<String>,
        pub nums: Vec<i32>,
        pub moods: Vec<super::rt_mood::Mood>,
        #[sea_orm(column_type = "JsonBinary")]
        pub doc: Json,
        pub parent_id: i32,
        #[sea_orm(belongs_to, from = "parent_id", to = "id")]
        pub parent: BelongsTo<super::rt_parent::Entity>,
        pub sibling_id: Option<i64>,
        #[sea_orm(belongs_to, relation_enum = "Sibling", from = "sibling_id", to = "id")]
        pub sibling: BelongsTo<Option<super::rt_pg_sibling::Entity>>,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

mod rt_pg_sibling {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(schema_name = "rt_ns", table_name = "rt_pg_sibling")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(unique)]
        pub name: String,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

fn builder(db: &sea_orm::DatabaseConnection) -> SchemaBuilder {
    let builder = db
        .get_schema_builder()
        .register(rt_parent::Entity)
        .register(rt_child::Entity);
    match db.get_database_backend() {
        DbBackend::Postgres => builder
            .register(rt_pg::Entity)
            .register(rt_pg_sibling::Entity),
        _ => builder,
    }
}

#[sea_orm_macros::test]
#[cfg(feature = "schema-sync")]
async fn snapshot_round_trip() -> Result<(), DbErr> {
    let ctx = TestContext::new("snapshot_round_trip").await;
    let db = &ctx.db;

    builder(db).apply(db).await?;

    let builder = builder(db);
    let current = sea_orm::current_namespace(db).await?;
    let entities = sea_orm::scan_entities(&builder, current.as_deref());
    let live = sea_orm::scan_database(db, &entities, &builder.scan_options()).await?;

    pretty_assertions::assert_eq!(live, entities);

    ctx.delete().await;
    Ok(())
}

/// Plan from empty DB, render, run; plan again must be empty.
#[sea_orm_macros::test]
#[cfg(feature = "schema-sync")]
async fn rendered_plan_round_trip() -> Result<(), DbErr> {
    let ctx = TestContext::new("rendered_plan_round_trip").await;
    let db = &ctx.db;
    let builder = builder(db);
    let current = sea_orm::current_namespace(db).await?;
    let entities = sea_orm::scan_entities(&builder, current.as_deref());
    let opts = builder.scan_options();
    let none = Default::default();

    let live = sea_orm::scan_database(db, &entities, &opts).await?;
    let plan = sea_orm::plan(&live, &entities, &Default::default(), &none)?;
    assert!(plan.is_complete(), "{:?}", plan.questions);
    let backend = db.get_database_backend();
    let stmts = sea_orm::render(&plan.operations, backend, current.as_deref())?;
    for s in stmts {
        db.execute_raw(s.stmt).await?;
    }

    let live = sea_orm::scan_database(db, &entities, &opts).await?;
    let plan = sea_orm::plan(&live, &entities, &Default::default(), &none)?;
    let left: Vec<_> = plan
        .operations
        .iter()
        .map(|o| sea_orm::summarize(&o.op))
        .collect();
    assert!(left.is_empty(), "{left:?}");
    pretty_assertions::assert_eq!(live, entities);

    ctx.delete().await;
    Ok(())
}
