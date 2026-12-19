#![allow(unused_imports, dead_code)]

pub mod common {
    #[cfg(not(feature = "sync"))]
    pub mod runtime;
    pub mod setup;
    pub use setup::TestContext;
    pub mod features;
}
pub use common::{TestContext, features::*, setup::*};
use pretty_assertions::assert_eq;
use sea_orm::{IntoActiveModel, entity::prelude::*};

mod jiff_log {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "jiff_log")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub id: i32,
        pub date: JiffDate,
        pub time: JiffTime,
        pub date_time: JiffDateTime,
        pub timestamp: JiffTimestamp,
        pub nullable: Option<JiffDate>,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

// AI-generated:
// Round-trips every Jiff type, whichever jiff version `with-jiff` / `with-jiff-1` selects.
#[sea_orm_macros::test]
#[cfg(not(feature = "sqlx-mysql"))]
async fn jiff_round_trip() -> Result<(), DbErr> {
    let ctx = TestContext::new("jiff_round_trip").await;
    let db = &ctx.db;

    db.get_schema_builder()
        .register(jiff_log::Entity)
        .apply(db)
        .await?;

    let date = JiffDate::new(2022, 3, 13).unwrap();
    let time = JiffTime::new(16, 24, 0, 0).unwrap();
    let model = jiff_log::Model {
        id: 1,
        date,
        time,
        date_time: date.to_datetime(time),
        timestamp: JiffTimestamp::from_second(1_647_188_640).unwrap(),
        nullable: None,
    };

    model.clone().into_active_model().insert(db).await?;
    assert_eq!(jiff_log::Entity::find_by_id(1).one(db).await?, Some(model));

    ctx.delete().await;

    Ok(())
}

#[cfg(feature = "sqlx-postgres")]
mod jiff_array {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "jiff_array")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub id: i32,
        pub dates: Vec<JiffDate>,
        pub times: Vec<JiffTime>,
        pub date_times: Vec<JiffDateTime>,
        pub timestamps: Vec<JiffTimestamp>,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

// AI-generated:
// Postgres-only paths: Jiff arrays and `into_json`.
#[sea_orm_macros::test]
#[cfg(feature = "sqlx-postgres")]
async fn jiff_postgres_array_and_json() -> Result<(), DbErr> {
    let ctx = TestContext::new("jiff_postgres_array_and_json").await;
    let db = &ctx.db;

    db.get_schema_builder()
        .register(jiff_log::Entity)
        .register(jiff_array::Entity)
        .apply(db)
        .await?;

    let date = JiffDate::new(2022, 3, 13).unwrap();
    let time = JiffTime::new(16, 24, 0, 0).unwrap();
    let date_time = date.to_datetime(time);
    let timestamp = JiffTimestamp::from_second(1_647_188_640).unwrap();

    let array = jiff_array::Model {
        id: 1,
        dates: vec![date, date.tomorrow().unwrap()],
        times: vec![time],
        date_times: vec![date_time],
        timestamps: vec![timestamp],
    };
    array.clone().into_active_model().insert(db).await?;
    assert_eq!(
        jiff_array::Entity::find_by_id(1).one(db).await?,
        Some(array)
    );

    jiff_log::Model {
        id: 1,
        date,
        time,
        date_time,
        timestamp,
        nullable: None,
    }
    .into_active_model()
    .insert(db)
    .await?;

    let json = jiff_log::Entity::find().into_json().one(db).await?.unwrap();
    assert_eq!(
        json,
        serde_json::json!({
            "id": 1,
            "date": "2022-03-13",
            "time": "16:24:00",
            "date_time": "2022-03-13T16:24:00",
            "timestamp": "2022-03-13T16:24:00Z",
            "nullable": null,
        })
    );

    ctx.delete().await;

    Ok(())
}
