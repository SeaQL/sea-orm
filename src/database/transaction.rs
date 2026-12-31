#[cfg(not(feature = "sync"))]
use super::BoxFuture;
use super::tracing_spans::{attach_span, with_db_span};
#[cfg(not(feature = "sync"))]
use futures_util::FutureExt;
#[cfg(not(feature = "sync"))]
use futures_util::Stream;
#[cfg(any(
    feature = "sqlx-mysql",
    feature = "sqlx-postgres",
    feature = "sqlx-sqlite"
))]
use futures_util::TryStreamExt;
#[cfg(not(feature = "sync"))]
use futures_util::future::lazy;
#[cfg(not(feature = "sync"))]
use futures_util::stream::BoxStream;
use std::{future::Future, pin::Pin};
#[cfg(not(feature = "sync"))]
use {sea_query::SelectStatement, std::borrow::Borrow};

use futures_util::lock::Mutex;
#[cfg(feature = "sqlx-mysql")]
use sqlx::mysql::MySqlTransactionManager;
#[cfg(feature = "sqlx-postgres")]
use sqlx::postgres::PgTransactionManager;
#[cfg(feature = "sqlx-sqlite")]
use sqlx::sqlite::SqliteTransactionManager;
#[cfg(feature = "sqlx-dep")]
use sqlx::{AssertSqlSafe, Executor};
#[cfg(feature = "sqlx-dep")]
use sqlx_core::transaction::TransactionManager;
use tracing::instrument;

use crate::{
    AccessMode, ConnectionTrait, DbBackend, DbErr, ExecResult, InnerConnection, IsolationLevel,
    QueryResult, SqliteTransactionMode, Statement, TransactionOptions, TransactionSession,
    TransactionTrait, debug_print, error::*,
};
#[cfg(feature = "sqlx-dep")]
use crate::{driver::collect_exec_results, sqlx_error_to_exec_err, sqlx_error_to_query_err};

#[cfg(feature = "stream")]
use crate::{StreamTrait, TransactionStream};

#[cfg(not(feature = "sync"))]
pub(crate) type TransactionConnection = std::sync::Arc<Mutex<InnerConnection>>;
#[cfg(feature = "sync")]
pub(crate) type TransactionConnection = std::rc::Rc<Mutex<InnerConnection>>;

/// A live database transaction.
///
/// Obtain one with
/// [`TransactionTrait::begin`](crate::TransactionTrait::begin) (manual
/// commit/rollback) or
/// [`TransactionTrait::transaction`](crate::TransactionTrait::transaction)
/// (auto commit on `Ok`, auto rollback on `Err`). Like
/// [`DatabaseConnection`](crate::DatabaseConnection) it implements
/// [`ConnectionTrait`](crate::ConnectionTrait), so SeaORM's query and
/// mutation methods work against it transparently. Calling `begin` on a
/// transaction starts a nested transaction via `SAVEPOINT`.
pub struct DatabaseTransaction {
    conn: TransactionConnection,
    backend: DbBackend,
    open: bool,
    metric_callback: Option<crate::metric::Callback>,
    record_stmt_in_spans: bool,
}

#[instrument(level = "trace", skip(transaction, callback))]
pub(crate) async fn run_async_transaction_callback<Txn, F, T, E>(
    transaction: Txn,
    callback: F,
) -> Result<T, TransactionError<E>>
where
    Txn: TransactionSession + Send + Sync,
    F: for<'b> AsyncFnOnce(&'b Txn) -> Result<T, E> + Send,
    T: Send,
    E: std::fmt::Display + std::fmt::Debug + Send,
{
    let res = callback(&transaction)
        .await
        .map_err(TransactionError::Transaction);
    if res.is_ok() {
        transaction.commit()
    } else {
        transaction.rollback()
    }
    .await
    .map_err(TransactionError::Connection)?;
    res
}

impl std::fmt::Debug for DatabaseTransaction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "DatabaseTransaction")
    }
}

macro_rules! with_transaction_statement_span {
    ($transaction:ident, $stmt:ident, $name:literal, $run:expr) => {{
        async move {
            debug_print!("{}", $stmt);

            with_db_span!(
                $name,
                $transaction.backend,
                $stmt.sql.as_str(),
                record_stmt = $transaction.record_stmt_in_spans,
                $run
            )
        }
    }};
}

impl DatabaseTransaction {
    pub(crate) fn begin(
        conn: TransactionConnection,
        backend: DbBackend,
        metric_callback: Option<crate::metric::Callback>,
        record_stmt_in_spans: bool,
        isolation_level: Option<IsolationLevel>,
        access_mode: Option<AccessMode>,
        sqlite_transaction_mode: Option<SqliteTransactionMode>,
    ) -> impl Future<Output = Result<DatabaseTransaction, DbErr>> {
        let prepare = move || {
            let span = tracing::trace_span!(
                "begin",
                conn = ?conn,
                backend = ?backend,
                record_stmt_in_spans,
                isolation_level = ?isolation_level,
                access_mode = ?access_mode,
                sqlite_transaction_mode = ?sqlite_transaction_mode,
            );
            let run = move || {
                let _isolation_level = isolation_level;
                let _access_mode = access_mode;
                let _sqlite_transaction_mode = sqlite_transaction_mode;

                let res = DatabaseTransaction {
                    conn,
                    backend,
                    open: true,
                    metric_callback,
                    record_stmt_in_spans,
                };

                async move {
                    let conn = &res.conn;
                    let begin_result: Result<(), DbErr> = with_db_span!(
                        "sea_orm.begin",
                        backend,
                        "BEGIN",
                        record_stmt = false,
                        async move {
                            #[cfg(not(feature = "sync"))]
                            let conn = &mut *conn.lock().await;
                            #[cfg(feature = "sync")]
                            let conn = &mut *conn.lock().map_err(|_| DbErr::MutexPoisonError)?;

                            match conn {
                                #[cfg(feature = "sqlx-mysql")]
                                InnerConnection::MySql(c) => {
                                    use crate::driver::sqlx_mysql::set_transaction_config;

                                    // in MySQL SET TRANSACTION operations must be executed before transaction start
                                    set_transaction_config(c, _isolation_level, _access_mode)
                                        .await?;
                                    MySqlTransactionManager::begin(c, None)
                                        .await
                                        .map_err(sqlx_error_to_query_err)
                                }
                                #[cfg(feature = "sqlx-postgres")]
                                InnerConnection::Postgres(c) => {
                                    use crate::driver::sqlx_postgres::begin_transaction;

                                    begin_transaction(c, _isolation_level, _access_mode).await
                                }
                                #[cfg(feature = "sqlx-sqlite")]
                                InnerConnection::Sqlite(c) => {
                                    use crate::driver::sqlx_sqlite::set_transaction_config;
                                    use sqlx_core::sql_str::SqlSafeStr;

                                    set_transaction_config(c, _isolation_level, _access_mode)
                                        .await?;
                                    let depth = SqliteTransactionManager::get_transaction_depth(c);
                                    let statement = if depth == 0 {
                                        _sqlite_transaction_mode.map(|mode| {
                                            AssertSqlSafe(format!(
                                                "BEGIN {}",
                                                mode.sqlite_keyword()
                                            ))
                                            .into_sql_str()
                                        })
                                    } else {
                                        // Nested transaction uses SAVEPOINT; the mode only applies to the top-level BEGIN
                                        None
                                    };
                                    SqliteTransactionManager::begin(c, statement)
                                        .await
                                        .map_err(sqlx_error_to_query_err)
                                }
                                #[cfg(feature = "rusqlite")]
                                InnerConnection::Rusqlite(c) => c.begin(_sqlite_transaction_mode),
                                #[cfg(feature = "mock")]
                                InnerConnection::Mock(c) => {
                                    c.begin();
                                    Ok(())
                                }
                                #[cfg(feature = "proxy")]
                                InnerConnection::Proxy(c) => {
                                    c.begin().await;
                                    Ok(())
                                }
                                #[allow(unreachable_patterns)]
                                _ => Err(conn_err("Disconnected")),
                            }
                        }
                    );

                    begin_result?;
                    Ok(res)
                }
            };
            #[cfg(not(feature = "sync"))]
            {
                use tracing::Instrument;

                run().instrument(span)
            }
            #[cfg(feature = "sync")]
            span.in_scope(run)
        };
        #[cfg(not(feature = "sync"))]
        {
            lazy(move |_| prepare()).flatten()
        }
        #[cfg(feature = "sync")]
        prepare()
    }

    #[cfg(not(feature = "sync"))]
    pub(super) fn rows_from_statement(
        &self,
        stmt: Statement,
    ) -> BoxStream<'_, Result<QueryResult, DbErr>> {
        #[cfg(feature = "sqlx-dep")]
        use super::stream::metric::MetricStream;
        #[cfg(feature = "sqlx-dep")]
        use std::time::Duration;

        #[cfg(feature = "tracing-spans")]
        let span = {
            let span = super::tracing_spans::db_span!(
                "sea_orm.query_all",
                self.backend,
                stmt.sql.as_str()
            );
            if self.record_stmt_in_spans {
                span.record("db.statement", stmt.sql.as_str());
            }
            span
        };

        #[cfg(any(
            feature = "sqlx-mysql",
            feature = "sqlx-postgres",
            feature = "sqlx-sqlite",
            feature = "rusqlite"
        ))]
        let metric_callback = self.metric_callback.clone();
        let rows = async_stream::try_stream! {
            debug_print!("{}", stmt);
            let mut guard = self.conn.lock().await;
            let conn = &mut *guard;
            match conn {
                #[cfg(feature = "sqlx-mysql")]
                InnerConnection::MySql(conn) => {
                    use crate::driver::sqlx_mysql::sqlx_query;

                    let query = sqlx_query(&stmt);
                    let conn = &mut **conn;
                    let stream = query.fetch(conn).map_ok(Into::into).map_err(sqlx_error_to_query_err);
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
                #[cfg(feature = "sqlx-postgres")]
                InnerConnection::Postgres(conn) => {
                    use crate::driver::sqlx_postgres::sqlx_query;

                    let query = sqlx_query(&stmt);
                    let conn = &mut **conn;
                    let stream = query.fetch(conn).map_ok(Into::into).map_err(sqlx_error_to_query_err);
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
                #[cfg(feature = "sqlx-sqlite")]
                InnerConnection::Sqlite(conn) => {
                    use crate::driver::sqlx_sqlite::sqlx_query;

                    let query = sqlx_query(&stmt);
                    let conn = &mut **conn;
                    let stream = query.fetch(conn).map_ok(Into::into).map_err(sqlx_error_to_query_err);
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
                #[cfg(feature = "rusqlite")]
                InnerConnection::Rusqlite(conn) => {
                    for row in conn.query_all(stmt, &metric_callback)? {
                        yield row;
                    }
                }
                #[cfg(feature = "mock")]
                InnerConnection::Mock(conn) => {
                    for row in conn.query_all(stmt)? {
                        yield row;
                    }
                }
                #[cfg(feature = "proxy")]
                InnerConnection::Proxy(conn) => {
                    for row in conn.query_all(stmt).await? {
                        yield row;
                    }
                }
                #[allow(unreachable_patterns)]
                _ => Err::<(), DbErr>(conn_err("Disconnected"))?,
            }
        };
        #[cfg(feature = "tracing-spans")]
        {
            super::trace_rows(rows, span)
        }
        #[cfg(not(feature = "tracing-spans"))]
        {
            Box::pin(rows)
        }
    }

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

    pub(crate) fn commit_impl(self) -> impl Future<Output = Result<(), DbErr>> {
        let commit = |mut transaction: Self| async move {
            let result: Result<(), DbErr> = with_db_span!(
                "sea_orm.commit",
                transaction.backend,
                "COMMIT",
                record_stmt = false,
                async {
                    #[cfg(not(feature = "sync"))]
                    let conn = &mut *transaction.conn.lock().await;
                    #[cfg(feature = "sync")]
                    let conn = &mut *transaction
                        .conn
                        .lock()
                        .map_err(|_| DbErr::MutexPoisonError)?;

                    match conn {
                        #[cfg(feature = "sqlx-mysql")]
                        InnerConnection::MySql(c) => MySqlTransactionManager::commit(c)
                            .await
                            .map_err(sqlx_error_to_query_err),
                        #[cfg(feature = "sqlx-postgres")]
                        InnerConnection::Postgres(c) => PgTransactionManager::commit(c)
                            .await
                            .map_err(sqlx_error_to_query_err),
                        #[cfg(feature = "sqlx-sqlite")]
                        InnerConnection::Sqlite(c) => SqliteTransactionManager::commit(c)
                            .await
                            .map_err(sqlx_error_to_query_err),
                        #[cfg(feature = "rusqlite")]
                        InnerConnection::Rusqlite(c) => c.commit(),
                        #[cfg(feature = "mock")]
                        InnerConnection::Mock(c) => {
                            c.commit();
                            Ok(())
                        }
                        #[cfg(feature = "proxy")]
                        InnerConnection::Proxy(c) => {
                            c.commit().await;
                            Ok(())
                        }
                        #[allow(unreachable_patterns)]
                        _ => Err(conn_err("Disconnected")),
                    }
                }
            );

            result.inspect(|()| transaction.open = false) // read by start_rollback
        };
        let run = move || {
            let span = tracing::trace_span!("commit", self = ?self);
            attach_span(span, move || commit(self))
        };
        #[cfg(not(feature = "sync"))]
        {
            lazy(move |_| run()).flatten()
        }
        #[cfg(feature = "sync")]
        run()
    }

    /// Commit a transaction
    pub async fn commit(self) -> Result<(), DbErr> {
        self.commit_impl().await
    }

    pub(crate) fn rollback_impl(self) -> impl Future<Output = Result<(), DbErr>> {
        let rollback = |mut transaction: Self| async move {
            let result: Result<(), DbErr> = with_db_span!(
                "sea_orm.rollback",
                transaction.backend,
                "ROLLBACK",
                record_stmt = false,
                async {
                    #[cfg(not(feature = "sync"))]
                    let conn = &mut *transaction.conn.lock().await;
                    #[cfg(feature = "sync")]
                    let conn = &mut *transaction
                        .conn
                        .lock()
                        .map_err(|_| DbErr::MutexPoisonError)?;

                    match conn {
                        #[cfg(feature = "sqlx-mysql")]
                        InnerConnection::MySql(c) => MySqlTransactionManager::rollback(c)
                            .await
                            .map_err(sqlx_error_to_query_err),
                        #[cfg(feature = "sqlx-postgres")]
                        InnerConnection::Postgres(c) => PgTransactionManager::rollback(c)
                            .await
                            .map_err(sqlx_error_to_query_err),
                        #[cfg(feature = "sqlx-sqlite")]
                        InnerConnection::Sqlite(c) => SqliteTransactionManager::rollback(c)
                            .await
                            .map_err(sqlx_error_to_query_err),
                        #[cfg(feature = "rusqlite")]
                        InnerConnection::Rusqlite(c) => c.rollback(),
                        #[cfg(feature = "mock")]
                        InnerConnection::Mock(c) => {
                            c.rollback();
                            Ok(())
                        }
                        #[cfg(feature = "proxy")]
                        InnerConnection::Proxy(c) => {
                            c.rollback().await;
                            Ok(())
                        }
                        #[allow(unreachable_patterns)]
                        _ => Err(conn_err("Disconnected")),
                    }
                }
            );

            result.inspect(|()| transaction.open = false) // read by start_rollback
        };
        let run = move || {
            let span = tracing::trace_span!("rollback", self = ?self);
            attach_span(span, move || rollback(self))
        };
        #[cfg(not(feature = "sync"))]
        {
            lazy(move |_| run()).flatten()
        }
        #[cfg(feature = "sync")]
        run()
    }

    /// Rolls back a transaction explicitly
    pub async fn rollback(self) -> Result<(), DbErr> {
        self.rollback_impl().await
    }

    // the rollback is queued and will be performed on next operation, like returning the connection to the pool
    #[instrument(level = "trace")]
    fn start_rollback(&mut self) -> Result<(), DbErr> {
        if self.open {
            let conn = {
                #[cfg(not(feature = "sync"))]
                {
                    self.conn.try_lock()
                }
                #[cfg(feature = "sync")]
                self.conn.try_lock().ok()
            };
            if let Some(mut conn) = conn {
                let conn = &mut *conn;
                match conn {
                    #[cfg(feature = "sqlx-mysql")]
                    InnerConnection::MySql(c) => {
                        MySqlTransactionManager::start_rollback(c);
                    }
                    #[cfg(feature = "sqlx-postgres")]
                    InnerConnection::Postgres(c) => {
                        PgTransactionManager::start_rollback(c);
                    }
                    #[cfg(feature = "sqlx-sqlite")]
                    InnerConnection::Sqlite(c) => {
                        SqliteTransactionManager::start_rollback(c);
                    }
                    #[cfg(feature = "rusqlite")]
                    InnerConnection::Rusqlite(c) => {
                        c.start_rollback()?;
                    }
                    #[cfg(feature = "mock")]
                    InnerConnection::Mock(c) => {
                        c.rollback();
                    }
                    #[cfg(feature = "proxy")]
                    InnerConnection::Proxy(c) => {
                        c.start_rollback();
                    }
                    #[allow(unreachable_patterns)]
                    _ => return Err(conn_err("Disconnected")),
                }
            } else {
                //this should never happen
                return Err(conn_err("Dropping a locked Transaction"));
            }
        }
        Ok(())
    }

    /// Runs a transaction to completion passing through the result.
    /// Rolling back the transaction on encountering an error.
    #[instrument(level = "trace", skip(callback))]
    pub(crate) async fn run<F, T, E>(self, callback: F) -> Result<T, TransactionError<E>>
    where
        F: for<'b> FnOnce(
                &'b DatabaseTransaction,
            ) -> Pin<Box<dyn Future<Output = Result<T, E>> + Send + 'b>>
            + Send,
        T: Send,
        E: std::fmt::Display + std::fmt::Debug + Send,
    {
        let res = callback(&self).await;
        if res.is_ok() {
            self.commit_impl().await
        } else {
            self.rollback_impl().await
        }
        .map_err(TransactionError::Connection)?;
        res.map_err(TransactionError::Transaction)
    }

    fn execute_raw_impl(&self, stmt: Statement) -> impl Future<Output = Result<ExecResult, DbErr>> {
        with_transaction_statement_span!(self, stmt, "sea_orm.execute", async move {
            #[cfg(not(feature = "sync"))]
            let conn = &mut *self.conn.lock().await;
            #[cfg(feature = "sync")]
            let conn = &mut *self.conn.lock().map_err(|_| DbErr::MutexPoisonError)?;

            match conn {
                #[cfg(feature = "sqlx-mysql")]
                InnerConnection::MySql(conn) => {
                    use crate::driver::sqlx_mysql::sqlx_query;

                    let query = sqlx_query(&stmt);
                    let conn = &mut **conn;
                    crate::metric::metric!(self.metric_callback, &stmt, {
                        collect_exec_results(conn.fetch_many(query))
                            .await
                            .map(Into::into)
                    })
                    .map_err(sqlx_error_to_exec_err)
                }
                #[cfg(feature = "sqlx-postgres")]
                InnerConnection::Postgres(conn) => {
                    use crate::driver::sqlx_postgres::sqlx_query;

                    let query = sqlx_query(&stmt);
                    let conn = &mut **conn;
                    crate::metric::metric!(self.metric_callback, &stmt, {
                        collect_exec_results(conn.fetch_many(query))
                            .await
                            .map(Into::into)
                    })
                    .map_err(sqlx_error_to_exec_err)
                }
                #[cfg(feature = "sqlx-sqlite")]
                InnerConnection::Sqlite(conn) => {
                    use crate::driver::sqlx_sqlite::sqlx_query;

                    let query = sqlx_query(&stmt);
                    let conn = &mut **conn;
                    crate::metric::metric!(self.metric_callback, &stmt, {
                        collect_exec_results(conn.fetch_many(query))
                            .await
                            .map(Into::into)
                    })
                    .map_err(sqlx_error_to_exec_err)
                }
                #[cfg(feature = "rusqlite")]
                InnerConnection::Rusqlite(conn) => conn.execute(stmt, &self.metric_callback),
                #[cfg(feature = "mock")]
                InnerConnection::Mock(conn) => conn.execute(stmt),
                #[cfg(feature = "proxy")]
                InnerConnection::Proxy(conn) => conn.execute(stmt).await,
                #[allow(unreachable_patterns)]
                _ => Err(conn_err("Disconnected")),
            }
        })
    }

    async fn execute_unprepared_impl(&self, sql: &str) -> Result<ExecResult, DbErr> {
        debug_print!("{}", sql);

        with_db_span!(
            "sea_orm.execute_unprepared",
            self.backend,
            sql,
            record_stmt = false,
            async {
                #[cfg(not(feature = "sync"))]
                let conn = &mut *self.conn.lock().await;
                #[cfg(feature = "sync")]
                let conn = &mut *self.conn.lock().map_err(|_| DbErr::MutexPoisonError)?;

                match conn {
                    #[cfg(feature = "sqlx-mysql")]
                    InnerConnection::MySql(conn) => {
                        let conn = &mut **conn;
                        collect_exec_results(conn.fetch_many(AssertSqlSafe(sql.to_owned())))
                            .await
                            .map(Into::into)
                            .map_err(sqlx_error_to_exec_err)
                    }
                    #[cfg(feature = "sqlx-postgres")]
                    InnerConnection::Postgres(conn) => {
                        let conn = &mut **conn;
                        collect_exec_results(conn.fetch_many(AssertSqlSafe(sql.to_owned())))
                            .await
                            .map(Into::into)
                            .map_err(sqlx_error_to_exec_err)
                    }
                    #[cfg(feature = "sqlx-sqlite")]
                    InnerConnection::Sqlite(conn) => {
                        let conn = &mut **conn;
                        collect_exec_results(conn.fetch_many(AssertSqlSafe(sql.to_owned())))
                            .await
                            .map(Into::into)
                            .map_err(sqlx_error_to_exec_err)
                    }
                    #[cfg(feature = "rusqlite")]
                    InnerConnection::Rusqlite(conn) => conn.execute_unprepared(sql),
                    #[cfg(feature = "mock")]
                    InnerConnection::Mock(conn) => {
                        let db_backend = conn.get_database_backend();
                        let stmt = Statement::from_string(db_backend, sql);
                        conn.execute(stmt)
                    }
                    #[cfg(feature = "proxy")]
                    InnerConnection::Proxy(conn) => {
                        let db_backend = conn.get_database_backend();
                        let stmt = Statement::from_string(db_backend, sql);
                        conn.execute(stmt).await
                    }
                    #[allow(unreachable_patterns)]
                    _ => Err(conn_err("Disconnected")),
                }
            }
        )
    }

    fn query_one_raw_impl(
        &self,
        stmt: Statement,
    ) -> impl Future<Output = Result<Option<QueryResult>, DbErr>> {
        with_transaction_statement_span!(self, stmt, "sea_orm.query_one", async move {
            #[cfg(not(feature = "sync"))]
            let conn = &mut *self.conn.lock().await;
            #[cfg(feature = "sync")]
            let conn = &mut *self.conn.lock().map_err(|_| DbErr::MutexPoisonError)?;

            match conn {
                #[cfg(feature = "sqlx-mysql")]
                InnerConnection::MySql(conn) => {
                    use crate::driver::sqlx_mysql::sqlx_query;

                    let query = sqlx_query(&stmt);
                    let conn = &mut **conn;
                    crate::metric::metric!(self.metric_callback, &stmt, {
                        crate::sqlx_optional_row_result(
                            conn.fetch_optional(query)
                                .await
                                .map(|row| row.map(Into::into)),
                        )
                    })
                }
                #[cfg(feature = "sqlx-postgres")]
                InnerConnection::Postgres(conn) => {
                    use crate::driver::sqlx_postgres::sqlx_query;

                    let query = sqlx_query(&stmt);
                    let conn = &mut **conn;
                    crate::metric::metric!(self.metric_callback, &stmt, {
                        crate::sqlx_optional_row_result(
                            conn.fetch_optional(query)
                                .await
                                .map(|row| row.map(Into::into)),
                        )
                    })
                }
                #[cfg(feature = "sqlx-sqlite")]
                InnerConnection::Sqlite(conn) => {
                    use crate::driver::sqlx_sqlite::sqlx_query;

                    let query = sqlx_query(&stmt);
                    let conn = &mut **conn;
                    crate::metric::metric!(self.metric_callback, &stmt, {
                        crate::sqlx_optional_row_result(
                            conn.fetch_optional(query)
                                .await
                                .map(|row| row.map(Into::into)),
                        )
                    })
                }
                #[cfg(feature = "rusqlite")]
                InnerConnection::Rusqlite(conn) => conn.query_one(stmt, &self.metric_callback),
                #[cfg(feature = "mock")]
                InnerConnection::Mock(conn) => conn.query_one(stmt),
                #[cfg(feature = "proxy")]
                InnerConnection::Proxy(conn) => conn.query_one(stmt).await,
                #[allow(unreachable_patterns)]
                _ => Err(conn_err("Disconnected")),
            }
        })
    }

    fn query_all_raw_impl(
        &self,
        stmt: Statement,
    ) -> impl Future<Output = Result<Vec<QueryResult>, DbErr>> {
        with_transaction_statement_span!(self, stmt, "sea_orm.query_all", async move {
            #[cfg(not(feature = "sync"))]
            let conn = &mut *self.conn.lock().await;
            #[cfg(feature = "sync")]
            let conn = &mut *self.conn.lock().map_err(|_| DbErr::MutexPoisonError)?;

            match conn {
                #[cfg(feature = "sqlx-mysql")]
                InnerConnection::MySql(conn) => {
                    use crate::driver::sqlx_mysql::sqlx_query;

                    let query = sqlx_query(&stmt);
                    let conn = &mut **conn;
                    crate::metric::metric!(self.metric_callback, &stmt, {
                        query
                            .fetch(conn)
                            .try_collect::<Vec<_>>()
                            .await
                            .map(|rows| rows.into_iter().map(|r| r.into()).collect())
                            .map_err(sqlx_error_to_query_err)
                    })
                }
                #[cfg(feature = "sqlx-postgres")]
                InnerConnection::Postgres(conn) => {
                    use crate::driver::sqlx_postgres::sqlx_query;

                    let query = sqlx_query(&stmt);
                    let conn = &mut **conn;
                    crate::metric::metric!(self.metric_callback, &stmt, {
                        query
                            .fetch(conn)
                            .try_collect::<Vec<_>>()
                            .await
                            .map(|rows| rows.into_iter().map(|r| r.into()).collect())
                            .map_err(sqlx_error_to_query_err)
                    })
                }
                #[cfg(feature = "sqlx-sqlite")]
                InnerConnection::Sqlite(conn) => {
                    use crate::driver::sqlx_sqlite::sqlx_query;

                    let query = sqlx_query(&stmt);
                    let conn = &mut **conn;
                    crate::metric::metric!(self.metric_callback, &stmt, {
                        query
                            .fetch(conn)
                            .try_collect::<Vec<_>>()
                            .await
                            .map(|rows| rows.into_iter().map(|r| r.into()).collect())
                            .map_err(sqlx_error_to_query_err)
                    })
                }
                #[cfg(feature = "rusqlite")]
                InnerConnection::Rusqlite(conn) => conn.query_all(stmt, &self.metric_callback),
                #[cfg(feature = "mock")]
                InnerConnection::Mock(conn) => conn.query_all(stmt),
                #[cfg(feature = "proxy")]
                InnerConnection::Proxy(conn) => conn.query_all(stmt).await,
                #[allow(unreachable_patterns)]
                _ => Err(conn_err("Disconnected")),
            }
        })
    }
}

impl TransactionSession for DatabaseTransaction {
    #[cfg(not(feature = "sync"))]
    fn commit<'task>(self) -> BoxFuture<'task, Result<(), DbErr>>
    where
        Self: 'task,
    {
        Box::pin(self.commit_impl())
    }

    #[cfg(feature = "sync")]
    fn commit(self) -> Result<(), DbErr> {
        self.commit()
    }

    #[cfg(not(feature = "sync"))]
    fn rollback<'task>(self) -> BoxFuture<'task, Result<(), DbErr>>
    where
        Self: 'task,
    {
        Box::pin(self.rollback_impl())
    }

    #[cfg(feature = "sync")]
    fn rollback(self) -> Result<(), DbErr> {
        self.rollback()
    }
}

impl Drop for DatabaseTransaction {
    fn drop(&mut self) {
        self.start_rollback().expect("Fail to rollback transaction");
    }
}

#[async_trait::async_trait]
impl ConnectionTrait for DatabaseTransaction {
    fn get_database_backend(&self) -> DbBackend {
        // this way we don't need to lock just to know the backend
        self.backend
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
        Box::pin(
            lazy(move |_| {
                let span = tracing::trace_span!("execute_raw", self = ?self);
                attach_span(span, || self.execute_raw_impl(stmt))
            })
            .flatten(),
        )
    }

    #[cfg(feature = "sync")]
    #[instrument(level = "trace", skip(stmt))]
    fn execute_raw(&self, stmt: Statement) -> Result<ExecResult, DbErr> {
        self.execute_raw_impl(stmt)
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
        Box::pin(
            lazy(move |_| {
                let span = tracing::trace_span!("execute_unprepared", self = ?self);
                attach_span(span, || self.execute_unprepared_impl(sql))
            })
            .flatten(),
        )
    }

    #[cfg(feature = "sync")]
    #[instrument(level = "trace", skip(sql))]
    fn execute_unprepared(&self, sql: &str) -> Result<ExecResult, DbErr> {
        self.execute_unprepared_impl(sql)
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
        Box::pin(
            lazy(move |_| {
                let span = tracing::trace_span!("query_one_raw", self = ?self);
                attach_span(span, || self.query_one_raw_impl(stmt))
            })
            .flatten(),
        )
    }

    #[cfg(feature = "sync")]
    #[instrument(level = "trace", skip(stmt))]
    fn query_one_raw(&self, stmt: Statement) -> Result<Option<QueryResult>, DbErr> {
        self.query_one_raw_impl(stmt)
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
        Box::pin(
            lazy(move |_| {
                let span = tracing::trace_span!("query_all_raw", self = ?self);
                attach_span(span, || self.query_all_raw_impl(stmt))
            })
            .flatten(),
        )
    }

    #[cfg(feature = "sync")]
    #[instrument(level = "trace", skip(stmt))]
    fn query_all_raw(&self, stmt: Statement) -> Result<Vec<QueryResult>, DbErr> {
        self.query_all_raw_impl(stmt)
    }

    #[cfg(not(feature = "sync"))]
    fn query_stream_raw(
        &self,
        stmt: Statement,
    ) -> impl Stream<Item = Result<QueryResult, DbErr>> + Send {
        lazy(move |_| self.rows_from_statement(stmt)).flatten_stream()
    }

    #[cfg(not(feature = "sync"))]
    fn query_stream<'a, Q>(
        &'a self,
        stmt: Q,
    ) -> impl Stream<Item = Result<QueryResult, DbErr>> + Send + use<'a, Q>
    where
        Q: Borrow<SelectStatement> + Send,
    {
        self.query_stream_raw(self.backend.build(stmt.borrow()))
    }
}

#[cfg(feature = "stream")]
impl StreamTrait for DatabaseTransaction {
    type Stream<'a> = TransactionStream<'a>;

    fn get_database_backend(&self) -> DbBackend {
        self.backend
    }

    #[cfg(not(feature = "sync"))]
    #[instrument(level = "trace", skip(stmt))]
    fn stream_raw<'a>(
        &'a self,
        stmt: Statement,
    ) -> Pin<Box<dyn Future<Output = Result<Self::Stream<'a>, DbErr>> + 'a + Send>> {
        Box::pin(async move {
            let conn = self.conn.lock().await;
            Ok(crate::TransactionStream::build(
                conn,
                stmt,
                self.metric_callback.clone(),
            ))
        })
    }

    #[cfg(feature = "sync")]
    #[instrument(level = "trace", skip(stmt))]
    fn stream_raw<'a>(&'a self, stmt: Statement) -> Result<Self::Stream<'a>, DbErr> {
        let conn = self.conn.lock().map_err(|_| DbErr::MutexPoisonError)?;
        Ok(crate::TransactionStream::build(
            conn,
            stmt,
            self.metric_callback.clone(),
        ))
    }
}

#[async_trait::async_trait]
impl TransactionTrait for DatabaseTransaction {
    type Transaction = DatabaseTransaction;

    #[instrument(level = "trace")]
    async fn begin(&self) -> Result<DatabaseTransaction, DbErr> {
        DatabaseTransaction::begin(
            TransactionConnection::clone(&self.conn),
            self.backend,
            self.metric_callback.clone(),
            self.record_stmt_in_spans,
            None,
            None,
            None,
        )
        .await
    }

    #[instrument(level = "trace")]
    async fn begin_with_config(
        &self,
        isolation_level: Option<IsolationLevel>,
        access_mode: Option<AccessMode>,
    ) -> Result<DatabaseTransaction, DbErr> {
        DatabaseTransaction::begin(
            TransactionConnection::clone(&self.conn),
            self.backend,
            self.metric_callback.clone(),
            self.record_stmt_in_spans,
            isolation_level,
            access_mode,
            None,
        )
        .await
    }

    #[instrument(level = "trace")]
    async fn begin_with_options(
        &self,
        options: TransactionOptions,
    ) -> Result<DatabaseTransaction, DbErr> {
        DatabaseTransaction::begin(
            TransactionConnection::clone(&self.conn),
            self.backend,
            self.metric_callback.clone(),
            self.record_stmt_in_spans,
            options.isolation_level,
            options.access_mode,
            options.sqlite_transaction_mode,
        )
        .await
    }

    /// Execute the function inside a transaction.
    /// If the function returns an error, the transaction will be rolled back.
    /// Otherwise, the transaction will be committed.
    #[instrument(level = "trace", skip(_callback))]
    async fn transaction<F, T, E>(&self, _callback: F) -> Result<T, TransactionError<E>>
    where
        F: for<'c> FnOnce(
                &'c DatabaseTransaction,
            ) -> Pin<Box<dyn Future<Output = Result<T, E>> + Send + 'c>>
            + Send,
        T: Send,
        E: std::fmt::Display + std::fmt::Debug + Send,
    {
        let transaction = self.begin().await.map_err(TransactionError::Connection)?;
        transaction.run(_callback).await
    }

    /// Execute the function inside a transaction.
    /// If the function returns an error, the transaction will be rolled back.
    /// Otherwise, the transaction will be committed.
    #[instrument(level = "trace", skip(_callback))]
    async fn transaction_with_config<F, T, E>(
        &self,
        _callback: F,
        isolation_level: Option<IsolationLevel>,
        access_mode: Option<AccessMode>,
    ) -> Result<T, TransactionError<E>>
    where
        F: for<'c> FnOnce(
                &'c DatabaseTransaction,
            ) -> Pin<Box<dyn Future<Output = Result<T, E>> + Send + 'c>>
            + Send,
        T: Send,
        E: std::fmt::Display + std::fmt::Debug + Send,
    {
        let transaction = self
            .begin_with_config(isolation_level, access_mode)
            .await
            .map_err(TransactionError::Connection)?;
        transaction.run(_callback).await
    }
}

/// Error returned by [`TransactionTrait::transaction`](crate::TransactionTrait::transaction):
/// either the database itself failed, or the user closure returned an `Err`
/// (causing a rollback).
#[derive(Debug)]
pub enum TransactionError<E> {
    /// Failure issuing `BEGIN`, `COMMIT`, or `ROLLBACK`.
    Connection(DbErr),
    /// The closure returned an `Err` (the transaction has been rolled back).
    Transaction(E),
}

impl<E> std::fmt::Display for TransactionError<E>
where
    E: std::fmt::Display + std::fmt::Debug,
{
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TransactionError::Connection(e) => std::fmt::Display::fmt(e, f),
            TransactionError::Transaction(e) => std::fmt::Display::fmt(e, f),
        }
    }
}

impl<E> std::error::Error for TransactionError<E> where E: std::fmt::Display + std::fmt::Debug {}

impl<E> From<DbErr> for TransactionError<E>
where
    E: std::fmt::Display + std::fmt::Debug,
{
    fn from(e: DbErr) -> Self {
        Self::Connection(e)
    }
}

#[cfg(any(test, feature = "sqlx-postgres"))]
pub(crate) fn postgres_transaction_sql(
    nested: bool,
    isolation_level: Option<IsolationLevel>,
    access_mode: Option<AccessMode>,
) -> Option<String> {
    use std::fmt::Write;

    if isolation_level.is_none() && access_mode.is_none() {
        return None;
    }

    // SAVEPOINT takes no transaction modes
    let mut sql = String::from(if nested { "SET TRANSACTION" } else { "BEGIN" });
    if let Some(level) = isolation_level {
        write!(&mut sql, " ISOLATION LEVEL {level}").expect("Infallible");
    }
    if let Some(mode) = access_mode {
        write!(&mut sql, " {mode}").expect("Infallible");
    }
    Some(sql)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn test_postgres_transaction_sql() {
        let level = Some(IsolationLevel::Serializable);
        let mode = Some(AccessMode::ReadOnly);

        for (nested, level, mode, expected) in [
            (false, None, None, None),
            (
                false,
                level,
                None,
                Some("BEGIN ISOLATION LEVEL SERIALIZABLE"),
            ),
            (false, None, mode, Some("BEGIN READ ONLY")),
            (
                false,
                level,
                mode,
                Some("BEGIN ISOLATION LEVEL SERIALIZABLE READ ONLY"),
            ),
            (true, None, None, None),
            (
                true,
                level,
                mode,
                Some("SET TRANSACTION ISOLATION LEVEL SERIALIZABLE READ ONLY"),
            ),
        ] {
            assert_eq!(
                postgres_transaction_sql(nested, level, mode).as_deref(),
                expected
            );
        }
    }
}
