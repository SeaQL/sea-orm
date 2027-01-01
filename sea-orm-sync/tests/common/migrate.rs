use sea_orm::DatabaseConnection;

/// Test stand-in for removed `SchemaBuilder::sync`: plan entities against DB, run it.
/// Panics on open questions.
#[allow(async_fn_in_trait)]
pub trait Migrate {
    fn migrate(self, db: &DatabaseConnection) -> Result<(), sea_orm::DbErr>;
}

impl Migrate for sea_orm::SchemaBuilder {
    fn migrate(self, db: &DatabaseConnection) -> Result<(), sea_orm::DbErr> {
        use sea_orm::ConnectionTrait;
        let current = sea_orm::current_namespace(db)?;
        let entities = sea_orm::scan_entities(&self, current.as_deref());
        let live = sea_orm::scan_database(db, &entities, &self.scan_options())?;
        let plan = sea_orm::plan(&live, &entities, &Default::default(), &Default::default())?;
        assert!(plan.is_complete(), "{:?}", plan.questions);
        let backend = db.get_database_backend();
        for s in sea_orm::render(&plan.operations, backend, current.as_deref())? {
            db.execute_raw(s.stmt)?;
        }
        Ok(())
    }
}
