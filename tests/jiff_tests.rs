#![allow(unused_imports, dead_code)]

pub mod common {
    #[cfg(not(feature = "sync"))]
    pub mod runtime;
    pub mod setup;
    pub use setup::TestContext;
    pub mod features;
}
pub use common::{TestContext, features::*, setup::*};
use sea_orm::{IntoActiveModel, entity::prelude::*};

// AI-generated:
// The same tests for jiff 0.2 (`Jiff*`, `with-jiff`) and jiff 1.x (`Jiff1*`, `with-jiff-1`).
macro_rules! jiff_tests {
    (
        $feature: literal, $mod_name: ident, $table: literal,
        $date: ident, $time: ident, $date_time: ident, $timestamp: ident
    ) => {
        #[cfg(feature = $feature)]
        mod $mod_name {
            use super::*;
            use pretty_assertions::assert_eq;

            mod log {
                use sea_orm::entity::prelude::*;

                #[sea_orm::model]
                #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
                #[sea_orm(table_name = $table)]
                pub struct Model {
                    #[sea_orm(primary_key, auto_increment = false)]
                    pub id: i32,
                    pub date: $date,
                    pub time: $time,
                    pub date_time: $date_time,
                    pub timestamp: $timestamp,
                    pub nullable: Option<$date>,
                }

                impl ActiveModelBehavior for ActiveModel {}
            }

            #[cfg(feature = "sqlx-postgres")]
            mod array {
                use sea_orm::entity::prelude::*;

                #[sea_orm::model]
                #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
                #[sea_orm(table_name = "jiff_array")]
                pub struct Model {
                    #[sea_orm(primary_key, auto_increment = false)]
                    pub id: i32,
                    pub dates: Vec<$date>,
                    pub times: Vec<$time>,
                    pub date_times: Vec<$date_time>,
                    pub timestamps: Vec<$timestamp>,
                }

                impl ActiveModelBehavior for ActiveModel {}
            }

            fn sample() -> log::Model {
                let date = $date::new(2022, 3, 13).unwrap();
                let time = $time::new(16, 24, 0, 0).unwrap();
                log::Model {
                    id: 1,
                    date,
                    time,
                    date_time: date.to_datetime(time),
                    timestamp: $timestamp::from_second(1_647_188_640).unwrap(),
                    nullable: None,
                }
            }

            #[sea_orm_macros::test]
            #[cfg(not(feature = "sqlx-mysql"))]
            async fn round_trip() -> Result<(), DbErr> {
                let ctx = TestContext::new(concat!($table, "_round_trip")).await;
                let db = &ctx.db;

                db.get_schema_builder()
                    .register(log::Entity)
                    .apply(db)
                    .await?;

                let model = sample();
                model.clone().into_active_model().insert(db).await?;
                assert_eq!(log::Entity::find_by_id(1).one(db).await?, Some(model));

                ctx.delete().await;

                Ok(())
            }

            #[sea_orm_macros::test]
            #[cfg(feature = "sqlx-postgres")]
            async fn postgres_array_and_json() -> Result<(), DbErr> {
                let ctx = TestContext::new(concat!($table, "_postgres_array_and_json")).await;
                let db = &ctx.db;

                db.get_schema_builder()
                    .register(log::Entity)
                    .register(array::Entity)
                    .apply(db)
                    .await?;

                let model = sample();
                let array = array::Model {
                    id: 1,
                    dates: vec![model.date, model.date.tomorrow().unwrap()],
                    times: vec![model.time],
                    date_times: vec![model.date_time],
                    timestamps: vec![model.timestamp],
                };
                array.clone().into_active_model().insert(db).await?;
                assert_eq!(array::Entity::find_by_id(1).one(db).await?, Some(array));

                model.into_active_model().insert(db).await?;
                let json = log::Entity::find().into_json().one(db).await?.unwrap();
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
        }
    };
}

jiff_tests!(
    "with-jiff",
    jiff_0_2,
    "jiff_log",
    JiffDate,
    JiffTime,
    JiffDateTime,
    JiffTimestamp
);

jiff_tests!(
    "with-jiff-1",
    jiff_1,
    "jiff1_log",
    Jiff1Date,
    Jiff1Time,
    Jiff1DateTime,
    Jiff1Timestamp
);
