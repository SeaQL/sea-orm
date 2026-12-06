use sea_orm::{DatabaseBackend, DbErr, MockDatabase, Value};
use sea_orm_migration::SchemaManager;
use std::collections::BTreeMap;

async fn assert_dialect_probes(
    backend: DatabaseBackend,
    enabled: bool,
    expected_db_name: &str,
    expected_table_sql_fragment: &str,
    expected_column_sql_fragment: &str,
    expected_index_sql_fragment: &str,
) {
    let db = MockDatabase::new(backend)
        .append_query_results([
            [BTreeMap::from([("has_table".to_owned(), Value::from(true))])],
            [BTreeMap::from([(
                "has_column".to_owned(),
                Value::from(false),
            )])],
            [BTreeMap::from([("has_index".to_owned(), Value::from(true))])],
        ])
        .into_connection();

    let manager = SchemaManager::new(&db);

    if enabled {
        assert!(manager.has_table("users").await.unwrap());
        assert!(!manager.has_column("users", "email").await.unwrap());
        assert!(manager.has_index("users", "idx_users_email").await.unwrap());

        let log = db.into_transaction_log();
        assert_eq!(log.len(), 3);
        let sql0 = format!("{:?}", log[0]);
        let sql1 = format!("{:?}", log[1]);
        let sql2 = format!("{:?}", log[2]);
        assert!(
            sql0.contains(expected_table_sql_fragment),
            "unexpected has_table SQL for {backend:?}: {sql0}"
        );
        assert!(
            sql1.contains(expected_column_sql_fragment),
            "unexpected has_column SQL for {backend:?}: {sql1}"
        );
        assert!(
            sql2.contains(expected_index_sql_fragment),
            "unexpected has_index SQL for {backend:?}: {sql2}"
        );
    } else {
        assert!(matches!(
            manager.has_table("users").await,
            Err(DbErr::BackendNotSupported {
                db,
                ctx: "has_table"
            }) if db == expected_db_name
        ));
        assert!(matches!(
            manager.has_column("users", "email").await,
            Err(DbErr::BackendNotSupported {
                db,
                ctx: "has_column"
            }) if db == expected_db_name
        ));
        assert!(matches!(
            manager.has_index("users", "idx_users_email").await,
            Err(DbErr::BackendNotSupported {
                db,
                ctx: "has_index"
            }) if db == expected_db_name
        ));
    }
}

#[tokio::test]
async fn schema_probes_work_for_all_dialects_without_sqlx() {
    assert_dialect_probes(
        DatabaseBackend::Sqlite,
        cfg!(feature = "sqlite"),
        "Sqlite",
        "sqlite_master",
        "pragma_table_info",
        "sqlite_master",
    )
    .await;

    assert_dialect_probes(
        DatabaseBackend::Postgres,
        cfg!(feature = "postgres"),
        "Postgres",
        "information_schema",
        "information_schema",
        "pg_indexes",
    )
    .await;

    assert_dialect_probes(
        DatabaseBackend::MySql,
        cfg!(feature = "mysql"),
        "MySql",
        "information_schema",
        "information_schema",
        "information_schema",
    )
    .await;
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn schema_probes_error_on_empty_rows() {
    let empty: Vec<BTreeMap<String, Value>> = vec![];
    let db = MockDatabase::new(DatabaseBackend::Sqlite)
        .append_query_results([empty.clone(), empty.clone(), empty])
        .into_connection();
    let manager = SchemaManager::new(&db);

    assert!(manager.has_table("users").await.is_err());
    assert!(manager.has_column("users", "email").await.is_err());
    assert!(manager.has_index("users", "idx_users_email").await.is_err());
}
