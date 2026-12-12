use super::BoxFuture;
use std::{future::Future, pin::Pin};

#[cfg(any(feature = "stream", not(feature = "sync")))]
use futures_util::Stream;
use futures_util::TryFutureExt;
#[cfg(all(not(feature = "sync"), feature = "tracing-spans"))]
use futures_util::stream::BoxStream;
#[cfg(not(feature = "sync"))]
use {sea_query::SelectStatement, std::borrow::Borrow};

use crate::{
    DbBackend, DbErr, ExecResult, QueryResult, Statement, StatementBuilder, TransactionError,
};

/// A connection (or transaction) that can run queries against the database.
///
/// Implemented by [`DatabaseConnection`](crate::DatabaseConnection),
/// [`DatabaseTransaction`](crate::DatabaseTransaction), and the mock/proxy
/// connections used in testing. Most query and mutation methods in SeaORM
/// (`.one(db)`, `.all(db)`, `.exec(db)`, ...) take any `&impl ConnectionTrait`,
/// so the same code works on a pool, a transaction, or a mock.
#[async_trait::async_trait]
pub trait ConnectionTrait: Sync {
    /// Get the database backend for the connection. This depends on feature flags enabled.
    fn get_database_backend(&self) -> DbBackend;

    /// Build a [`Statement`] for this connection's database backend.
    fn build<S: StatementBuilder>(&self, stmt: &S) -> Statement {
        self.get_database_backend().build(stmt)
    }

    /// Execute a [Statement]
    async fn execute_raw(&self, stmt: Statement) -> Result<ExecResult, DbErr>;

    /// Execute a [`StatementBuilder`]
    fn execute<'conn, 'query, 'task, S>(
        &'conn self,
        stmt: &'query S,
    ) -> BoxFuture<'task, Result<ExecResult, DbErr>>
    where
        'conn: 'task,
        'query: 'task,
        S: StatementBuilder + 'task,
        Self: 'task,
    {
        let stmt = self.build(stmt);
        self.execute_raw(stmt)
    }

    /// Execute a unprepared [Statement]
    async fn execute_unprepared(&self, sql: &str) -> Result<ExecResult, DbErr>;

    /// Execute a [Statement] and return a single row of `QueryResult`
    async fn query_one_raw(&self, stmt: Statement) -> Result<Option<QueryResult>, DbErr>;

    /// Execute a [`StatementBuilder`] and return a single row of `QueryResult`
    fn query_one<'conn, 'query, 'task, S>(
        &'conn self,
        stmt: &'query S,
    ) -> BoxFuture<'task, Result<Option<QueryResult>, DbErr>>
    where
        'conn: 'task,
        'query: 'task,
        S: StatementBuilder + 'task,
        Self: 'task,
    {
        let stmt = self.build(stmt);
        self.query_one_raw(stmt)
    }

    /// Execute a [Statement] and return a vector of `QueryResult`
    async fn query_all_raw(&self, stmt: Statement) -> Result<Vec<QueryResult>, DbErr>;

    /// Execute a [`StatementBuilder`] and return a vector of `QueryResult`
    fn query_all<'conn, 'query, 'task, S>(
        &'conn self,
        stmt: &'query S,
    ) -> BoxFuture<'task, Result<Vec<QueryResult>, DbErr>>
    where
        'conn: 'task,
        'query: 'task,
        S: StatementBuilder + 'task,
        Self: 'task,
    {
        let stmt = self.build(stmt);
        self.query_all_raw(stmt)
    }

    #[cfg(not(feature = "sync"))]
    #[doc(hidden)]
    fn query_stream_raw(
        &self,
        stmt: Statement,
    ) -> impl Stream<Item = Result<QueryResult, DbErr>> + Send {
        use futures_util::stream;

        self.query_all_raw(stmt)
            .map_ok(|rows| stream::iter(rows.into_iter().map(Ok)))
            .try_flatten_stream()
    }

    #[cfg(not(feature = "sync"))]
    #[doc(hidden)]
    fn query_stream<'a, Q>(
        &'a self,
        stmt: Q,
        persistent: bool,
    ) -> impl Stream<Item = Result<QueryResult, DbErr>> + Send + use<'a, Self, Q>
    where
        Q: Borrow<SelectStatement> + Send,
    {
        use futures_util::stream;

        // TODO(next breaking release): Make execute, query_one, and query_all futures independent
        // of the query builder borrow so callers can drop the builder before awaiting.
        async move {
            self.query_all(&stmt.borrow().persistent(persistent))
                .await
                .map(|rows| stream::iter(rows.into_iter().map(Ok)))
        }
        .try_flatten_stream()
    }

    /// Check if the connection supports `RETURNING` syntax on insert and update
    fn support_returning(&self) -> bool {
        let db_backend = self.get_database_backend();
        db_backend.support_returning()
    }

    /// Check if the connection is a test connection for the Mock database
    fn is_mock_connection(&self) -> bool {
        false
    }
}

#[cfg(all(not(feature = "sync"), feature = "tracing-spans"))]
pub(crate) fn trace_rows<'a, S>(
    rows: S,
    span: tracing::Span,
) -> BoxStream<'a, Result<QueryResult, DbErr>>
where
    S: Stream<Item = Result<QueryResult, DbErr>> + Send + 'a,
{
    use std::task::{Context, Poll};
    use tracing::Span;

    pin_project_lite::pin_project! {
        struct TracedRows<S> {
            #[pin]
            rows: Option<S>,
            span: Span,
        }

        impl<S> PinnedDrop for TracedRows<S> {
            fn drop(this: Pin<&mut Self>) {
                let mut this = this.project();
                let _entered = this.span.enter();
                this.rows.set(None);
            }
        }
    }

    impl<S> Stream for TracedRows<S>
    where
        S: Stream<Item = Result<QueryResult, DbErr>>,
    {
        type Item = Result<QueryResult, DbErr>;

        fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            let mut this = self.project();
            let Some(rows) = this.rows.as_mut().as_pin_mut() else {
                return Poll::Ready(None);
            };
            let result = {
                let _entered = this.span.enter();
                let result = rows.poll_next(cx);
                let status = match &result {
                    Poll::Ready(Some(Err(err))) => Err(err),
                    Poll::Ready(None) => Ok(()),
                    _ => return result,
                };
                super::tracing_spans::record_query_result(this.span, &status);

                this.rows.set(None);
                result
            };
            *this.span = Span::none();
            result
        }
    }

    if span.is_disabled() {
        Box::pin(rows)
    } else {
        Box::pin(TracedRows {
            rows: Some(rows),
            span,
        })
    }
}

/// Streaming counterpart to [`ConnectionTrait`]: yields query results row by
/// row rather than collecting them all into a `Vec`. Use this for large
/// result sets when you don't want to load everything into memory at once.
#[cfg(feature = "stream")]
pub trait StreamTrait: Send + Sync {
    /// Create a stream for the [QueryResult]
    type Stream<'a>: Stream<Item = Result<QueryResult, DbErr>> + Send
    where
        Self: 'a;

    /// Get the database backend for the connection. This depends on feature flags enabled.
    fn get_database_backend(&self) -> DbBackend;

    /// Execute a [Statement] and return a stream of results
    fn stream_raw<'a>(
        &'a self,
        stmt: Statement,
    ) -> Pin<Box<dyn Future<Output = Result<Self::Stream<'a>, DbErr>> + 'a + Send>>;

    /// Execute a [`StatementBuilder`] and return a stream of results
    fn stream<'a, S: StatementBuilder + Sync>(
        &'a self,
        stmt: &S,
    ) -> Pin<Box<dyn Future<Output = Result<Self::Stream<'a>, DbErr>> + 'a + Send>> {
        let db_backend = self.get_database_backend();
        let stmt = db_backend.build(stmt);
        self.stream_raw(stmt)
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
/// Isolation level
pub enum IsolationLevel {
    /// Consistent reads within the same transaction read the snapshot established by the first read.
    RepeatableRead,
    /// Each consistent read, even within the same transaction, sets and reads its own fresh snapshot.
    ReadCommitted,
    /// SELECT statements are performed in a nonlocking fashion, but a possible earlier version of a row might be used.
    ReadUncommitted,
    /// All statements of the current transaction can only see rows committed before the first query or data-modification statement was executed in this transaction.
    Serializable,
}

impl std::fmt::Display for IsolationLevel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            IsolationLevel::RepeatableRead => write!(f, "REPEATABLE READ"),
            IsolationLevel::ReadCommitted => write!(f, "READ COMMITTED"),
            IsolationLevel::ReadUncommitted => write!(f, "READ UNCOMMITTED"),
            IsolationLevel::Serializable => write!(f, "SERIALIZABLE"),
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
/// Access mode
pub enum AccessMode {
    /// Data can't be modified in this transaction
    ReadOnly,
    /// Data can be modified in this transaction (default)
    ReadWrite,
}

impl std::fmt::Display for AccessMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AccessMode::ReadOnly => write!(f, "READ ONLY"),
            AccessMode::ReadWrite => write!(f, "READ WRITE"),
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
/// Which kind of transaction to start. Only supported by SQLite.
/// <https://www.sqlite.org/lang_transaction.html>
pub enum SqliteTransactionMode {
    /// The default. Transaction starts when the next statement is executed, and
    /// will be a read or write transaction depending on that statement.
    Deferred,
    /// Start a write transaction as soon as the BEGIN statement is received.
    Immediate,
    /// Start a write transaction as soon as the BEGIN statement is received.
    /// When in non-WAL mode, also block all other transactions from reading the
    /// database.
    Exclusive,
}

impl SqliteTransactionMode {
    /// The keyword used to start a transaction in this mode (the word coming after "BEGIN").
    pub fn sqlite_keyword(&self) -> &'static str {
        match self {
            SqliteTransactionMode::Deferred => "DEFERRED",
            SqliteTransactionMode::Immediate => "IMMEDIATE",
            SqliteTransactionMode::Exclusive => "EXCLUSIVE",
        }
    }
}

/// Configuration for starting a transaction
#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub struct TransactionOptions {
    /// Isolation level for the new transaction
    pub isolation_level: Option<IsolationLevel>,
    /// Access mode for the new transaction
    pub access_mode: Option<AccessMode>,
    /// Transaction mode (deferred, immediate, exclusive) for the new transaction. Supported only by SQLite.
    pub sqlite_transaction_mode: Option<SqliteTransactionMode>,
}

/// Begin a database transaction.
///
/// Implemented by [`DatabaseConnection`](crate::DatabaseConnection) and
/// [`DatabaseTransaction`](crate::DatabaseTransaction) (allowing nested
/// transactions via SAVEPOINTs). Use [`begin`](Self::begin) for a manually
/// managed transaction, or [`transaction`](Self::transaction) for a closure
/// that auto-commits on `Ok` and rolls back on `Err`.
///
/// [`Self::Transaction`] must be a fixed point — its own transaction type is
/// itself — because the `ActiveModelEx` mutation methods recurse through it
/// (see <https://github.com/SeaQL/sea-orm/issues/3147>).
#[async_trait::async_trait]
pub trait TransactionTrait: Sync {
    /// The concrete type for the transaction
    type Transaction: ConnectionTrait
        + TransactionTrait<Transaction = Self::Transaction>
        + TransactionSession
        + Send;

    /// Execute SQL `BEGIN` transaction.
    /// Returns a Transaction that can be committed or rolled back
    async fn begin(&self) -> Result<Self::Transaction, DbErr>;

    /// Execute SQL `BEGIN` transaction with isolation level and/or access mode.
    /// Returns a Transaction that can be committed or rolled back
    async fn begin_with_config(
        &self,
        isolation_level: Option<IsolationLevel>,
        access_mode: Option<AccessMode>,
    ) -> Result<Self::Transaction, DbErr>;

    /// Execute SQL `BEGIN` transaction with isolation level and/or access mode.
    /// Returns a Transaction that can be committed or rolled back
    async fn begin_with_options(
        &self,
        options: TransactionOptions,
    ) -> Result<Self::Transaction, DbErr>;

    /// Execute the function inside a transaction.
    /// If the function returns an error, the transaction will be rolled back. If it does not return an error, the transaction will be committed.
    async fn transaction<F, T, E>(&self, callback: F) -> Result<T, TransactionError<E>>
    where
        F: for<'c> FnOnce(
                &'c Self::Transaction,
            ) -> Pin<Box<dyn Future<Output = Result<T, E>> + Send + 'c>>
            + Send,
        T: Send,
        E: std::fmt::Display + std::fmt::Debug + Send;

    /// Execute the function inside a transaction with isolation level and/or access mode.
    /// If the function returns an error, the transaction will be rolled back. If it does not return an error, the transaction will be committed.
    async fn transaction_with_config<F, T, E>(
        &self,
        callback: F,
        isolation_level: Option<IsolationLevel>,
        access_mode: Option<AccessMode>,
    ) -> Result<T, TransactionError<E>>
    where
        F: for<'c> FnOnce(
                &'c Self::Transaction,
            ) -> Pin<Box<dyn Future<Output = Result<T, E>> + Send + 'c>>
            + Send,
        T: Send,
        E: std::fmt::Display + std::fmt::Debug + Send;
}

/// Represents an open transaction
#[async_trait::async_trait]
pub trait TransactionSession {
    /// Commit a transaction
    async fn commit(self) -> Result<(), DbErr>;

    /// Rolls back a transaction explicitly
    async fn rollback(self) -> Result<(), DbErr>;
}
