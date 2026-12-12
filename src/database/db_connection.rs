#[cfg(not(feature = "sync"))]
use super::BoxFuture;
#[cfg(not(feature = "sync"))]
use super::tracing_spans::attach_span;
use super::tracing_spans::with_db_span;
use super::transaction::run_async_transaction_callback;
use crate::{
    AccessMode, ConnectionTrait, DatabaseTransaction, ExecResult, IsolationLevel, QueryResult,
    Schema, SchemaBuilder, Statement, StatementBuilder, TransactionError, TransactionOptions,
    TransactionTrait, error::*,
};
#[cfg(not(feature = "sync"))]
use futures_util::FutureExt;
#[cfg(not(feature = "sync"))]
use futures_util::Stream;
#[cfg(not(feature = "sync"))]
use futures_util::future::lazy;
#[cfg(not(feature = "sync"))]
use futures_util::stream::BoxStream;
use std::{fmt::Debug, future::Future, pin::Pin};
use tracing::instrument;
use url::Url;
#[cfg(not(feature = "sync"))]
use {sea_query::SelectStatement, std::borrow::Borrow};

#[cfg(feature = "sqlx-dep")]
use sqlx::pool::PoolConnection;

#[cfg(feature = "rusqlite")]
use crate::driver::rusqlite::{RusqliteInnerConnection, RusqliteSharedConnection};

#[cfg(feature = "stream")]
use crate::StreamTrait;

#[cfg(any(feature = "mock", feature = "proxy"))]
use std::sync::Arc;

/// A handle to a database — implements [`ConnectionTrait`](crate::ConnectionTrait)
/// and [`TransactionTrait`](crate::TransactionTrait) so it works with every
/// query and mutation method in SeaORM.
///
/// Behind the scenes this is a connection pool (for SQLx-backed drivers) or
/// a shared connection (for `rusqlite` / mocks / proxies), so it is cheap
/// to clone — pass `&DbConn` around or `db.clone()` into spawned tasks.
/// Obtain one via [`Database::connect`](crate::Database::connect).
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct DatabaseConnection {
    /// Driver-specific connection or pool. Held in a field so we can attach
    /// orthogonal state (e.g. RBAC) alongside.
    pub inner: DatabaseConnectionType,
    #[cfg(feature = "rbac")]
    pub(crate) rbac: crate::RbacEngineMount,
}

/// The driver-specific connection or pool wrapped by [`DatabaseConnection`].
///
/// Which variants are available depends on enabled feature flags. End users
/// rarely match on this directly; use [`DatabaseConnection`]'s methods
/// instead.
#[derive(Clone)]
pub enum DatabaseConnectionType {
    /// MySQL connection pool (`sqlx-mysql`).
    #[cfg(feature = "sqlx-mysql")]
    SqlxMySqlPoolConnection(crate::SqlxMySqlPoolConnection),

    /// PostgreSQL connection pool (`sqlx-postgres`).
    #[cfg(feature = "sqlx-postgres")]
    SqlxPostgresPoolConnection(crate::SqlxPostgresPoolConnection),

    /// SQLite connection pool (`sqlx-sqlite`).
    #[cfg(feature = "sqlx-sqlite")]
    SqlxSqlitePoolConnection(crate::SqlxSqlitePoolConnection),

    /// SQLite connection shared across threads (`rusqlite`).
    #[cfg(feature = "rusqlite")]
    RusqliteSharedConnection(RusqliteSharedConnection),

    /// In-memory mock connection used for testing (`mock`).
    #[cfg(feature = "mock")]
    MockDatabaseConnection(Arc<crate::MockDatabaseConnection>),

    /// Proxy connection that forwards statements to a user callback (`proxy`).
    #[cfg(feature = "proxy")]
    ProxyDatabaseConnection(Arc<crate::ProxyDatabaseConnection>),

    /// Sentinel for an unconnected [`DatabaseConnection`] (default value);
    /// any query against it returns an error.
    Disconnected,
}

/// Short alias for [`DatabaseConnection`].
pub type DbConn = DatabaseConnection;

impl Default for DatabaseConnection {
    fn default() -> Self {
        DatabaseConnectionType::Disconnected.into()
    }
}

impl From<DatabaseConnectionType> for DatabaseConnection {
    fn from(inner: DatabaseConnectionType) -> Self {
        Self {
            inner,
            #[cfg(feature = "rbac")]
            rbac: Default::default(),
        }
    }
}

/// Identifies which SQL dialect is in use. Passed around so that
/// `sea_query`-built statements can be rendered with the right placeholders,
/// quoting, and feature support. Available variants are gated by feature
/// flags — see the [crate-level documentation](crate).
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum DatabaseBackend {
    /// MySQL / MariaDB.
    MySql,
    /// PostgreSQL.
    Postgres,
    /// SQLite.
    Sqlite,
}

/// Short alias for [`DatabaseBackend`].
pub type DbBackend = DatabaseBackend;

#[derive(Debug)]
pub(crate) enum InnerConnection {
    #[cfg(feature = "sqlx-mysql")]
    MySql(PoolConnection<sqlx::MySql>),
    #[cfg(feature = "sqlx-postgres")]
    Postgres(PoolConnection<sqlx::Postgres>),
    #[cfg(feature = "sqlx-sqlite")]
    Sqlite(PoolConnection<sqlx::Sqlite>),
    #[cfg(feature = "rusqlite")]
    Rusqlite(RusqliteInnerConnection),
    #[cfg(feature = "mock")]
    Mock(Arc<crate::MockDatabaseConnection>),
    #[cfg(feature = "proxy")]
    Proxy(Arc<crate::ProxyDatabaseConnection>),
}

impl Debug for DatabaseConnectionType {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(
            f,
            "{}",
            match self {
                #[cfg(feature = "sqlx-mysql")]
                Self::SqlxMySqlPoolConnection(_) => "SqlxMySqlPoolConnection",
                #[cfg(feature = "sqlx-postgres")]
                Self::SqlxPostgresPoolConnection(_) => "SqlxPostgresPoolConnection",
                #[cfg(feature = "sqlx-sqlite")]
                Self::SqlxSqlitePoolConnection(_) => "SqlxSqlitePoolConnection",
                #[cfg(feature = "rusqlite")]
                Self::RusqliteSharedConnection(_) => "RusqliteSharedConnection",
                #[cfg(feature = "mock")]
                Self::MockDatabaseConnection(_) => "MockDatabaseConnection",
                #[cfg(feature = "proxy")]
                Self::ProxyDatabaseConnection(_) => "ProxyDatabaseConnection",
                Self::Disconnected => "Disconnected",
            }
        )
    }
}

macro_rules! dispatch_statement_with_spans {
    ($db:ident, $stmt:ident, $method:ident, $trace_span:literal, $db_span:literal) => {{
        #[cfg(not(feature = "sync"))]
        let make_span = |db: &DatabaseConnection| tracing::trace_span!($trace_span, self = ?db);

        macro_rules! with_spans {
            ($task:expr) => {{
                let prepare = move || {
                    #[cfg(not(feature = "sync"))]
                    let span = make_span($db);

                    let run = move || async move {
                        with_db_span!(
                            $db_span,
                            $db.get_database_backend(),
                            $stmt.sql.as_str(),
                            record_stmt = $db.get_record_stmt_in_spans(),
                            $task
                        )
                    };
                    #[cfg(not(feature = "sync"))]
                    {
                        attach_span(span, run)
                    }
                    #[cfg(feature = "sync")]
                    run()
                };
                #[cfg(not(feature = "sync"))]
                {
                    lazy(move |_| prepare()).flatten().boxed()
                }
                #[cfg(feature = "sync")]
                prepare()
            }};
        }

        use DatabaseConnectionType::*;
        match &$db.inner {
            #[cfg(feature = "sqlx-mysql")]
            SqlxMySqlPoolConnection(conn) => with_spans!(conn.$method($stmt)),
            #[cfg(feature = "sqlx-postgres")]
            SqlxPostgresPoolConnection(conn) => with_spans!(conn.$method($stmt)),
            #[cfg(feature = "sqlx-sqlite")]
            SqlxSqlitePoolConnection(conn) => with_spans!(conn.$method($stmt)),
            #[cfg(feature = "rusqlite")]
            RusqliteSharedConnection(conn) => with_spans!(async move { conn.$method($stmt) }),
            #[cfg(feature = "mock")]
            MockDatabaseConnection(conn) => with_spans!(async move { conn.$method($stmt) }),
            #[cfg(feature = "proxy")]
            ProxyDatabaseConnection(conn) => with_spans!(conn.$method($stmt)),
            Disconnected => {
                #[cfg(not(feature = "sync"))]
                {
                    lazy(move |_| {
                        attach_span(make_span($db), || async { Err(conn_err("Disconnected")) })
                    })
                    .flatten()
                    .boxed()
                }
                #[cfg(feature = "sync")]
                Err(conn_err("Disconnected"))
            }
        }
    }};
}

#[cfg(not(feature = "sync"))]
fn execute_unprepared_with_spans<'a, F>(
    db: &'a DatabaseConnection,
    sql: &'a str,
    execute: impl FnOnce(&'a str) -> F + Send + 'a,
) -> BoxFuture<'a, Result<ExecResult, DbErr>>
where
    F: Future<Output = Result<ExecResult, DbErr>> + Send + 'a,
{
    Box::pin(
        lazy(move |_| {
            let span = tracing::trace_span!("execute_unprepared", self = ?db);
            attach_span(span, move || async move {
                with_db_span!(
                    "sea_orm.execute_unprepared",
                    db.get_database_backend(),
                    sql,
                    record_stmt = false,
                    execute(sql)
                )
            })
        })
        .flatten(),
    )
}

#[async_trait::async_trait]
impl ConnectionTrait for DatabaseConnection {
    fn get_database_backend(&self) -> DbBackend {
        self.get_database_backend()
    }

    #[cfg(not(feature = "sync"))]
    fn execute_raw<'life0, 'async_trait>(
        &'life0 self,
        stmt: Statement,
    ) -> BoxFuture<'async_trait, Result<ExecResult, DbErr>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        dispatch_statement_with_spans!(self, stmt, execute, "execute_raw", "sea_orm.execute")
    }

    #[cfg(feature = "sync")]
    #[instrument(level = "trace", skip(stmt))]
    async fn execute_raw(&self, stmt: Statement) -> Result<ExecResult, DbErr> {
        dispatch_statement_with_spans!(self, stmt, execute, "execute_raw", "sea_orm.execute")
    }

    #[cfg(not(feature = "sync"))]
    fn execute_unprepared<'life0, 'life1, 'async_trait>(
        &'life0 self,
        sql: &'life1 str,
    ) -> BoxFuture<'async_trait, Result<ExecResult, DbErr>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        match &self.inner {
            #[cfg(feature = "sqlx-mysql")]
            DatabaseConnectionType::SqlxMySqlPoolConnection(conn) => {
                execute_unprepared_with_spans(self, sql, |sql| conn.execute_unprepared(sql))
            }
            #[cfg(feature = "sqlx-postgres")]
            DatabaseConnectionType::SqlxPostgresPoolConnection(conn) => {
                execute_unprepared_with_spans(self, sql, |sql| conn.execute_unprepared(sql))
            }
            #[cfg(feature = "sqlx-sqlite")]
            DatabaseConnectionType::SqlxSqlitePoolConnection(conn) => {
                execute_unprepared_with_spans(self, sql, |sql| conn.execute_unprepared(sql))
            }
            #[cfg(feature = "rusqlite")]
            DatabaseConnectionType::RusqliteSharedConnection(conn) => {
                execute_unprepared_with_spans(self, sql, move |sql| async move {
                    conn.execute_unprepared(sql)
                })
            }
            #[cfg(feature = "mock")]
            DatabaseConnectionType::MockDatabaseConnection(conn) => {
                execute_unprepared_with_spans(self, sql, move |sql| async move {
                    let db_backend = conn.get_database_backend();
                    let stmt = Statement::from_string(db_backend, sql);
                    conn.execute(stmt)
                })
            }
            #[cfg(feature = "proxy")]
            DatabaseConnectionType::ProxyDatabaseConnection(conn) => {
                execute_unprepared_with_spans(self, sql, move |sql| async move {
                    let db_backend = conn.get_database_backend();
                    let stmt = Statement::from_string(db_backend, sql);
                    conn.execute(stmt).await
                })
            }
            DatabaseConnectionType::Disconnected => Box::pin(
                lazy(move |_| {
                    let span = tracing::trace_span!("execute_unprepared", self = ?self);
                    attach_span(span, || async { Err(conn_err("Disconnected")) })
                })
                .flatten(),
            ),
        }
    }

    #[cfg(feature = "sync")]
    #[instrument(level = "trace", skip(sql))]
    async fn execute_unprepared(&self, sql: &str) -> Result<ExecResult, DbErr> {
        macro_rules! execute {
            ($task:expr) => {
                with_db_span!(
                    "sea_orm.execute_unprepared",
                    self.get_database_backend(),
                    sql,
                    record_stmt = false,
                    async { $task }
                )
            };
        }

        match &self.inner {
            #[cfg(feature = "sqlx-mysql")]
            DatabaseConnectionType::SqlxMySqlPoolConnection(conn) => {
                execute!(conn.execute_unprepared(sql).await)
            }
            #[cfg(feature = "sqlx-postgres")]
            DatabaseConnectionType::SqlxPostgresPoolConnection(conn) => {
                execute!(conn.execute_unprepared(sql).await)
            }
            #[cfg(feature = "sqlx-sqlite")]
            DatabaseConnectionType::SqlxSqlitePoolConnection(conn) => {
                execute!(conn.execute_unprepared(sql).await)
            }
            #[cfg(feature = "rusqlite")]
            DatabaseConnectionType::RusqliteSharedConnection(conn) => {
                execute!(conn.execute_unprepared(sql))
            }
            #[cfg(feature = "mock")]
            DatabaseConnectionType::MockDatabaseConnection(conn) => execute!({
                let db_backend = conn.get_database_backend();
                let stmt = Statement::from_string(db_backend, sql);
                conn.execute(stmt)
            }),
            #[cfg(feature = "proxy")]
            DatabaseConnectionType::ProxyDatabaseConnection(conn) => execute!({
                let db_backend = conn.get_database_backend();
                let stmt = Statement::from_string(db_backend, sql);
                conn.execute(stmt).await
            }),
            DatabaseConnectionType::Disconnected => Err(conn_err("Disconnected")),
        }
    }

    #[cfg(not(feature = "sync"))]
    fn query_one_raw<'life0, 'async_trait>(
        &'life0 self,
        stmt: Statement,
    ) -> BoxFuture<'async_trait, Result<Option<QueryResult>, DbErr>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        dispatch_statement_with_spans!(self, stmt, query_one, "query_one_raw", "sea_orm.query_one")
    }

    #[cfg(feature = "sync")]
    #[instrument(level = "trace", skip(stmt))]
    async fn query_one_raw(&self, stmt: Statement) -> Result<Option<QueryResult>, DbErr> {
        dispatch_statement_with_spans!(self, stmt, query_one, "query_one_raw", "sea_orm.query_one")
    }

    #[cfg(not(feature = "sync"))]
    fn query_all_raw<'life0, 'async_trait>(
        &'life0 self,
        stmt: Statement,
    ) -> BoxFuture<'async_trait, Result<Vec<QueryResult>, DbErr>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        dispatch_statement_with_spans!(self, stmt, query_all, "query_all_raw", "sea_orm.query_all")
    }

    #[cfg(feature = "sync")]
    #[instrument(level = "trace", skip(stmt))]
    async fn query_all_raw(&self, stmt: Statement) -> Result<Vec<QueryResult>, DbErr> {
        dispatch_statement_with_spans!(self, stmt, query_all, "query_all_raw", "sea_orm.query_all")
    }

    #[cfg(feature = "mock")]
    fn is_mock_connection(&self) -> bool {
        matches!(
            self,
            DatabaseConnection {
                inner: DatabaseConnectionType::MockDatabaseConnection(_),
                ..
            }
        )
    }

    #[cfg(not(feature = "sync"))]
    fn query_stream_raw(
        &self,
        stmt: Statement,
    ) -> impl Stream<Item = Result<QueryResult, DbErr>> + Send {
        lazy(move |_| self.row_stream(stmt)).flatten_stream()
    }

    #[cfg(not(feature = "sync"))]
    fn query_stream<'a, Q>(
        &'a self,
        stmt: Q,
        persistent: bool,
    ) -> impl Stream<Item = Result<QueryResult, DbErr>> + Send + use<'a, Q>
    where
        Q: Borrow<SelectStatement> + Send,
    {
        self.query_stream_raw(self.build(stmt.borrow()).persistent(persistent))
    }
}

#[async_trait::async_trait]
#[cfg(feature = "stream")]
impl StreamTrait for DatabaseConnection {
    type Stream<'a> = crate::QueryStream;

    fn get_database_backend(&self) -> DbBackend {
        self.get_database_backend()
    }

    #[cfg_attr(feature = "sync", instrument(level = "trace", skip(stmt)))]
    fn stream_raw<'a>(
        &'a self,
        stmt: Statement,
    ) -> Pin<Box<dyn Future<Output = Result<Self::Stream<'a>, DbErr>> + 'a + Send>> {
        #[cfg(not(feature = "sync"))]
        let make_span = move || tracing::trace_span!("stream_raw", self = ?self);

        #[cfg(not(feature = "sync"))]
        macro_rules! stream {
            (future $future:expr) => {
                Box::pin(lazy(move |_| attach_span(make_span(), move || $future)).flatten())
            };
            (result $result:expr) => {
                stream!(future async move { $result })
            };
        }

        #[cfg(feature = "sync")]
        macro_rules! stream {
            (future $future:expr) => {
                $future.await
            };
            (result $result:expr) => {
                $result
            };
        }

        match &self.inner {
            #[cfg(feature = "sqlx-mysql")]
            DatabaseConnectionType::SqlxMySqlPoolConnection(conn) => {
                stream!(future conn.stream(stmt))
            }
            #[cfg(feature = "sqlx-postgres")]
            DatabaseConnectionType::SqlxPostgresPoolConnection(conn) => {
                stream!(future conn.stream(stmt))
            }
            #[cfg(feature = "sqlx-sqlite")]
            DatabaseConnectionType::SqlxSqlitePoolConnection(conn) => {
                stream!(future conn.stream(stmt))
            }
            #[cfg(feature = "rusqlite")]
            DatabaseConnectionType::RusqliteSharedConnection(conn) => {
                stream!(result conn.stream(stmt))
            }
            #[cfg(feature = "mock")]
            DatabaseConnectionType::MockDatabaseConnection(conn) => {
                stream!(result Ok(crate::QueryStream::from((Arc::clone(conn), stmt, None))))
            }
            #[cfg(feature = "proxy")]
            DatabaseConnectionType::ProxyDatabaseConnection(conn) => {
                stream!(result Ok(crate::QueryStream::from((Arc::clone(conn), stmt, None))))
            }
            DatabaseConnectionType::Disconnected => stream!(result Err(conn_err("Disconnected"))),
        }
    }
}

#[cfg(not(feature = "sync"))]
fn begin_with_trace<'a>(
    db: &'a DatabaseConnection,
    options: TransactionOptions,
    make_span: impl FnOnce() -> tracing::Span + Send + 'a,
) -> BoxFuture<'a, Result<DatabaseTransaction, DbErr>> {
    macro_rules! traced {
        ($task:expr) => {
            Box::pin(lazy(move |_| attach_span(make_span(), move || $task)).flatten())
        };
    }

    let TransactionOptions {
        isolation_level: _isolation_level,
        access_mode: _access_mode,
        sqlite_transaction_mode: _sqlite_transaction_mode,
    } = options;
    match &db.inner {
        #[cfg(feature = "sqlx-mysql")]
        DatabaseConnectionType::SqlxMySqlPoolConnection(conn) => {
            traced!(conn.begin(_isolation_level, _access_mode))
        }
        #[cfg(feature = "sqlx-postgres")]
        DatabaseConnectionType::SqlxPostgresPoolConnection(conn) => {
            traced!(conn.begin(_isolation_level, _access_mode))
        }
        #[cfg(feature = "sqlx-sqlite")]
        DatabaseConnectionType::SqlxSqlitePoolConnection(conn) => {
            traced!(conn.begin(_isolation_level, _access_mode, _sqlite_transaction_mode))
        }
        #[cfg(feature = "rusqlite")]
        DatabaseConnectionType::RusqliteSharedConnection(conn) => {
            traced!(
                async move { conn.begin(_isolation_level, _access_mode, _sqlite_transaction_mode) }
            )
        }
        // The mock and proxy constructors must run inside the trace span.
        #[cfg(feature = "mock")]
        DatabaseConnectionType::MockDatabaseConnection(conn) => {
            traced!(lazy(move |_| DatabaseTransaction::new_mock(Arc::clone(conn), None)).flatten())
        }
        #[cfg(feature = "proxy")]
        DatabaseConnectionType::ProxyDatabaseConnection(conn) => {
            traced!(lazy(move |_| DatabaseTransaction::new_proxy(Arc::clone(conn), None)).flatten())
        }
        DatabaseConnectionType::Disconnected => {
            traced!(async move { Err(conn_err("Disconnected")) })
        }
    }
}

#[cfg(feature = "sync")]
async fn begin_sync(
    db: &DatabaseConnection,
    options: TransactionOptions,
) -> Result<DatabaseTransaction, DbErr> {
    let TransactionOptions {
        isolation_level: _isolation_level,
        access_mode: _access_mode,
        sqlite_transaction_mode: _sqlite_transaction_mode,
    } = options;
    match &db.inner {
        #[cfg(feature = "sqlx-mysql")]
        DatabaseConnectionType::SqlxMySqlPoolConnection(conn) => {
            conn.begin(_isolation_level, _access_mode).await
        }
        #[cfg(feature = "sqlx-postgres")]
        DatabaseConnectionType::SqlxPostgresPoolConnection(conn) => {
            conn.begin(_isolation_level, _access_mode).await
        }
        #[cfg(feature = "sqlx-sqlite")]
        DatabaseConnectionType::SqlxSqlitePoolConnection(conn) => {
            conn.begin(_isolation_level, _access_mode, _sqlite_transaction_mode)
                .await
        }
        #[cfg(feature = "rusqlite")]
        DatabaseConnectionType::RusqliteSharedConnection(conn) => {
            conn.begin(_isolation_level, _access_mode, _sqlite_transaction_mode)
        }
        #[cfg(feature = "mock")]
        DatabaseConnectionType::MockDatabaseConnection(conn) => {
            DatabaseTransaction::new_mock(Arc::clone(conn), None).await
        }
        #[cfg(feature = "proxy")]
        DatabaseConnectionType::ProxyDatabaseConnection(conn) => {
            DatabaseTransaction::new_proxy(Arc::clone(conn), None).await
        }
        DatabaseConnectionType::Disconnected => Err(conn_err("Disconnected")),
    }
}

#[cfg(not(feature = "sync"))]
fn transaction_with_trace<'a, F, T, E>(
    db: &'a DatabaseConnection,
    callback: F,
    _isolation_level: Option<IsolationLevel>,
    _access_mode: Option<AccessMode>,
    make_span: impl FnOnce() -> tracing::Span + Send + 'a,
) -> BoxFuture<'a, Result<T, TransactionError<E>>>
where
    F: for<'b> FnOnce(&'b DatabaseTransaction) -> BoxFuture<'b, Result<T, E>> + Send + 'a,
    T: Send + 'a,
    E: std::fmt::Display + std::fmt::Debug + Send + 'a,
{
    macro_rules! run {
        (future $future:expr) => {
            Box::pin(lazy(move |_| attach_span(make_span(), move || $future)).flatten())
        };
        (deferred $result:expr) => {
            run!(future async move { $result })
        };
    }

    match &db.inner {
        #[cfg(feature = "sqlx-mysql")]
        DatabaseConnectionType::SqlxMySqlPoolConnection(conn) => {
            run!(future conn.transaction(callback, _isolation_level, _access_mode))
        }
        #[cfg(feature = "sqlx-postgres")]
        DatabaseConnectionType::SqlxPostgresPoolConnection(conn) => {
            run!(future conn.transaction(callback, _isolation_level, _access_mode))
        }
        #[cfg(feature = "sqlx-sqlite")]
        DatabaseConnectionType::SqlxSqlitePoolConnection(conn) => {
            run!(future conn.transaction(callback, _isolation_level, _access_mode))
        }
        #[cfg(feature = "rusqlite")]
        DatabaseConnectionType::RusqliteSharedConnection(conn) => {
            run!(deferred conn.transaction(callback, _isolation_level, _access_mode))
        }
        #[cfg(feature = "mock")]
        DatabaseConnectionType::MockDatabaseConnection(conn) => run!(deferred {
            let transaction = DatabaseTransaction::new_mock(Arc::clone(conn), None)
                .await
                .map_err(TransactionError::Connection)?;
            transaction.run(callback).await
        }),
        #[cfg(feature = "proxy")]
        DatabaseConnectionType::ProxyDatabaseConnection(conn) => run!(deferred {
            let transaction = DatabaseTransaction::new_proxy(conn.clone(), None)
                .await
                .map_err(TransactionError::Connection)?;
            transaction.run(callback).await
        }),
        DatabaseConnectionType::Disconnected => run!(deferred {
            let _callback = callback;
            Err(conn_err("Disconnected").into())
        }),
    }
}

#[cfg(feature = "sync")]
fn transaction_sync<F, T, E>(
    db: &DatabaseConnection,
    _callback: F,
    _isolation_level: Option<IsolationLevel>,
    _access_mode: Option<AccessMode>,
) -> Result<T, TransactionError<E>>
where
    F: for<'c> FnOnce(&'c DatabaseTransaction) -> Result<T, E>,
    E: std::fmt::Display + std::fmt::Debug,
{
    match &db.inner {
        #[cfg(feature = "sqlx-mysql")]
        DatabaseConnectionType::SqlxMySqlPoolConnection(conn) => {
            conn.transaction(_callback, _isolation_level, _access_mode)
        }
        #[cfg(feature = "sqlx-postgres")]
        DatabaseConnectionType::SqlxPostgresPoolConnection(conn) => {
            conn.transaction(_callback, _isolation_level, _access_mode)
        }
        #[cfg(feature = "sqlx-sqlite")]
        DatabaseConnectionType::SqlxSqlitePoolConnection(conn) => {
            conn.transaction(_callback, _isolation_level, _access_mode)
        }
        #[cfg(feature = "rusqlite")]
        DatabaseConnectionType::RusqliteSharedConnection(conn) => {
            conn.transaction(_callback, _isolation_level, _access_mode)
        }
        #[cfg(feature = "mock")]
        DatabaseConnectionType::MockDatabaseConnection(conn) => {
            let transaction = DatabaseTransaction::new_mock(Arc::clone(conn), None)
                .map_err(TransactionError::Connection)?;
            transaction.run(_callback)
        }
        #[cfg(feature = "proxy")]
        DatabaseConnectionType::ProxyDatabaseConnection(conn) => {
            let transaction = DatabaseTransaction::new_proxy(conn.clone(), None)
                .map_err(TransactionError::Connection)?;
            transaction.run(_callback)
        }
        DatabaseConnectionType::Disconnected => Err(conn_err("Disconnected").into()),
    }
}

#[async_trait::async_trait]
impl TransactionTrait for DatabaseConnection {
    type Transaction = DatabaseTransaction;

    #[cfg(not(feature = "sync"))]
    fn begin<'life0, 'async_trait>(
        &'life0 self,
    ) -> BoxFuture<'async_trait, Result<DatabaseTransaction, DbErr>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        begin_with_trace(
            self,
            TransactionOptions::default(),
            move || tracing::trace_span!("begin", self = ?self),
        )
    }

    #[cfg(feature = "sync")]
    #[instrument(level = "trace")]
    async fn begin(&self) -> Result<DatabaseTransaction, DbErr> {
        begin_sync(self, TransactionOptions::default()).await
    }

    #[cfg(not(feature = "sync"))]
    fn begin_with_config<'life0, 'async_trait>(
        &'life0 self,
        isolation_level: Option<IsolationLevel>,
        access_mode: Option<AccessMode>,
    ) -> BoxFuture<'async_trait, Result<DatabaseTransaction, DbErr>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        let options = TransactionOptions {
            isolation_level,
            access_mode,
            sqlite_transaction_mode: None,
        };
        begin_with_trace(self, options, move || {
            tracing::trace_span!(
                "begin_with_config",
                self = ?self,
                _isolation_level = ?isolation_level,
                _access_mode = ?access_mode,
            )
        })
    }

    #[cfg(feature = "sync")]
    #[instrument(level = "trace")]
    async fn begin_with_config(
        &self,
        _isolation_level: Option<IsolationLevel>,
        _access_mode: Option<AccessMode>,
    ) -> Result<DatabaseTransaction, DbErr> {
        let options = TransactionOptions {
            isolation_level: _isolation_level,
            access_mode: _access_mode,
            sqlite_transaction_mode: None,
        };
        begin_sync(self, options).await
    }

    #[cfg(not(feature = "sync"))]
    fn begin_with_options<'life0, 'async_trait>(
        &'life0 self,
        options: TransactionOptions,
    ) -> BoxFuture<'async_trait, Result<DatabaseTransaction, DbErr>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        begin_with_trace(
            self,
            options,
            move || tracing::trace_span!("begin_with_options", self = ?self, __arg1 = ?options),
        )
    }

    #[cfg(feature = "sync")]
    #[instrument(level = "trace")]
    async fn begin_with_options(
        &self,
        TransactionOptions {
            isolation_level: _isolation_level,
            access_mode: _access_mode,
            sqlite_transaction_mode: _sqlite_transaction_mode,
        }: TransactionOptions,
    ) -> Result<DatabaseTransaction, DbErr> {
        let options = TransactionOptions {
            isolation_level: _isolation_level,
            access_mode: _access_mode,
            sqlite_transaction_mode: _sqlite_transaction_mode,
        };
        begin_sync(self, options).await
    }

    #[cfg(not(feature = "sync"))]
    fn transaction<'life0, 'async_trait, F, T, E>(
        &'life0 self,
        callback: F,
    ) -> BoxFuture<'async_trait, Result<T, TransactionError<E>>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
        F: for<'c> FnOnce(
                &'c DatabaseTransaction,
            ) -> Pin<Box<dyn Future<Output = Result<T, E>> + Send + 'c>>
            + Send
            + 'async_trait,
        T: Send + 'async_trait,
        E: std::fmt::Display + std::fmt::Debug + Send + 'async_trait,
    {
        transaction_with_trace(
            self,
            callback,
            None,
            None,
            move || tracing::trace_span!("transaction", self = ?self),
        )
    }

    /// Execute the function inside a transaction.
    /// If the function returns an error, the transaction will be rolled back. If it does not return an error, the transaction will be committed.
    #[cfg(feature = "sync")]
    #[instrument(level = "trace", skip(_callback))]
    fn transaction<F, T, E>(&self, _callback: F) -> Result<T, TransactionError<E>>
    where
        F: for<'c> FnOnce(&'c DatabaseTransaction) -> Result<T, E>,
        E: std::fmt::Display + std::fmt::Debug,
    {
        transaction_sync(self, _callback, None, None)
    }

    #[cfg(not(feature = "sync"))]
    fn transaction_with_config<'life0, 'async_trait, F, T, E>(
        &'life0 self,
        callback: F,
        isolation_level: Option<IsolationLevel>,
        access_mode: Option<AccessMode>,
    ) -> BoxFuture<'async_trait, Result<T, TransactionError<E>>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
        F: for<'c> FnOnce(
                &'c DatabaseTransaction,
            ) -> Pin<Box<dyn Future<Output = Result<T, E>> + Send + 'c>>
            + Send
            + 'async_trait,
        T: Send + 'async_trait,
        E: std::fmt::Display + std::fmt::Debug + Send + 'async_trait,
    {
        transaction_with_trace(self, callback, isolation_level, access_mode, move || {
            tracing::trace_span!(
                "transaction_with_config",
                self = ?self,
                _isolation_level = ?isolation_level,
                _access_mode = ?access_mode,
            )
        })
    }

    /// Execute the function inside a transaction.
    /// If the function returns an error, the transaction will be rolled back. If it does not return an error, the transaction will be committed.
    #[cfg(feature = "sync")]
    #[instrument(level = "trace", skip(_callback))]
    fn transaction_with_config<F, T, E>(
        &self,
        _callback: F,
        _isolation_level: Option<IsolationLevel>,
        _access_mode: Option<AccessMode>,
    ) -> Result<T, TransactionError<E>>
    where
        F: for<'c> FnOnce(&'c DatabaseTransaction) -> Result<T, E>,
        E: std::fmt::Display + std::fmt::Debug,
    {
        transaction_sync(self, _callback, _isolation_level, _access_mode)
    }
}

#[cfg(feature = "mock")]
impl DatabaseConnection {
    /// Generate a database connection for testing the Mock database
    ///
    /// # Panics
    ///
    /// Panics if [DbConn] is not a mock connection.
    pub fn as_mock_connection(&self) -> &crate::MockDatabaseConnection {
        match &self.inner {
            DatabaseConnectionType::MockDatabaseConnection(mock_conn) => mock_conn,
            _ => panic!("Not mock connection"),
        }
    }

    /// Get the transaction log as a collection Vec<[crate::Transaction]>
    ///
    /// # Panics
    ///
    /// Panics if the mocker mutex is being held by another thread.
    pub fn into_transaction_log(self) -> Vec<crate::Transaction> {
        let mut mocker = self
            .as_mock_connection()
            .get_mocker_mutex()
            .lock()
            .expect("Fail to acquire mocker");
        mocker.drain_transaction_log()
    }
}

#[cfg(feature = "proxy")]
impl DatabaseConnection {
    /// Generate a database connection for testing the Proxy database
    ///
    /// # Panics
    ///
    /// Panics if [DbConn] is not a proxy connection.
    pub fn as_proxy_connection(&self) -> &crate::ProxyDatabaseConnection {
        match &self.inner {
            DatabaseConnectionType::ProxyDatabaseConnection(proxy_conn) => proxy_conn,
            _ => panic!("Not proxy connection"),
        }
    }
}

#[cfg(feature = "rbac")]
impl DatabaseConnection {
    /// Load RBAC data from the same database as this connection and setup RBAC engine.
    /// If the RBAC engine already exists, it will be replaced.
    pub async fn load_rbac(&self) -> Result<(), DbErr> {
        self.load_rbac_from(self).await
    }

    /// Load RBAC data from the given database connection and setup RBAC engine.
    /// This could be from another database.
    pub async fn load_rbac_from(&self, db: &DbConn) -> Result<(), DbErr> {
        let engine = crate::rbac::RbacEngine::load_from(db).await?;
        self.rbac.replace(engine);
        Ok(())
    }

    /// Replace the internal RBAC engine.
    pub fn replace_rbac(&self, engine: crate::rbac::RbacEngine) {
        self.rbac.replace(engine);
    }

    /// Create a restricted connection with access control specific for the user.
    pub fn restricted_for(
        &self,
        user_id: crate::rbac::RbacUserId,
    ) -> Result<crate::RestrictedConnection, DbErr> {
        if self.rbac.is_some() {
            Ok(crate::RestrictedConnection {
                user_id,
                conn: self.clone(),
            })
        } else {
            Err(DbErr::RbacError("engine not set up".into()))
        }
    }
}

impl DatabaseConnection {
    /// Execute the function inside a transaction.
    /// If the function returns an error, the transaction will be rolled back.
    /// Otherwise, the transaction will be committed.
    #[instrument(level = "trace", skip(callback))]
    pub async fn transaction_async<F, T, E>(&self, callback: F) -> Result<T, TransactionError<E>>
    where
        F: for<'c> AsyncFnOnce(&'c DatabaseTransaction) -> Result<T, E> + Send,
        T: Send,
        E: std::fmt::Display + std::fmt::Debug + Send,
    {
        let transaction = self.begin().await.map_err(TransactionError::Connection)?;
        run_async_transaction_callback(transaction, callback).await
    }

    /// Execute the function inside a transaction with isolation level and/or access mode.
    /// If the function returns an error, the transaction will be rolled back.
    /// Otherwise, the transaction will be committed.
    #[instrument(level = "trace", skip(callback))]
    pub async fn transaction_with_config_async<F, T, E>(
        &self,
        callback: F,
        isolation_level: Option<IsolationLevel>,
        access_mode: Option<AccessMode>,
    ) -> Result<T, TransactionError<E>>
    where
        F: for<'c> AsyncFnOnce(&'c DatabaseTransaction) -> Result<T, E> + Send,
        T: Send,
        E: std::fmt::Display + std::fmt::Debug + Send,
    {
        let transaction = self
            .begin_with_config(isolation_level, access_mode)
            .await
            .map_err(TransactionError::Connection)?;
        run_async_transaction_callback(transaction, callback).await
    }

    #[cfg(not(feature = "sync"))]
    pub(super) fn row_stream(
        &self,
        stmt: Statement,
    ) -> impl Stream<Item = Result<QueryResult, DbErr>> + Send + '_ {
        use futures_util::future::Either;
        use futures_util::{TryFutureExt, stream};

        #[cfg(any(
            feature = "sqlx-mysql",
            feature = "sqlx-postgres",
            feature = "sqlx-sqlite"
        ))]
        fn pool_rows<S>(
            _db: &DatabaseConnection,
            stmt: Statement,
            query_stream: impl FnOnce(Statement) -> S,
        ) -> BoxStream<'static, Result<QueryResult, DbErr>>
        where
            S: Stream<Item = Result<QueryResult, DbErr>> + Send + 'static,
        {
            #[cfg(feature = "tracing-spans")]
            {
                let span = _db.query_all_span(&stmt);
                super::trace_rows(query_stream(stmt), span)
            }
            #[cfg(not(feature = "tracing-spans"))]
            {
                Box::pin(query_stream(stmt))
            }
        }

        match &self.inner {
            #[cfg(feature = "sqlx-mysql")]
            DatabaseConnectionType::SqlxMySqlPoolConnection(conn) => {
                Either::Left(pool_rows(self, stmt, |stmt| conn.query_stream(stmt)))
            }
            #[cfg(feature = "sqlx-postgres")]
            DatabaseConnectionType::SqlxPostgresPoolConnection(conn) => {
                Either::Left(pool_rows(self, stmt, |stmt| conn.query_stream(stmt)))
            }
            #[cfg(feature = "sqlx-sqlite")]
            DatabaseConnectionType::SqlxSqlitePoolConnection(conn) => {
                Either::Left(pool_rows(self, stmt, |stmt| conn.query_stream(stmt)))
            }
            _ => Either::<BoxStream<'_, Result<QueryResult, DbErr>>, _>::Right(
                self.query_all_raw(stmt)
                    .map_ok(|rows| stream::iter(rows.into_iter().map(Ok)))
                    .try_flatten_stream(),
            ),
        }
    }

    #[cfg(all(
        feature = "tracing-spans",
        not(feature = "sync"),
        any(
            feature = "sqlx-mysql",
            feature = "sqlx-postgres",
            feature = "sqlx-sqlite"
        )
    ))]
    fn query_all_span(&self, stmt: &Statement) -> tracing::Span {
        let span = super::tracing_spans::db_span!(
            "sea_orm.query_all",
            self.get_database_backend(),
            stmt.sql.as_str()
        );
        if self.get_record_stmt_in_spans() {
            span.record("db.statement", stmt.sql.as_str());
        }
        span
    }

    #[cfg(feature = "tracing-spans")]
    pub(crate) fn get_record_stmt_in_spans(&self) -> bool {
        match &self.inner {
            #[cfg(feature = "sqlx-mysql")]
            DatabaseConnectionType::SqlxMySqlPoolConnection(conn) => conn.record_stmt_in_spans,
            #[cfg(feature = "sqlx-postgres")]
            DatabaseConnectionType::SqlxPostgresPoolConnection(conn) => conn.record_stmt_in_spans,
            #[cfg(feature = "sqlx-sqlite")]
            DatabaseConnectionType::SqlxSqlitePoolConnection(conn) => conn.record_stmt_in_spans,
            #[cfg(feature = "rusqlite")]
            DatabaseConnectionType::RusqliteSharedConnection(conn) => conn.record_stmt_in_spans,
            DatabaseConnectionType::Disconnected => true,
            #[cfg(feature = "mock")]
            DatabaseConnectionType::MockDatabaseConnection(_) => true,
            #[cfg(feature = "proxy")]
            DatabaseConnectionType::ProxyDatabaseConnection(_) => true,
        }
    }

    /// Get the database backend for this connection
    ///
    /// # Panics
    ///
    /// Panics if [DatabaseConnection] is `Disconnected`.
    pub fn get_database_backend(&self) -> DbBackend {
        match &self.inner {
            #[cfg(feature = "sqlx-mysql")]
            DatabaseConnectionType::SqlxMySqlPoolConnection(_) => DbBackend::MySql,
            #[cfg(feature = "sqlx-postgres")]
            DatabaseConnectionType::SqlxPostgresPoolConnection(_) => DbBackend::Postgres,
            #[cfg(feature = "sqlx-sqlite")]
            DatabaseConnectionType::SqlxSqlitePoolConnection(_) => DbBackend::Sqlite,
            #[cfg(feature = "rusqlite")]
            DatabaseConnectionType::RusqliteSharedConnection(_) => DbBackend::Sqlite,
            #[cfg(feature = "mock")]
            DatabaseConnectionType::MockDatabaseConnection(conn) => conn.get_database_backend(),
            #[cfg(feature = "proxy")]
            DatabaseConnectionType::ProxyDatabaseConnection(conn) => conn.get_database_backend(),
            DatabaseConnectionType::Disconnected => panic!("Disconnected"),
        }
    }

    /// Creates a [`SchemaBuilder`] for this backend
    pub fn get_schema_builder(&self) -> SchemaBuilder {
        Schema::new(self.get_database_backend()).builder()
    }

    #[cfg(feature = "entity-registry")]
    #[cfg_attr(docsrs, doc(cfg(feature = "entity-registry")))]
    /// Builds a schema for all the entites in the given module
    pub fn get_schema_registry(&self, prefix: &str) -> SchemaBuilder {
        let schema = Schema::new(self.get_database_backend());
        crate::EntityRegistry::build_schema(schema, prefix)
    }

    /// Sets a callback to metric this connection
    pub fn set_metric_callback<F>(&mut self, _callback: F)
    where
        F: Fn(&crate::metric::Info<'_>) + Send + Sync + 'static,
    {
        match &mut self.inner {
            #[cfg(feature = "sqlx-mysql")]
            DatabaseConnectionType::SqlxMySqlPoolConnection(conn) => {
                conn.set_metric_callback(_callback)
            }
            #[cfg(feature = "sqlx-postgres")]
            DatabaseConnectionType::SqlxPostgresPoolConnection(conn) => {
                conn.set_metric_callback(_callback)
            }
            #[cfg(feature = "sqlx-sqlite")]
            DatabaseConnectionType::SqlxSqlitePoolConnection(conn) => {
                conn.set_metric_callback(_callback)
            }
            #[cfg(feature = "rusqlite")]
            DatabaseConnectionType::RusqliteSharedConnection(conn) => {
                conn.set_metric_callback(_callback)
            }
            _ => {}
        }
    }

    /// Checks if a connection to the database is still valid.
    #[cfg_attr(not(feature = "sync"), allow(clippy::large_futures))]
    pub async fn ping(&self) -> Result<(), DbErr> {
        match &self.inner {
            #[cfg(feature = "sqlx-mysql")]
            DatabaseConnectionType::SqlxMySqlPoolConnection(conn) => conn.ping().await,
            #[cfg(feature = "sqlx-postgres")]
            DatabaseConnectionType::SqlxPostgresPoolConnection(conn) => conn.ping().await,
            #[cfg(feature = "sqlx-sqlite")]
            DatabaseConnectionType::SqlxSqlitePoolConnection(conn) => conn.ping().await,
            #[cfg(feature = "rusqlite")]
            DatabaseConnectionType::RusqliteSharedConnection(conn) => conn.ping(),
            #[cfg(feature = "mock")]
            DatabaseConnectionType::MockDatabaseConnection(conn) => conn.ping(),
            #[cfg(feature = "proxy")]
            DatabaseConnectionType::ProxyDatabaseConnection(conn) => conn.ping().await,
            DatabaseConnectionType::Disconnected => Err(conn_err("Disconnected")),
        }
    }

    /// Explicitly close the database connection.
    /// See [`Self::close_by_ref`] for usage with references.
    pub async fn close(self) -> Result<(), DbErr> {
        self.close_by_ref().await
    }

    /// Explicitly close the database connection
    pub async fn close_by_ref(&self) -> Result<(), DbErr> {
        match &self.inner {
            #[cfg(feature = "sqlx-mysql")]
            DatabaseConnectionType::SqlxMySqlPoolConnection(conn) => conn.close_by_ref().await,
            #[cfg(feature = "sqlx-postgres")]
            DatabaseConnectionType::SqlxPostgresPoolConnection(conn) => conn.close_by_ref().await,
            #[cfg(feature = "sqlx-sqlite")]
            DatabaseConnectionType::SqlxSqlitePoolConnection(conn) => conn.close_by_ref().await,
            #[cfg(feature = "rusqlite")]
            DatabaseConnectionType::RusqliteSharedConnection(conn) => conn.close_by_ref(),
            #[cfg(feature = "mock")]
            DatabaseConnectionType::MockDatabaseConnection(_) => {
                // Nothing to cleanup, we just consume the `DatabaseConnection`
                Ok(())
            }
            #[cfg(feature = "proxy")]
            DatabaseConnectionType::ProxyDatabaseConnection(_) => {
                // Nothing to cleanup, we just consume the `DatabaseConnection`
                Ok(())
            }
            DatabaseConnectionType::Disconnected => Err(conn_err("Disconnected")),
        }
    }
}

impl DatabaseConnection {
    /// Get [sqlx::MySqlPool]
    ///
    /// # Panics
    ///
    /// Panics if [DbConn] is not a MySQL connection.
    #[cfg(feature = "sqlx-mysql")]
    pub fn get_mysql_connection_pool(&self) -> &sqlx::MySqlPool {
        match &self.inner {
            DatabaseConnectionType::SqlxMySqlPoolConnection(conn) => &conn.pool,
            _ => panic!("Not MySQL Connection"),
        }
    }

    /// Get [sqlx::PgPool]
    ///
    /// # Panics
    ///
    /// Panics if [DbConn] is not a Postgres connection.
    #[cfg(feature = "sqlx-postgres")]
    pub fn get_postgres_connection_pool(&self) -> &sqlx::PgPool {
        match &self.inner {
            DatabaseConnectionType::SqlxPostgresPoolConnection(conn) => &conn.pool,
            _ => panic!("Not Postgres Connection"),
        }
    }

    /// Get [sqlx::SqlitePool]
    ///
    /// # Panics
    ///
    /// Panics if [DbConn] is not a SQLite connection.
    #[cfg(feature = "sqlx-sqlite")]
    pub fn get_sqlite_connection_pool(&self) -> &sqlx::SqlitePool {
        match &self.inner {
            DatabaseConnectionType::SqlxSqlitePoolConnection(conn) => &conn.pool,
            _ => panic!("Not SQLite Connection"),
        }
    }
}

impl DbBackend {
    /// Check if the URI is the same as the specified database backend.
    /// Returns true if they match.
    ///
    /// # Panics
    ///
    /// Panics if `base_url` cannot be parsed as `Url`.
    pub fn is_prefix_of(self, base_url: &str) -> bool {
        let base_url_parsed = Url::parse(base_url).expect("Fail to parse database URL");
        match self {
            Self::Postgres => {
                base_url_parsed.scheme() == "postgres" || base_url_parsed.scheme() == "postgresql"
            }
            Self::MySql => base_url_parsed.scheme() == "mysql",
            Self::Sqlite => base_url_parsed.scheme() == "sqlite",
        }
    }

    /// Build an SQL [Statement]
    pub fn build<S>(&self, statement: &S) -> Statement
    where
        S: StatementBuilder,
    {
        statement.build(self)
    }

    /// Check if the database supports `RETURNING` syntax on insert and update
    pub fn support_returning(&self) -> bool {
        match self {
            Self::Postgres => true,
            Self::Sqlite if cfg!(feature = "sqlite-use-returning-for-3_35") => true,
            Self::MySql if cfg!(feature = "mariadb-use-returning") => true,
            _ => false,
        }
    }

    /// A getter for database dependent boolean value
    pub fn boolean_value(&self, boolean: bool) -> sea_query::Value {
        match self {
            Self::MySql | Self::Postgres | Self::Sqlite => boolean.into(),
        }
    }

    /// Get the display string for this enum
    pub fn as_str(&self) -> &'static str {
        match self {
            DatabaseBackend::MySql => "MySql",
            DatabaseBackend::Postgres => "Postgres",
            DatabaseBackend::Sqlite => "Sqlite",
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::DatabaseConnection;

    #[cfg(not(feature = "sync"))]
    #[test]
    fn assert_database_connection_traits() {
        fn assert_send_sync<T: Send + Sync>() {}

        assert_send_sync::<DatabaseConnection>();
    }
}
