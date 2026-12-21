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
pub fn stream() -> Result<(), DbErr> {
    let ctx = TestContext::new("stream");
    create_bakery_table(&ctx.db)?;

    let bakery = bakery::ActiveModel {
        name: Set("SeaSide Bakery".to_owned()),
        profit_margin: Set(10.4),
        ..Default::default()
    }
    .save(&ctx.db)?;

    let result = Bakery::find_by_id(bakery.id.clone().unwrap())
        .stream(&ctx.db)?
        .next()
        .unwrap()?;

    assert_eq!(result.id, bakery.id.unwrap());

    ctx.delete();

    Ok(())
}

#[sea_orm_macros::test]
#[cfg(all(feature = "stream", feature = "rusqlite"))]
pub fn transaction_stream_reads_its_uncommitted_rows() -> Result<(), DbErr> {
    use sea_orm::{Database, TransactionTrait};

    let db = Database::connect("sqlite::memory:")?;
    create_bakery_table(&db)?;

    let txn = db.begin()?;
    let bakery = bakery::ActiveModel {
        name: Set("SeaSide Bakery".to_owned()),
        profit_margin: Set(10.4),
        ..Default::default()
    }
    .insert(&txn)?;

    let mut rows = Bakery::find_by_id(bakery.id).stream(&txn)?;
    assert_eq!(rows.next().transpose()?, Some(bakery));
    assert!(rows.next().is_none());
    drop(rows);
    txn.rollback()
}
