use crate::{
    ColumnTrait, ConnectionTrait, DbBackend, EntityTrait, FromQueryResult, Iterable, QueryResult,
    StatementBuilder, error::*,
};
use sea_query::{Query, ReturningClause};
use std::future::Future;

pub(super) fn returning_all_columns<E: EntityTrait>(backend: DbBackend) -> ReturningClause {
    Query::returning()
        .exprs(E::Column::iter().map(|col| col.select_as(col.into_returning_expr(backend))))
}

pub(super) fn returning_one<M, Q, C>(
    query: Q,
    db: &C,
) -> impl Future<Output = Result<Option<M>, DbErr>>
where
    M: FromQueryResult,
    Q: StatementBuilder,
    C: ConnectionTrait,
{
    async move {
        let row = db.query_one(&query).await?;
        row.map(|row| M::from_query_result(&row, "")).transpose()
    }
}

pub(super) fn decode_returning_rows<M: FromQueryResult>(
    rows: Vec<QueryResult>,
) -> Result<Vec<M>, DbErr> {
    rows.into_iter()
        .map(|row| M::from_query_result(&row, ""))
        .collect()
}

pub(super) fn returning_all<M, Q, C>(
    query: Q,
    db: &C,
) -> impl Future<Output = Result<Vec<M>, DbErr>>
where
    M: FromQueryResult,
    Q: StatementBuilder,
    C: ConnectionTrait,
{
    async move {
        let rows = db.query_all(&query).await?;
        decode_returning_rows(rows)
    }
}
