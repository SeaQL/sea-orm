use crate::{
    ConnectionTrait, DatabaseConnection, DatabaseExecutor, DatabaseTransaction, DbErr, QueryResult,
    QueryResultRow, RuntimeErr, Statement,
};
use futures_util::{FutureExt, future::lazy};
use sea_query::SelectStatement;
use sea_schema::sqlx_types::SqlxRow;
use sqlx::Error as SqlxError;
use std::sync::Arc;

fn map_result(result: Result<Vec<QueryResult>, DbErr>) -> Result<Vec<SqlxRow>, SqlxError> {
    match result {
        Ok(rows) => Ok(rows
            .into_iter()
            .filter_map(|r| match r.row {
                #[cfg(feature = "sqlx-mysql")]
                QueryResultRow::SqlxMySql(r) => Some(SqlxRow::MySql(r)),
                #[cfg(feature = "sqlx-postgres")]
                QueryResultRow::SqlxPostgres(r) => Some(SqlxRow::Postgres(r)),
                #[cfg(feature = "sqlx-sqlite")]
                QueryResultRow::SqlxSqlite(r) => Some(SqlxRow::Sqlite(r)),
                #[allow(unreachable_patterns)]
                _ => None,
            })
            .collect()),
        Err(err) => Err(match err {
            DbErr::Conn(RuntimeErr::SqlxError(err)) => {
                Arc::into_inner(err).expect("Should only have one owner")
            }
            DbErr::Exec(RuntimeErr::SqlxError(err)) => {
                Arc::into_inner(err).expect("Should only have one owner")
            }
            DbErr::Query(RuntimeErr::SqlxError(err)) => {
                Arc::into_inner(err).expect("Should only have one owner")
            }
            _ => SqlxError::AnyDriverError(Box::new(err)),
        }),
    }
}

macro_rules! impl_sea_schema_connection {
    ($connection:ty) => {
        impl sea_schema::Connection for $connection {
            fn query_all<'life0, 'async_trait>(
                &'life0 self,
                select: SelectStatement,
            ) -> crate::database::BoxFuture<'async_trait, Result<Vec<SqlxRow>, SqlxError>>
            where
                'life0: 'async_trait,
                Self: 'async_trait,
            {
                // Build on the first poll so the query future can reuse the select's storage.
                Box::pin(
                    lazy(move |_| {
                        let stmt = self.build(&select);
                        ConnectionTrait::query_all_raw(self, stmt)
                    })
                    .flatten()
                    .map(map_result),
                )
            }

            fn query_all_raw<'life0, 'async_trait>(
                &'life0 self,
                sql: String,
            ) -> crate::database::BoxFuture<'async_trait, Result<Vec<SqlxRow>, SqlxError>>
            where
                'life0: 'async_trait,
                Self: 'async_trait,
            {
                Box::pin(
                    lazy(move |_| {
                        let stmt = Statement::from_string(self.get_database_backend(), sql);
                        ConnectionTrait::query_all_raw(self, stmt)
                    })
                    .flatten()
                    .map(map_result),
                )
            }
        }
    };
}

impl_sea_schema_connection!(DatabaseConnection);
impl_sea_schema_connection!(DatabaseTransaction);
impl_sea_schema_connection!(DatabaseExecutor<'_>);
