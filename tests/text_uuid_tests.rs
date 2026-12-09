pub mod common {
    #[cfg(not(feature = "sync"))]
    pub mod runtime;
    pub mod setup;
    pub use setup::TestContext;
    pub mod features;
}
use common::{TestContext, features::*, setup::*};
use sea_orm::{DatabaseConnection, IntoActiveModel, NotSet, Set, entity::prelude::*};
use uuid::Uuid;

mod sample {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "sample")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub id: TextUuid,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

#[sea_orm_macros::test]
async fn text_uuid_test() -> Result<(), DbErr> {
    let ctx = TestContext::new("text_uuid_test").await;
    let db = &ctx.db;

    let uuid = Uuid::new_v4();

    db.get_schema_builder()
        .register(sample::Entity)
        .apply(db)
        .await?;

    let entry = sample::ActiveModel {
        id: Set(uuid.into()),
    }
    .insert(db)
    .await?;

    assert_eq!(*entry.id, uuid);

    Ok(())
}

mod parent {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "text_uuid_parent")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub id: TextUuid,
        #[sea_orm(has_many)]
        pub children: HasMany<super::child::Entity>,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

mod child {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "text_uuid_child")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub id: TextUuid,
        pub parent_id: TextUuid,
        #[sea_orm(belongs_to, from = "parent_id", to = "id")]
        pub parent: BelongsTo<super::parent::Entity>,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

// A LEFT JOIN without a matching row fills the joined columns with NULL,
// so a nested `Option` of a model with a `TextUuid` field must decode as `None`.
#[sea_orm_macros::test]
async fn text_uuid_left_join_without_match() -> Result<(), DbErr> {
    use sea_orm::{DerivePartialModel, QueryOrder};

    #[derive(Debug, PartialEq, DerivePartialModel)]
    #[sea_orm(entity = "child::Entity")]
    struct ChildId {
        id: TextUuid,
    }

    #[derive(Debug, PartialEq, DerivePartialModel)]
    #[sea_orm(entity = "parent::Entity")]
    struct ParentWithChild {
        id: TextUuid,
        #[sea_orm(nested)]
        child: Option<ChildId>,
    }

    let ctx = TestContext::new("text_uuid_left_join_without_match").await;
    let db = &ctx.db;

    db.get_schema_builder()
        .register(parent::Entity)
        .register(child::Entity)
        .apply(db)
        .await?;

    let parent_id = TextUuid::from(Uuid::new_v4());
    parent::ActiveModel {
        id: Set(parent_id),
        ..Default::default()
    }
    .insert(db)
    .await?;

    let rows: Vec<ParentWithChild> = parent::Entity::find()
        .left_join(child::Entity)
        .order_by_asc(parent::COLUMN.id)
        .into_partial_model()
        .all(db)
        .await?;

    assert_eq!(
        rows,
        [ParentWithChild {
            id: parent_id,
            child: None,
        }]
    );

    ctx.delete().await;

    Ok(())
}

#[cfg(all(feature = "serde", feature = "with-json"))]
#[test]
fn text_uuid_serde_uses_uuid_string() -> Result<(), serde_json::Error> {
    let uuid = Uuid::parse_str("67e55044-10b1-426f-9247-bb680e5fe0c8").unwrap();
    let text_uuid = TextUuid::from(uuid);

    let json = serde_json::to_string(&text_uuid)?;
    assert_eq!(json, format!("\"{uuid}\""));
    assert_eq!(serde_json::from_str::<TextUuid>(&json)?, text_uuid);
    assert!(serde_json::from_str::<TextUuid>("\"not-a-uuid\"").is_err());

    Ok(())
}
