use super::{IntoSchemaManagerConnection, SchemaManagerConnection};
use sea_orm::sea_query::{
    ForeignKeyCreateStatement, ForeignKeyDropStatement, IndexCreateStatement, IndexDropStatement,
    SelectStatement, TableAlterStatement, TableCreateStatement, TableDropStatement,
    TableRenameStatement, TableTruncateStatement,
    extension::postgres::{TypeAlterStatement, TypeCreateStatement, TypeDropStatement},
};
use sea_orm::{ConnectionTrait, DbBackend, DbErr, QueryResult, StatementBuilder, TransactionTrait};
use sea_schema::probe::SchemaProbe;

/// Helper struct for writing migration scripts in migration file
pub struct SchemaManager<'c> {
    conn: SchemaManagerConnection<'c>,
}

impl<'c> SchemaManager<'c> {
    pub fn new<T>(conn: T) -> Self
    where
        T: IntoSchemaManagerConnection<'c>,
    {
        Self {
            conn: conn.into_database_executor(),
        }
    }

    pub fn execute<S>(&self, stmt: S) -> impl Future<Output = Result<(), DbErr>>
    where
        S: StatementBuilder,
    {
        async move { self.conn.execute(&stmt).await.map(|_| ()) }
    }

    #[doc(hidden)]
    pub fn exec_stmt<S>(&self, stmt: S) -> impl Future<Output = Result<(), DbErr>>
    where
        S: StatementBuilder,
    {
        self.execute(stmt)
    }

    pub fn get_database_backend(&self) -> DbBackend {
        self.conn.get_database_backend()
    }

    pub fn get_connection(&self) -> &SchemaManagerConnection<'c> {
        &self.conn
    }
}

/// Transaction Control
impl SchemaManager<'_> {
    /// Begin a new transaction, returning an owned `SchemaManager` backed by it.
    ///
    /// Useful in migrations with `use_transaction() -> Some(false)` for manual
    /// transaction management (e.g., separating DDL and DML into distinct transactions).
    pub async fn begin(&self) -> Result<SchemaManager<'static>, DbErr> {
        let txn = self.conn.begin().await?;
        Ok(SchemaManager {
            conn: SchemaManagerConnection::OwnedTransaction(txn),
        })
    }

    /// Commit the owned transaction. Only valid on a `SchemaManager` created by [`begin()`](Self::begin).
    pub async fn commit(self) -> Result<(), DbErr> {
        match self.conn {
            SchemaManagerConnection::OwnedTransaction(txn) => txn.commit().await,
            _ => Err(DbErr::Custom(
                "Cannot commit: SchemaManager does not own a transaction".into(),
            )),
        }
    }
}

/// Schema Creation
impl SchemaManager<'_> {
    pub fn create_table(
        &self,
        stmt: TableCreateStatement,
    ) -> impl Future<Output = Result<(), DbErr>> {
        self.execute(stmt)
    }

    pub fn create_index(
        &self,
        stmt: IndexCreateStatement,
    ) -> impl Future<Output = Result<(), DbErr>> {
        self.execute(stmt)
    }

    pub fn create_foreign_key(
        &self,
        stmt: ForeignKeyCreateStatement,
    ) -> impl Future<Output = Result<(), DbErr>> {
        self.execute(stmt)
    }

    pub fn create_type(
        &self,
        stmt: TypeCreateStatement,
    ) -> impl Future<Output = Result<(), DbErr>> {
        self.execute(stmt)
    }
}

/// Schema Mutation
impl SchemaManager<'_> {
    pub fn alter_table(
        &self,
        stmt: TableAlterStatement,
    ) -> impl Future<Output = Result<(), DbErr>> {
        self.execute(stmt)
    }

    pub fn drop_table(&self, stmt: TableDropStatement) -> impl Future<Output = Result<(), DbErr>> {
        self.execute(stmt)
    }

    pub fn rename_table(
        &self,
        stmt: TableRenameStatement,
    ) -> impl Future<Output = Result<(), DbErr>> {
        self.execute(stmt)
    }

    pub fn truncate_table(
        &self,
        stmt: TableTruncateStatement,
    ) -> impl Future<Output = Result<(), DbErr>> {
        self.execute(stmt)
    }

    pub fn drop_index(&self, stmt: IndexDropStatement) -> impl Future<Output = Result<(), DbErr>> {
        self.execute(stmt)
    }

    pub fn drop_foreign_key(
        &self,
        stmt: ForeignKeyDropStatement,
    ) -> impl Future<Output = Result<(), DbErr>> {
        self.execute(stmt)
    }

    pub fn alter_type(&self, stmt: TypeAlterStatement) -> impl Future<Output = Result<(), DbErr>> {
        self.execute(stmt)
    }

    pub fn drop_type(&self, stmt: TypeDropStatement) -> impl Future<Output = Result<(), DbErr>> {
        self.execute(stmt)
    }
}

fn table_probe_query<T: AsRef<str>>(
    backend: DbBackend,
    table: T,
) -> Result<SelectStatement, DbErr> {
    match backend {
        #[cfg(feature = "mysql")]
        DbBackend::MySql => Ok(sea_schema::mysql::MySql.has_table(table)),
        #[cfg(feature = "postgres")]
        DbBackend::Postgres => Ok(sea_schema::postgres::Postgres.has_table(table)),
        #[cfg(feature = "sqlite")]
        DbBackend::Sqlite => Ok(sea_schema::sqlite::Sqlite.has_table(table)),
        other => Err(DbErr::BackendNotSupported {
            db: other.as_str(),
            ctx: "has_table",
        }),
    }
}

fn table_probe_result(row: Option<QueryResult>) -> Result<bool, DbErr> {
    let row = row.ok_or_else(|| DbErr::Custom("Failed to check table exists".to_owned()))?;
    row.try_get("", "has_table")
}

/// Schema Inspection.
impl SchemaManager<'_> {
    pub async fn has_table<T>(&self, table: T) -> Result<bool, DbErr>
    where
        T: AsRef<str>,
    {
        let stmt = self
            .conn
            .build(&table_probe_query(self.get_database_backend(), table)?);
        table_probe_result(self.conn.query_one_raw(stmt).await?)
    }

    pub async fn has_column<T, C>(&self, table: T, column: C) -> Result<bool, DbErr>
    where
        T: AsRef<str>,
        C: AsRef<str>,
    {
        let stmt = {
            let query: SelectStatement = match self.conn.get_database_backend() {
                #[cfg(feature = "mysql")]
                DbBackend::MySql => Ok(sea_schema::mysql::MySql.has_column(table, column)),
                #[cfg(feature = "postgres")]
                DbBackend::Postgres => Ok(sea_schema::postgres::Postgres.has_column(table, column)),
                #[cfg(feature = "sqlite")]
                DbBackend::Sqlite => Ok(sea_schema::sqlite::Sqlite.has_column(table, column)),
                other => Err(DbErr::BackendNotSupported {
                    db: other.as_str(),
                    ctx: "has_column",
                }),
            }?;
            self.conn.build(&query)
        };

        let res = self
            .conn
            .query_one_raw(stmt)
            .await?
            .ok_or_else(|| DbErr::Custom("Failed to check column exists".to_owned()))?;

        res.try_get("", "has_column")
    }

    pub async fn has_index<T, I>(&self, table: T, index: I) -> Result<bool, DbErr>
    where
        T: AsRef<str>,
        I: AsRef<str>,
    {
        let stmt = {
            let query: SelectStatement = match self.conn.get_database_backend() {
                #[cfg(feature = "mysql")]
                DbBackend::MySql => Ok(sea_schema::mysql::MySql.has_index(table, index)),
                #[cfg(feature = "postgres")]
                DbBackend::Postgres => Ok(sea_schema::postgres::Postgres.has_index(table, index)),
                #[cfg(feature = "sqlite")]
                DbBackend::Sqlite => Ok(sea_schema::sqlite::Sqlite.has_index(table, index)),
                other => Err(DbErr::BackendNotSupported {
                    db: other.as_str(),
                    ctx: "has_index",
                }),
            }?;
            self.conn.build(&query)
        };

        let res = self
            .conn
            .query_one_raw(stmt)
            .await?
            .ok_or_else(|| DbErr::Custom("Failed to check index exists".to_owned()))?;

        res.try_get("", "has_index")
    }
}

pub(crate) async fn has_table<C, T>(conn: &C, table: T) -> Result<bool, DbErr>
where
    C: ConnectionTrait,
    T: AsRef<str>,
{
    let query = table_probe_query(conn.get_database_backend(), table)?;
    table_probe_result(conn.query_one(&query).await?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sea_orm::{DatabaseBackend, MockDatabase};
    use std::collections::BTreeMap;

    #[tokio::test]
    async fn schema_probe_sqlite_without_sqlx() {
        let db_true = MockDatabase::new(DatabaseBackend::Sqlite)
            .append_query_results([
                [BTreeMap::from([(
                    "has_table".to_owned(),
                    sea_orm::Value::from(true),
                )])],
                [BTreeMap::from([(
                    "has_column".to_owned(),
                    sea_orm::Value::from(false),
                )])],
                [BTreeMap::from([(
                    "has_index".to_owned(),
                    sea_orm::Value::from(true),
                )])],
            ])
            .into_connection();

        let manager = SchemaManager::new(&db_true);

        #[cfg(feature = "sqlite")]
        {
            assert!(manager.has_table("users").await.unwrap());
            assert!(!manager.has_column("users", "email").await.unwrap());
            assert!(manager.has_index("users", "idx_users_email").await.unwrap());

            let log = db_true.into_transaction_log();
            assert_eq!(log.len(), 3);
            let sql0 = format!("{:?}", log[0]);
            let sql1 = format!("{:?}", log[1]);
            let sql2 = format!("{:?}", log[2]);
            assert!(sql0.contains("sqlite_master"));
            assert!(sql1.contains("pragma_table_info"));
            assert!(sql2.contains("sqlite_master"));
        }

        #[cfg(not(feature = "sqlite"))]
        {
            assert!(matches!(
                manager.has_table("users").await,
                Err(DbErr::BackendNotSupported {
                    db: "Sqlite",
                    ctx: "has_table"
                })
            ));
            assert!(matches!(
                manager.has_column("users", "email").await,
                Err(DbErr::BackendNotSupported {
                    db: "Sqlite",
                    ctx: "has_column"
                })
            ));
            assert!(matches!(
                manager.has_index("users", "idx_users_email").await,
                Err(DbErr::BackendNotSupported {
                    db: "Sqlite",
                    ctx: "has_index"
                })
            ));
        }
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn schema_probe_empty_result_returns_error() {
        let empty: Vec<BTreeMap<String, sea_orm::Value>> = vec![];
        let db = MockDatabase::new(DatabaseBackend::Sqlite)
            .append_query_results([empty.clone(), empty.clone(), empty])
            .into_connection();
        let manager = SchemaManager::new(&db);

        assert!(manager.has_table("users").await.is_err());
        assert!(manager.has_column("users", "email").await.is_err());
        assert!(manager.has_index("users", "idx_users_email").await.is_err());
    }
}
