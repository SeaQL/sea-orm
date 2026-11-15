pub mod bakery_chain;
pub mod bakery_dense;
pub mod blogger;
pub mod blogger_legacy;
pub mod features;
pub mod film_store;
pub mod fixtures;
pub mod helpers;
#[cfg(not(feature = "sync"))]
pub mod runtime;
pub mod setup;

use sea_orm::DatabaseConnection;

/// Test stand-in for removed `SchemaBuilder::sync`: plan entities against DB, run it.
/// Panics on open questions.
#[cfg(feature = "schema-sync")]
#[allow(async_fn_in_trait)]
pub trait Migrate {
    async fn migrate(self, db: &DatabaseConnection) -> Result<(), sea_orm::DbErr>;
}

#[cfg(feature = "schema-sync")]
impl Migrate for sea_orm::SchemaBuilder {
    async fn migrate(self, db: &DatabaseConnection) -> Result<(), sea_orm::DbErr> {
        use sea_orm::ConnectionTrait;
        let current = sea_orm::current_namespace(db).await?;
        let entities = sea_orm::scan_entities(&self, current.as_deref());
        let live = sea_orm::scan_database(db, &entities, &self.scan_options()).await?;
        let plan = sea_orm::plan(&live, &entities, &Default::default(), &Default::default())?;
        assert!(plan.is_complete(), "{:?}", plan.questions);
        let backend = db.get_database_backend();
        for s in sea_orm::render(&plan.operations, backend, current.as_deref())? {
            db.execute_raw(s.stmt).await?;
        }
        Ok(())
    }
}

pub struct TestContext {
    base_url: String,
    db_name: String,
    pub db: DatabaseConnection,
}

impl TestContext {
    pub async fn new(test_name: &str) -> Self {
        dotenv::from_filename(".env.local").ok();
        dotenv::from_filename(".env").ok();

        let base_url =
            std::env::var("DATABASE_URL").expect("Environment variable 'DATABASE_URL' not set");
        let db: DatabaseConnection = setup::setup(&base_url, test_name).await;

        Self {
            base_url,
            db_name: test_name.to_string(),
            db,
        }
    }

    pub async fn delete(&self) {
        setup::tear_down(&self.base_url, &self.db_name).await;
    }
}
