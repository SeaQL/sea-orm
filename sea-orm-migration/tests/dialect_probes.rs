use sea_orm::{DatabaseBackend, DbErr, MockDatabase, Value};
use sea_orm_migration::SchemaManager;
use std::collections::BTreeMap;

async fn assert_dialect_probes(backend: DatabaseBackend, enabled: bool) {
    let db = MockDatabase::new(backend)
        .append_query_results([
            [BTreeMap::from([(
                "has_table".to_owned(),
                Value::from(true),
            )])],
            [BTreeMap::from([(
                "has_column".to_owned(),
                Value::from(false),
            )])],
            [BTreeMap::from([(
                "has_index".to_owned(),
                Value::from(true),
            )])],
        ])
        .into_connection();

    let manager = SchemaManager::new(&db);

    if enabled {
        assert!(manager.has_table("users").await.unwrap());
        assert!(!manager.has_column("users", "email").await.unwrap());
        assert!(manager.has_index("users", "idx_users_email").await.unwrap());
    } else {
        assert!(matches!(
            manager.has_table("users").await,
            Err(DbErr::BackendNotSupported {
                db,
                ctx: "has_table"
            }) if db == backend.as_str()
        ));
        assert!(matches!(
            manager.has_column("users", "email").await,
            Err(DbErr::BackendNotSupported {
                db,
                ctx: "has_column"
            }) if db == backend.as_str()
        ));
        assert!(matches!(
            manager.has_index("users", "idx_users_email").await,
            Err(DbErr::BackendNotSupported {
                db,
                ctx: "has_index"
            }) if db == backend.as_str()
        ));
    }
}

#[tokio::test]
async fn schema_probes_respect_dialect_features() {
    assert_dialect_probes(DatabaseBackend::Sqlite, cfg!(feature = "sqlite")).await;
    assert_dialect_probes(DatabaseBackend::Postgres, cfg!(feature = "postgres")).await;
    assert_dialect_probes(DatabaseBackend::MySql, cfg!(feature = "mysql")).await;
}
