use futures_util::TryStreamExt;
use futures_util::lock::Mutex;
use log::LevelFilter;
use sea_query::Values;
use std::{future::Future, pin::Pin, sync::Arc};

use sqlx::{
    Connection, Executor, Sqlite, SqlitePool,
    pool::PoolConnection,
    sqlite::{SqliteConnectOptions, SqliteQueryResult, SqliteRow},
};

use sea_query_sqlx::SqlxValues;
use tracing::{instrument, warn};

use crate::database::tracing_spans::in_span;
#[cfg(not(feature = "sync"))]
use futures_util::Stream;

use crate::{
    AccessMode, ConnectOptions, DatabaseConnection, DatabaseConnectionType, DatabaseTransaction,
    IsolationLevel, SqliteTransactionMode, Statement, TransactionConnection, TransactionError,
    debug_print, error::*, executor::*, sqlx_error_to_exec_err,
};

use super::sqlx_common::*;

#[cfg(feature = "stream")]
use crate::QueryStream;

/// Defines the [sqlx::sqlite] connector
#[derive(Debug)]
pub struct SqlxSqliteConnector;

/// Defines a sqlx SQLite pool
#[derive(Clone)]
pub struct SqlxSqlitePoolConnection {
    pub(crate) pool: SqlitePool,
    metric_callback: Option<crate::metric::Callback>,
    pub(crate) record_stmt_in_spans: bool,
}

impl std::fmt::Debug for SqlxSqlitePoolConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SqlxSqlitePoolConnection {{ pool: {:?} }}", self.pool)
    }
}

impl From<SqlitePool> for SqlxSqlitePoolConnection {
    fn from(pool: SqlitePool) -> Self {
        SqlxSqlitePoolConnection {
            pool,
            metric_callback: None,
            record_stmt_in_spans: true,
        }
    }
}

impl From<SqlitePool> for DatabaseConnection {
    fn from(pool: SqlitePool) -> Self {
        DatabaseConnectionType::SqlxSqlitePoolConnection(pool.into()).into()
    }
}

impl SqlxSqliteConnector {
    /// Check if the URI provided corresponds to `sqlite:` for a SQLite database
    pub fn accepts(string: &str) -> bool {
        string.starts_with("sqlite:") && string.parse::<SqliteConnectOptions>().is_ok()
    }

    /// Add configuration options for the SQLite database
    pub fn connect(
        options: ConnectOptions,
    ) -> impl Future<Output = Result<DatabaseConnection, DbErr>> {
        let connect = |mut options: ConnectOptions| async move {
            let record_stmt_in_spans = options.get_record_stmt_in_spans();
            let mut sqlx_opts = options
                .url
                .parse::<SqliteConnectOptions>()
                .map_err(sqlx_error_to_conn_err)?;
            if let Some(sqlcipher_key) = &options.sqlcipher_key {
                sqlx_opts = sqlx_opts.pragma("key", sqlcipher_key.clone());
            }
            use sqlx::ConnectOptions as _;
            if !options.sqlx_logging {
                sqlx_opts = sqlx_opts.disable_statement_logging();
            } else {
                sqlx_opts = sqlx_opts.log_statements(options.sqlx_logging_level);
                if options.sqlx_slow_statements_logging_level != LevelFilter::Off {
                    sqlx_opts = sqlx_opts.log_slow_statements(
                        options.sqlx_slow_statements_logging_level,
                        options.sqlx_slow_statements_logging_threshold,
                    );
                }
            }

            if options.get_max_connections().is_none() {
                options.max_connections(1);
            }

            if let Some(f) = &options.sqlite_opts_fn {
                sqlx_opts = f(sqlx_opts);
            }

            let after_conn = options.after_connect.clone();
            let connect_lazy = options.connect_lazy;
            let sqlite_pool_opts_fn = options.sqlite_pool_opts_fn.clone();
            let sqlite_before_acquire = options.sqlite_before_acquire_fn.clone();
            let ping_after_idle = options.test_before_acquire_if_idle_for;
            let mut pool_options = options.sqlx_pool_options();
            pool_options = ConnectOptions::apply_before_acquire::<Sqlite>(
                pool_options,
                ping_after_idle,
                sqlite_before_acquire,
            );

            if let Some(f) = &sqlite_pool_opts_fn {
                pool_options = f(pool_options);
            }

            #[cfg_attr(
                not(feature = "sync"),
                expect(
                    clippy::large_futures,
                    reason = "Await SQLx pool startup inline without a separate allocation"
                )
            )]
            let pool = if connect_lazy {
                pool_options.connect_lazy_with(sqlx_opts)
            } else {
                pool_options
                    .connect_with(sqlx_opts)
                    .await
                    .map_err(sqlx_error_to_conn_err)?
            };

            let pool = SqlxSqlitePoolConnection {
                pool,
                metric_callback: None,
                record_stmt_in_spans,
            };

            #[cfg(feature = "sqlite-use-returning-for-3_35")]
            {
                use super::sqlite::ensure_returning_version;

                #[allow(clippy::large_futures)]
                let version = get_version(&pool).await?;
                ensure_returning_version(&version)?;
            }

            let conn: DatabaseConnection =
                DatabaseConnectionType::SqlxSqlitePoolConnection(pool).into();

            if let Some(cb) = after_conn {
                cb(conn.clone()).await?;
            }

            Ok(conn)
        };
        in_span(options, |_| tracing::trace_span!("connect"), connect)
    }
}

impl SqlxSqliteConnector {
    /// Instantiate a sqlx pool connection to a [DatabaseConnection]
    pub fn from_sqlx_sqlite_pool(pool: SqlitePool) -> DatabaseConnection {
        DatabaseConnectionType::SqlxSqlitePoolConnection(SqlxSqlitePoolConnection {
            pool,
            metric_callback: None,
            record_stmt_in_spans: true,
        })
        .into()
    }
}

#[allow(clippy::large_futures)]
impl SqlxSqlitePoolConnection {
    /// Execute a [Statement] on a SQLite backend
    #[instrument(level = "trace", skip(stmt))]
    pub async fn execute(&self, stmt: Statement) -> Result<ExecResult, DbErr> {
        debug_print!("{}", stmt);

        let mut conn = self.pool.acquire().await.map_err(sqlx_conn_acquire_err)?;
        let query = sqlx_query(&stmt);
        crate::metric::metric!(self.metric_callback, &stmt, {
            match collect_exec_results(Executor::fetch_many(&mut *conn, query)).await {
                Ok(res) => Ok(res.into()),
                Err(err) => Err(sqlx_error_to_exec_err(err)),
            }
        })
    }

    /// Execute an unprepared SQL statement on a SQLite backend
    #[instrument(level = "trace", skip(sql))]
    pub async fn execute_unprepared(&self, sql: &str) -> Result<ExecResult, DbErr> {
        debug_print!("{}", sql);

        let conn = &mut self.pool.acquire().await.map_err(sqlx_conn_acquire_err)?;
        match collect_exec_results(Executor::fetch_many(
            &mut **conn,
            sqlx::AssertSqlSafe(sql.to_owned()),
        ))
        .await
        {
            Ok(res) => Ok(res.into()),
            Err(err) => Err(sqlx_error_to_exec_err(err)),
        }
    }

    /// Get one result from a SQL query. Returns [Option::None] if no match was found
    #[instrument(level = "trace", skip(stmt))]
    pub async fn query_one(&self, stmt: Statement) -> Result<Option<QueryResult>, DbErr> {
        debug_print!("{}", stmt);

        let mut conn = self.pool.acquire().await.map_err(sqlx_conn_acquire_err)?;
        let query = sqlx_query(&stmt);
        crate::metric::metric!(self.metric_callback, &stmt, {
            sqlx_optional_row_result(
                (&mut *conn)
                    .fetch_optional(query)
                    .await
                    .map(|row| row.map(Into::into)),
            )
        })
    }

    /// Get the results of a query returning them as a Vec<[QueryResult]>
    #[instrument(level = "trace", skip(stmt))]
    pub async fn query_all(&self, stmt: Statement) -> Result<Vec<QueryResult>, DbErr> {
        debug_print!("{}", stmt);

        let mut conn = self.pool.acquire().await.map_err(sqlx_conn_acquire_err)?;
        let query = sqlx_query(&stmt);
        crate::metric::metric!(self.metric_callback, &stmt, {
            match query.fetch(&mut *conn).try_collect::<Vec<_>>().await {
                Ok(rows) => Ok(rows.into_iter().map(|r| r.into()).collect()),
                Err(err) => Err(sqlx_error_to_query_err(err)),
            }
        })
    }

    #[cfg(not(feature = "sync"))]
    pub(crate) fn query_stream(
        &self,
        stmt: Statement,
    ) -> impl Stream<Item = Result<QueryResult, DbErr>> + Send + use<> {
        use crate::database::stream::metric::MetricStream;
        use std::time::Duration;

        let pool = self.pool.clone();
        let metric_callback = self.metric_callback.clone();
        async_stream::try_stream! {
            debug_print!("{}", stmt);
            let mut conn = pool.acquire().await.map_err(sqlx_conn_acquire_err)?;
            let query = sqlx_query(&stmt);
            let stream = query
                .fetch(&mut *conn)
                .map_ok(Into::into)
                .map_err(sqlx_error_to_query_err);
            let mut stream = MetricStream::new(
                &metric_callback,
                &stmt,
                Some(Duration::ZERO),
                stream,
            );
            while let Some(row) = stream.try_next().await? {
                yield row;
            }
        }
    }

    /// Stream the results of executing a SQL query
    #[cfg(feature = "stream")]
    #[instrument(level = "trace", name = "stream", skip(stmt))]
    pub async fn stream(&self, stmt: Statement) -> Result<QueryStream, DbErr> {
        debug_print!("{}", stmt);

        let conn = self.pool.acquire().await.map_err(sqlx_conn_acquire_err)?;
        Ok(QueryStream::from((
            conn,
            stmt,
            self.metric_callback.clone(),
        )))
    }

    /// Bundle a set of SQL statements that execute together.
    #[instrument(level = "trace")]
    pub async fn begin(
        &self,
        isolation_level: Option<IsolationLevel>,
        access_mode: Option<AccessMode>,
        sqlite_transaction_mode: Option<SqliteTransactionMode>,
    ) -> Result<DatabaseTransaction, DbErr> {
        let conn = self.pool.acquire().await.map_err(sqlx_conn_acquire_err)?;
        DatabaseTransaction::new_sqlite(
            conn,
            self.metric_callback.clone(),
            self.record_stmt_in_spans,
            isolation_level,
            access_mode,
            sqlite_transaction_mode,
        )
        .await
    }

    /// Create a SQLite transaction
    #[instrument(level = "trace", skip(callback))]
    pub async fn transaction<F, T, E>(
        &self,
        callback: F,
        isolation_level: Option<IsolationLevel>,
        access_mode: Option<AccessMode>,
    ) -> Result<T, TransactionError<E>>
    where
        F: for<'b> FnOnce(
                &'b DatabaseTransaction,
            ) -> Pin<Box<dyn Future<Output = Result<T, E>> + Send + 'b>>
            + Send,
        T: Send,
        E: std::fmt::Display + std::fmt::Debug + Send,
    {
        let conn = self.pool.acquire().await.map_err(sqlx_conn_acquire_err)?;
        let transaction = DatabaseTransaction::new_sqlite(
            conn,
            self.metric_callback.clone(),
            self.record_stmt_in_spans,
            isolation_level,
            access_mode,
            None,
        )
        .await
        .map_err(|e| TransactionError::Connection(e))?;
        transaction.run(callback).await
    }

    pub(crate) fn set_metric_callback<F>(&mut self, callback: F)
    where
        F: Fn(&crate::metric::Info<'_>) + Send + Sync + 'static,
    {
        self.metric_callback = Some(Arc::new(callback));
    }

    /// Checks if a connection to the database is still valid.
    pub async fn ping(&self) -> Result<(), DbErr> {
        let conn = &mut self.pool.acquire().await.map_err(sqlx_conn_acquire_err)?;
        match conn.ping().await {
            Ok(_) => Ok(()),
            Err(err) => Err(sqlx_error_to_conn_err(err)),
        }
    }

    /// Explicitly close the SQLite connection.
    /// See [`Self::close_by_ref`] for usage with references.
    pub async fn close(self) -> Result<(), DbErr> {
        self.close_by_ref().await
    }

    /// Explicitly close the SQLite connection
    pub async fn close_by_ref(&self) -> Result<(), DbErr> {
        self.pool.close().await;
        Ok(())
    }
}

impl From<SqliteRow> for QueryResult {
    fn from(row: SqliteRow) -> QueryResult {
        QueryResult {
            row: QueryResultRow::SqlxSqlite(row),
        }
    }
}

impl From<SqliteQueryResult> for ExecResult {
    fn from(result: SqliteQueryResult) -> ExecResult {
        ExecResult {
            result: ExecResultHolder::SqlxSqlite(result),
        }
    }
}

pub(crate) fn sqlx_query(stmt: &Statement) -> sqlx::query::Query<'_, Sqlite, SqlxValues> {
    let values = stmt
        .values
        .as_ref()
        .map_or(Values(Vec::new()), |values| values.clone());
    sqlx::query_with(sqlx::AssertSqlSafe(stmt.sql.as_str()), SqlxValues(values))
}

pub(crate) async fn set_transaction_config(
    _conn: &mut PoolConnection<Sqlite>,
    isolation_level: Option<IsolationLevel>,
    access_mode: Option<AccessMode>,
) -> Result<(), DbErr> {
    if isolation_level.is_some() {
        warn!("Setting isolation level in a SQLite transaction isn't supported");
    }
    if access_mode.is_some() {
        warn!("Setting access mode in a SQLite transaction isn't supported");
    }
    Ok(())
}

#[cfg(feature = "sqlite-use-returning-for-3_35")]
async fn get_version(conn: &SqlxSqlitePoolConnection) -> Result<String, DbErr> {
    let stmt = Statement {
        sql: "SELECT sqlite_version()".to_string(),
        values: None,
        db_backend: crate::DbBackend::Sqlite,
    };
    #[allow(clippy::large_futures)]
    conn.query_one(stmt)
        .await?
        .ok_or_else(|| {
            DbErr::Conn(RuntimeErr::Internal(
                "Error reading SQLite version".to_string(),
            ))
        })?
        .try_get_by(0)
}

#[cfg(feature = "stream")]
impl
    From<(
        PoolConnection<sqlx::Sqlite>,
        Statement,
        Option<crate::metric::Callback>,
    )> for QueryStream
{
    fn from(
        (conn, stmt, metric_callback): (
            PoolConnection<sqlx::Sqlite>,
            Statement,
            Option<crate::metric::Callback>,
        ),
    ) -> Self {
        QueryStream::build(stmt, crate::InnerConnection::Sqlite(conn), metric_callback)
    }
}

impl crate::DatabaseTransaction {
    pub(crate) fn new_sqlite(
        inner: PoolConnection<sqlx::Sqlite>,
        metric_callback: Option<crate::metric::Callback>,
        record_stmt_in_spans: bool,
        isolation_level: Option<IsolationLevel>,
        access_mode: Option<AccessMode>,
        sqlite_transaction_mode: Option<SqliteTransactionMode>,
    ) -> impl Future<Output = Result<crate::DatabaseTransaction, DbErr>> {
        Self::begin(
            TransactionConnection::new(Mutex::new(crate::InnerConnection::Sqlite(inner))),
            crate::DbBackend::Sqlite,
            metric_callback,
            record_stmt_in_spans,
            isolation_level,
            access_mode,
            sqlite_transaction_mode,
        )
    }
}

#[cfg(feature = "proxy")]
pub(crate) fn from_sqlx_sqlite_row_to_proxy_row(row: &sqlx::sqlite::SqliteRow) -> crate::ProxyRow {
    // https://docs.rs/sqlx-sqlite/0.7.2/src/sqlx_sqlite/type_info.rs.html
    // https://docs.rs/sqlx-sqlite/0.7.2/sqlx_sqlite/types/index.html
    use sea_query::Value;
    use sqlx::{Column, Row, TypeInfo};
    crate::ProxyRow {
        values: row
            .columns()
            .iter()
            .map(|c| {
                (
                    c.name().to_string(),
                    match c.type_info().name() {
                        "BOOLEAN" => {
                            Value::Bool(row.try_get(c.ordinal()).expect("Failed to get boolean"))
                        }

                        "INTEGER" => {
                            Value::Int(row.try_get(c.ordinal()).expect("Failed to get integer"))
                        }

                        "BIGINT" | "INT8" => Value::BigInt(
                            row.try_get(c.ordinal()).expect("Failed to get big integer"),
                        ),

                        "REAL" => {
                            Value::Double(row.try_get(c.ordinal()).expect("Failed to get double"))
                        }

                        "TEXT" => Value::String(
                            row.try_get::<Option<String>, _>(c.ordinal())
                                .expect("Failed to get string"),
                        ),

                        "BLOB" => Value::Bytes(
                            row.try_get::<Option<Vec<u8>>, _>(c.ordinal())
                                .expect("Failed to get bytes"),
                        ),

                        #[cfg(any(
                            feature = "with-chrono",
                            feature = "with-time",
                            feature = "with-jiff",
                            feature = "with-jiff-1"
                        ))]
                        "DATETIME" => {
                            #[allow(unreachable_code)]
                            let value = 'value: {
                                #[cfg(feature = "with-chrono")]
                                {
                                    use chrono::{DateTime, Utc};

                                    break 'value Value::ChronoDateTimeUtc(
                                        row.try_get::<Option<DateTime<Utc>>, _>(c.ordinal())
                                            .expect("Failed to get timestamp"),
                                    );
                                }
                                #[cfg(feature = "with-time")]
                                {
                                    use time::OffsetDateTime;
                                    break 'value Value::TimeDateTimeWithTimeZone(
                                        row.try_get::<Option<OffsetDateTime>, _>(c.ordinal())
                                            .expect("Failed to get timestamp"),
                                    );
                                }
                                #[cfg(feature = "with-jiff")]
                                break 'value Value::JiffDateTime(
                                    row.try_get::<Option<jiff_sqlx::DateTime>, _>(c.ordinal())
                                        .expect("Failed to get timestamp")
                                        .map(Into::into)
                                        .map(Box::new),
                                );
                                #[cfg(feature = "with-jiff-1")]
                                break 'value Value::Jiff1DateTime(
                                    row.try_get::<Option<jiff_sqlx_1::DateTime>, _>(c.ordinal())
                                        .expect("Failed to get timestamp")
                                        .map(Into::into)
                                        .map(Box::new),
                                );
                            };
                            value
                        }
                        #[cfg(any(
                            feature = "with-chrono",
                            feature = "with-time",
                            feature = "with-jiff",
                            feature = "with-jiff-1"
                        ))]
                        "DATE" => {
                            #[allow(unreachable_code)]
                            let value = 'value: {
                                #[cfg(feature = "with-chrono")]
                                {
                                    use chrono::NaiveDate;
                                    break 'value Value::ChronoDate(
                                        row.try_get::<Option<NaiveDate>, _>(c.ordinal())
                                            .expect("Failed to get date"),
                                    );
                                }
                                #[cfg(feature = "with-time")]
                                {
                                    use time::Date;
                                    break 'value Value::TimeDate(
                                        row.try_get::<Option<Date>, _>(c.ordinal())
                                            .expect("Failed to get date"),
                                    );
                                }
                                #[cfg(feature = "with-jiff")]
                                break 'value Value::JiffDate(
                                    row.try_get::<Option<jiff_sqlx::Date>, _>(c.ordinal())
                                        .expect("Failed to get date")
                                        .map(Into::into),
                                );
                                #[cfg(feature = "with-jiff-1")]
                                break 'value Value::Jiff1Date(
                                    row.try_get::<Option<jiff_sqlx_1::Date>, _>(c.ordinal())
                                        .expect("Failed to get date")
                                        .map(Into::into),
                                );
                            };
                            value
                        }

                        #[cfg(any(
                            feature = "with-chrono",
                            feature = "with-time",
                            feature = "with-jiff",
                            feature = "with-jiff-1"
                        ))]
                        "TIME" => {
                            #[allow(unreachable_code)]
                            let value = 'value: {
                                #[cfg(feature = "with-chrono")]
                                {
                                    use chrono::NaiveTime;
                                    break 'value Value::ChronoTime(
                                        row.try_get::<Option<NaiveTime>, _>(c.ordinal())
                                            .expect("Failed to get time"),
                                    );
                                }
                                #[cfg(feature = "with-time")]
                                {
                                    use time::Time;
                                    break 'value Value::TimeTime(
                                        row.try_get::<Option<Time>, _>(c.ordinal())
                                            .expect("Failed to get time"),
                                    );
                                }
                                #[cfg(feature = "with-jiff")]
                                break 'value Value::JiffTime(
                                    row.try_get::<Option<jiff_sqlx::Time>, _>(c.ordinal())
                                        .expect("Failed to get time")
                                        .map(Into::into),
                                );
                                #[cfg(feature = "with-jiff-1")]
                                break 'value Value::Jiff1Time(
                                    row.try_get::<Option<jiff_sqlx_1::Time>, _>(c.ordinal())
                                        .expect("Failed to get time")
                                        .map(Into::into),
                                );
                            };
                            value
                        }

                        _ => unreachable!("Unknown column type: {}", c.type_info().name()),
                    },
                )
            })
            .collect(),
    }
}
