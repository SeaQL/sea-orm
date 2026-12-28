#![allow(unused_imports, dead_code)]

pub mod common {
    #[cfg(not(feature = "sync"))]
    pub mod runtime;
    pub mod setup;
    pub use setup::TestContext;
    pub mod bakery_chain;
}

pub use common::{TestContext, bakery_chain::*, setup::*};
pub use sea_orm::entity::*;
pub use sea_orm::{ConnectionTrait, DbErr, QueryFilter};

#[sea_orm_macros::test]
#[cfg(feature = "stream")]
pub async fn stream() -> Result<(), DbErr> {
    use futures_util::StreamExt;

    let ctx = TestContext::new("stream").await;
    create_bakery_table(&ctx.db).await?;

    let bakery = bakery::ActiveModel {
        name: Set("SeaSide Bakery".to_owned()),
        profit_margin: Set(10.4),
        ..Default::default()
    }
    .save(&ctx.db)
    .await?;

    let result = Bakery::find_by_id(bakery.id.clone().unwrap())
        .stream(&ctx.db)
        .await?
        .next()
        .await
        .unwrap()?;

    assert_eq!(result.id, bakery.id.unwrap());

    ctx.delete().await;

    Ok(())
}

#[sea_orm_macros::test]
#[cfg(all(feature = "stream", feature = "rusqlite"))]
pub async fn transaction_stream_reads_its_uncommitted_rows() -> Result<(), DbErr> {
    use futures_util::StreamExt;
    use sea_orm::{Database, TransactionTrait};

    let db = Database::connect("sqlite::memory:").await?;
    create_bakery_table(&db).await?;

    let txn = db.begin().await?;
    let bakery = bakery::ActiveModel {
        name: Set("SeaSide Bakery".to_owned()),
        profit_margin: Set(10.4),
        ..Default::default()
    }
    .insert(&txn)
    .await?;

    let mut rows = Bakery::find_by_id(bakery.id).stream(&txn).await?;
    assert_eq!(rows.next().await.transpose()?, Some(bakery));
    assert!(rows.next().await.is_none());
    drop(rows);
    txn.rollback().await
}
