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

        let log = db.into_transaction_log();
        assert_eq!(log.len(), 3);
        let sql0 = &log[0].statements()[0].sql;
        let sql1 = &log[1].statements()[0].sql;
        let sql2 = &log[2].statements()[0].sql;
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

#[cfg(not(all(feature = "sqlite", feature = "mysql")))]
struct EmptyMigrator;

#[cfg(not(all(feature = "sqlite", feature = "mysql")))]
#[async_trait::async_trait]
impl sea_orm_migration::MigratorTrait for EmptyMigrator {
    fn migrations() -> Vec<Box<dyn sea_orm_migration::MigrationTrait>> {
        vec![]
    }
}

#[cfg(not(all(feature = "sqlite", feature = "mysql")))]
#[tokio::test]
async fn fresh_fails_before_side_effects_when_dialect_feature_disabled() {
    use sea_orm::MockExecResult;
    use sea_orm_migration::MigratorTrait;

    #[cfg(not(feature = "sqlite"))]
    {
        let db = MockDatabase::new(DatabaseBackend::Sqlite)
            .append_exec_results([MockExecResult {
                last_insert_id: 0,
                rows_affected: 0,
            }])
            .into_connection();
        let err = EmptyMigrator::fresh(&db).await.unwrap_err();
        assert!(
            matches!(
                err,
                DbErr::BackendNotSupported {
                    db,
                    ctx: "query_tables"
                } if db == DatabaseBackend::Sqlite.as_str()
            ),
            "unexpected error: {err:?}"
        );
        let log = db.into_transaction_log();
        assert!(
            !log.iter()
                .flat_map(|tx| tx.statements())
                .any(|stmt| stmt.sql.contains("PRAGMA foreign_keys")),
            "PRAGMA foreign_keys = OFF must not execute when sqlite feature is disabled"
        );
    }

    #[cfg(not(feature = "mysql"))]
    {
        let db = MockDatabase::new(DatabaseBackend::MySql)
            .append_exec_results([MockExecResult {
                last_insert_id: 0,
                rows_affected: 0,
            }])
            .into_connection();
        let err = EmptyMigrator::fresh(&db).await.unwrap_err();
        assert!(
            matches!(
                err,
                DbErr::BackendNotSupported {
                    db,
                    ctx: "query_tables"
                } if db == DatabaseBackend::MySql.as_str()
            ),
            "unexpected error: {err:?}"
        );
    }
}
