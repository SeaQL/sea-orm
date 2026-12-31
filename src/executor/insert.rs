use super::{returning_all, returning_all_columns, returning_one};
use crate::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DbBackend, EntityTrait, Insert, InsertMany,
    IntoActiveModel, Iterable, PrimaryKeyToColumn, PrimaryKeyTrait, QueryResult, TryFromU64,
    TryInsert, error::*,
};
use futures_util::FutureExt;
use futures_util::TryFutureExt;
use sea_query::{FromValueTuple, InsertStatement, Query, ReturningClause, ValueTuple};
use std::{future::Future, marker::PhantomData};

type PrimaryKey<A> = <<A as ActiveModelTrait>::Entity as EntityTrait>::PrimaryKey;
type PrimaryKeyValue<A> = <PrimaryKey<A> as PrimaryKeyTrait>::ValueType;

/// Lower-level executor that runs a raw `sea_query` [`InsertStatement`].
/// Most code shouldn't need it directly — prefer
/// [`EntityTrait::insert`](crate::EntityTrait::insert) /
/// [`insert_many`](crate::EntityTrait::insert_many), which return
/// strongly-typed builders.
#[derive(Debug)]
pub struct Inserter<A>
where
    A: ActiveModelTrait,
{
    primary_key: Option<ValueTuple>,
    query: InsertStatement,
    model: PhantomData<A>,
}

/// Result of inserting a single ActiveModel: the primary key the database
/// assigned (or the one already on the ActiveModel if it had been `Set`).
#[derive(Debug)]
#[non_exhaustive]
pub struct InsertResult<A>
where
    A: ActiveModelTrait,
{
    /// Primary key of the inserted row.
    pub last_insert_id: PrimaryKeyValue<A>,
}

/// Result of inserting many ActiveModels: the primary key of the last row
/// inserted, or `None` if the iterator was empty.
#[derive(Debug)]
#[non_exhaustive]
pub struct InsertManyResult<A>
where
    A: ActiveModelTrait,
{
    /// Primary key of the last inserted row, if any.
    pub last_insert_id: Option<PrimaryKeyValue<A>>,
}

/// The result of executing a [`crate::TryInsert`].
///
/// This enum represents no‑op inserts (e.g. conflict `DO NOTHING`) without treating
/// them as errors.
#[derive(Debug)]
pub enum TryInsertResult<T> {
    /// There was nothing to insert, so no SQL was executed.
    ///
    /// This typically happens when creating a [`crate::TryInsert`] from an empty iterator or None.
    Empty,
    /// The statement was executed, but SeaORM could not get the inserted row / insert id.
    ///
    /// This is commonly caused by `ON CONFLICT ... DO NOTHING` (Postgres / SQLite) or the MySQL
    /// polyfill (`ON DUPLICATE KEY UPDATE pk = pk`).
    ///
    /// Note that this variant maps from `DbErr::RecordNotInserted`, so it can also represent other
    /// situations where the backend/driver reports no inserted row (e.g. an empty `RETURNING`
    /// result set or a "no-op" update in MySQL where `last_insert_id` is reported as `0`). In rare
    /// cases, this can be a false negative where a row was inserted but the backend did not report
    /// it.
    Conflicted,
    /// Successfully inserted
    Inserted(T),
}

impl<T> TryInsertResult<T> {
    fn from_result(result: Result<T, DbErr>) -> Result<Self, DbErr> {
        match result {
            Ok(value) => Ok(Self::Inserted(value)),
            Err(DbErr::RecordNotInserted) => Ok(Self::Conflicted),
            Err(err) => Err(err),
        }
    }
}

impl<A> TryInsertResult<InsertResult<A>>
where
    A: ActiveModelTrait,
{
    /// Extract the last inserted id.
    ///
    /// - [`TryInsertResult::Empty`] => `Ok(None)`
    /// - [`TryInsertResult::Inserted`] => `Ok(Some(last_insert_id))`
    /// - [`TryInsertResult::Conflicted`] => `Err(DbErr::RecordNotInserted)`
    pub fn last_insert_id(self) -> Result<Option<PrimaryKeyValue<A>>, DbErr> {
        match self {
            Self::Empty => Ok(None),
            Self::Inserted(v) => Ok(Some(v.last_insert_id)),
            Self::Conflicted => Err(DbErr::RecordNotInserted),
        }
    }
}

impl<A> TryInsert<A>
where
    A: ActiveModelTrait,
{
    #[cfg(not(feature = "sync"))]
    fn exec_if_nonempty<T, F>(
        self,
        execute: impl FnOnce(Insert<A>) -> F,
    ) -> impl Future<Output = Result<TryInsertResult<T>, DbErr>>
    where
        F: Future<Output = Result<T, DbErr>>,
    {
        if self.empty {
            async { Ok(TryInsertResult::Empty) }.left_future()
        } else {
            execute(self.insert_struct)
                .map(TryInsertResult::from_result)
                .right_future()
        }
    }

    #[cfg(feature = "sync")]
    fn exec_if_nonempty<T>(
        self,
        execute: impl FnOnce(Insert<A>) -> Result<T, DbErr>,
    ) -> Result<TryInsertResult<T>, DbErr> {
        if self.empty {
            Ok(TryInsertResult::Empty)
        } else {
            TryInsertResult::from_result(execute(self.insert_struct))
        }
    }

    /// Execute an insert operation
    pub fn exec<C>(
        self,
        db: &C,
    ) -> impl Future<Output = Result<TryInsertResult<InsertResult<A>>, DbErr>>
    where
        C: ConnectionTrait,
    {
        self.exec_if_nonempty(|insert| insert.exec(db))
    }

    /// Execute an insert operation without returning (don't use `RETURNING` syntax)
    /// Number of rows affected is returned
    pub fn exec_without_returning<C>(
        self,
        db: &C,
    ) -> impl Future<Output = Result<TryInsertResult<u64>, DbErr>>
    where
        C: ConnectionTrait,
    {
        self.exec_if_nonempty(|insert| insert.exec_without_returning(db))
    }

    /// Execute an insert operation and return the inserted model (use `RETURNING` syntax if supported)
    pub fn exec_with_returning<C>(
        self,
        db: &C,
    ) -> impl Future<Output = Result<TryInsertResult<<A::Entity as EntityTrait>::Model>, DbErr>>
    where
        <A::Entity as EntityTrait>::Model: IntoActiveModel<A>,
        C: ConnectionTrait,
    {
        self.exec_if_nonempty(|insert| insert.exec_with_returning(db))
    }

    /// Execute an insert operation and return primary keys of inserted models
    pub fn exec_with_returning_keys<C>(
        self,
        db: &C,
    ) -> impl Future<Output = Result<TryInsertResult<Vec<PrimaryKeyValue<A>>>, DbErr>>
    where
        <A::Entity as EntityTrait>::Model: IntoActiveModel<A>,
        C: ConnectionTrait,
    {
        self.exec_if_nonempty(|insert| insert.exec_with_returning_keys(db))
    }

    /// Execute an insert operation and return all inserted models
    pub fn exec_with_returning_many<C>(
        self,
        db: &C,
    ) -> impl Future<Output = Result<TryInsertResult<Vec<<A::Entity as EntityTrait>::Model>>, DbErr>>
    where
        <A::Entity as EntityTrait>::Model: IntoActiveModel<A>,
        C: ConnectionTrait,
    {
        self.exec_if_nonempty(|insert| insert.exec_with_returning_many(db))
    }
}

impl<A> Insert<A>
where
    A: ActiveModelTrait,
{
    /// Execute an insert operation
    pub fn exec<'a, C>(self, db: &'a C) -> impl Future<Output = Result<InsertResult<A>, DbErr>>
    where
        C: ConnectionTrait + 'a,
    {
        // so that self is dropped before entering await
        let mut query = self.query;
        if db.support_returning() {
            query.returning(returning_pk::<A>(db.get_database_backend()));
        }
        Inserter::<A>::new(self.primary_key, query).exec(db)
    }

    /// Execute an insert operation without returning (don't use `RETURNING` syntax)
    /// Number of rows affected is returned
    pub fn exec_without_returning<'a, C>(
        self,
        db: &'a C,
    ) -> impl Future<Output = Result<u64, DbErr>>
    where
        C: ConnectionTrait + 'a,
    {
        Inserter::<A>::new(self.primary_key, self.query).exec_without_returning(db)
    }

    /// Execute an insert operation and return the inserted model (uses
    /// `RETURNING` if the backend supports it).
    ///
    /// + To get back all inserted models, use [`InsertMany::exec_with_returning_many`].
    /// + To get back all inserted primary keys, use [`InsertMany::exec_with_returning_keys`].
    pub fn exec_with_returning<'a, C>(
        self,
        db: &'a C,
    ) -> impl Future<Output = Result<<A::Entity as EntityTrait>::Model, DbErr>>
    where
        <A::Entity as EntityTrait>::Model: IntoActiveModel<A>,
        C: ConnectionTrait + 'a,
    {
        Inserter::<A>::new(self.primary_key, self.query).exec_with_returning(db)
    }

    /// Execute an insert operation and return primary keys of inserted models
    pub fn exec_with_returning_keys<'a, C>(
        self,
        db: &'a C,
    ) -> impl Future<Output = Result<Vec<PrimaryKeyValue<A>>, DbErr>>
    where
        <A::Entity as EntityTrait>::Model: IntoActiveModel<A>,
        C: ConnectionTrait + 'a,
    {
        Inserter::<A>::new(self.primary_key, self.query).exec_with_returning_keys(db)
    }

    /// Execute an insert operation and return all inserted models
    pub fn exec_with_returning_many<'a, C>(
        self,
        db: &'a C,
    ) -> impl Future<Output = Result<Vec<<A::Entity as EntityTrait>::Model>, DbErr>>
    where
        <A::Entity as EntityTrait>::Model: IntoActiveModel<A>,
        C: ConnectionTrait + 'a,
    {
        Inserter::<A>::new(self.primary_key, self.query).exec_with_returning_many(db)
    }
}

impl<A> InsertMany<A>
where
    A: ActiveModelTrait,
{
    /// Execute an insert operation
    pub fn exec<C>(self, db: &C) -> impl Future<Output = Result<InsertManyResult<A>, DbErr>>
    where
        C: ConnectionTrait,
    {
        if self.empty {
            async {
                Ok(InsertManyResult {
                    last_insert_id: None,
                })
            }
            .left_future()
        } else {
            TryFutureExt::map_ok(self.into_one().exec(db), |r| InsertManyResult {
                last_insert_id: Some(r.last_insert_id),
            })
            .right_future()
        }
    }

    /// Execute an insert operation without returning (don't use `RETURNING` syntax)
    /// Number of rows affected is returned
    pub fn exec_without_returning<C>(self, db: &C) -> impl Future<Output = Result<u64, DbErr>>
    where
        C: ConnectionTrait,
    {
        if self.empty {
            async { Ok(0) }.left_future()
        } else {
            self.into_one().exec_without_returning(db).right_future()
        }
    }

    /// Execute an insert operation and return all inserted models
    pub fn exec_with_returning<C>(
        self,
        db: &C,
    ) -> impl Future<Output = Result<Vec<<A::Entity as EntityTrait>::Model>, DbErr>>
    where
        <A::Entity as EntityTrait>::Model: IntoActiveModel<A>,
        C: ConnectionTrait,
    {
        if self.empty {
            async { Ok(Vec::new()) }.left_future()
        } else {
            self.into_one().exec_with_returning_many(db).right_future()
        }
    }

    /// Alias to [`InsertMany::exec_with_returning`].
    #[deprecated(
        since = "2.0.0",
        note = "Please use [`InsertMany::exec_with_returning`]"
    )]
    pub fn exec_with_returning_many<C>(
        self,
        db: &C,
    ) -> impl Future<Output = Result<Vec<<A::Entity as EntityTrait>::Model>, DbErr>>
    where
        <A::Entity as EntityTrait>::Model: IntoActiveModel<A>,
        C: ConnectionTrait,
    {
        self.exec_with_returning(db)
    }

    /// Execute an insert operation and return primary keys of inserted models
    pub fn exec_with_returning_keys<C>(
        self,
        db: &C,
    ) -> impl Future<Output = Result<Vec<PrimaryKeyValue<A>>, DbErr>>
    where
        <A::Entity as EntityTrait>::Model: IntoActiveModel<A>,
        C: ConnectionTrait,
    {
        if self.empty {
            async { Ok(Vec::new()) }.left_future()
        } else {
            self.into_one().exec_with_returning_keys(db).right_future()
        }
    }
}

impl<A> Inserter<A>
where
    A: ActiveModelTrait,
{
    /// Instantiate a new insert operation
    pub fn new(primary_key: Option<ValueTuple>, query: InsertStatement) -> Self {
        Self {
            primary_key,
            query,
            model: PhantomData,
        }
    }

    /// Execute an insert operation, returning the last inserted id
    pub fn exec<'a, C>(self, db: &'a C) -> impl Future<Output = Result<InsertResult<A>, DbErr>>
    where
        C: ConnectionTrait + 'a,
    {
        let db_backend = db.get_database_backend();

        let returning = db.support_returning();
        let primary_key = if returning { None } else { self.primary_key };

        async move {
            if returning {
                let mut rows = db.query_all(&self.query).await?;
                let row = rows.pop().ok_or(DbErr::RecordNotInserted)?;
                let last_insert_id = decode_returning_pk::<A>(&row)?;
                Ok(InsertResult { last_insert_id })
            } else {
                let res = db.execute(&self.query).await?;
                if res.rows_affected() == 0 {
                    return Err(DbErr::RecordNotInserted);
                }
                let last_insert_id = match primary_key {
                    Some(value_tuple) => FromValueTuple::from_value_tuple(value_tuple),
                    None => {
                        let last_insert_id = res.last_insert_id();
                        // For MySQL, the affected-rows number:
                        //   - The affected-rows value per row is `1` if the row is inserted as a new row,
                        //   - `2` if an existing row is updated,
                        //   - and `0` if an existing row is set to its current values.
                        // Reference: https://dev.mysql.com/doc/refman/8.4/en/insert-on-duplicate.html
                        if db_backend == DbBackend::MySql && last_insert_id == 0 {
                            return Err(DbErr::RecordNotInserted);
                        }
                        PrimaryKeyValue::<A>::try_from_u64(last_insert_id)
                            .map_err(|_| DbErr::UnpackInsertId)?
                    }
                };
                Ok(InsertResult { last_insert_id })
            }
        }
    }

    /// Execute an insert operation
    pub fn exec_without_returning<'a, C>(
        self,
        db: &'a C,
    ) -> impl Future<Output = Result<u64, DbErr>>
    where
        C: ConnectionTrait + 'a,
    {
        let query = self.query;
        async move { Ok(db.execute(&query).await?.rows_affected()) }
    }

    /// Execute an insert operation and return the inserted model (use `RETURNING` syntax if supported)
    pub fn exec_with_returning<'a, C>(
        mut self,
        db: &'a C,
    ) -> impl Future<Output = Result<<A::Entity as EntityTrait>::Model, DbErr>>
    where
        <A::Entity as EntityTrait>::Model: IntoActiveModel<A>,
        C: ConnectionTrait + 'a,
    {
        let db_backend = db.get_database_backend();
        let support_returning = db.support_returning();
        let task = if support_returning {
            let returning = returning_all_columns::<A::Entity>(db_backend);
            self.query.returning(returning);
            returning_one::<<A::Entity as EntityTrait>::Model, _, _>(self.query, db).left_future()
        } else {
            let find = move |insert_res: InsertResult<A>| {
                <A::Entity as EntityTrait>::find_by_id(insert_res.last_insert_id).one(db)
            };
            #[cfg(not(feature = "sync"))]
            {
                Box::pin(self.exec(db)).and_then(find).right_future()
            }
            #[cfg(feature = "sync")]
            self.exec(db).and_then(find)
        };
        let convert = move |result: Result<Option<<A::Entity as EntityTrait>::Model>, DbErr>| {
            result?.ok_or_else(|| {
                if support_returning {
                    DbErr::RecordNotInserted
                } else {
                    DbErr::RecordNotFound("Failed to find inserted item".to_owned())
                }
            })
        };
        #[cfg(not(feature = "sync"))]
        {
            FutureExt::map(task, convert)
        }
        #[cfg(feature = "sync")]
        convert(task)
    }

    /// Execute an insert operation and return primary keys of inserted models
    pub fn exec_with_returning_keys<'a, C>(
        mut self,
        db: &'a C,
    ) -> impl Future<Output = Result<Vec<PrimaryKeyValue<A>>, DbErr>>
    where
        <A::Entity as EntityTrait>::Model: IntoActiveModel<A>,
        C: ConnectionTrait + 'a,
    {
        let db_backend = db.get_database_backend();
        if db.support_returning() {
            self.query.returning(returning_pk::<A>(db_backend));
            async move {
                let rows = db.query_all(&self.query).await?;
                let mut keys = Vec::with_capacity(rows.len());
                for row in rows {
                    keys.push(decode_returning_pk::<A>(&row)?);
                }
                Ok(keys)
            }
            .left_future()
        } else {
            async move {
                Err(DbErr::BackendNotSupported {
                    db: db_backend.as_str(),
                    ctx: "INSERT RETURNING",
                })
            }
            .right_future()
        }
    }

    /// Execute an insert operation and return all inserted models
    pub fn exec_with_returning_many<'a, C>(
        mut self,
        db: &'a C,
    ) -> impl Future<Output = Result<Vec<<A::Entity as EntityTrait>::Model>, DbErr>>
    where
        <A::Entity as EntityTrait>::Model: IntoActiveModel<A>,
        C: ConnectionTrait + 'a,
    {
        let db_backend = db.get_database_backend();
        if db.support_returning() {
            let returning = returning_all_columns::<A::Entity>(db_backend);
            self.query.returning(returning);
            returning_all::<<A::Entity as EntityTrait>::Model, _, _>(self.query, db).left_future()
        } else {
            async move {
                Err(DbErr::BackendNotSupported {
                    db: db_backend.as_str(),
                    ctx: "INSERT RETURNING",
                })
            }
            .right_future()
        }
    }
}

fn returning_pk<A>(db_backend: DbBackend) -> ReturningClause
where
    A: ActiveModelTrait,
{
    Query::returning().exprs(<A::Entity as EntityTrait>::PrimaryKey::iter().map(|c| {
        c.into_column()
            .select_as(c.into_column().into_returning_expr(db_backend))
    }))
}

/// Decode the primary key returned by [`returning_pk`].
///
/// `sea_query::ReturningClause::Exprs` cannot emit `AS <alias>` clauses, so
/// backends like SQLite name `select_as` expressions after the SQL expression
/// (e.g. `CAST("id" AS INTEGER)`) rather than the column name. Decoding by
/// column position matches the exact order emitted by [`returning_pk`], while
/// `MockRow` and `ProxyRow` keep name-based lookup because both store columns
/// in a `BTreeMap` (lexicographical order rather than `RETURNING` order).
fn decode_returning_pk<A>(row: &QueryResult) -> Result<PrimaryKeyValue<A>, DbErr>
where
    A: ActiveModelTrait,
{
    #[cfg(any(feature = "mock", feature = "proxy"))]
    let decode_by_name = {
        #[allow(unreachable_patterns)]
        match row.row {
            #[cfg(feature = "mock")]
            crate::QueryResultRow::Mock(_) => true,
            #[cfg(feature = "proxy")]
            crate::QueryResultRow::Proxy(_) => true,
            _ => false,
        }
    };
    #[cfg(any(feature = "mock", feature = "proxy"))]
    if decode_by_name {
        use sea_query::Iden;

        let cols = PrimaryKey::<A>::iter()
            .map(|col| col.to_string())
            .collect::<Vec<_>>();
        return row
            .try_get_many("", cols.as_ref())
            .map_err(|_| DbErr::UnpackInsertId);
    }
    row.try_get_many_by_index()
        .map_err(|_| DbErr::UnpackInsertId)
}

#[cfg(test)]
mod tests {
    use crate::{
        DbBackend, DbErr, EntityTrait, MockDatabase, MockExecResult, Set, tests_cfg::cake,
    };
    use pretty_assertions::assert_eq;

    #[macro_rules_attribute::apply(smol_macros::test!)]
    async fn exec_with_returning_no_row() {
        let cheese_cake = cake::ActiveModel {
            id: Set(1),
            name: Set("Cheese Cake".to_owned()),
        };

        let db = MockDatabase::new(DbBackend::Postgres)
            .append_query_results([Vec::<cake::Model>::new()])
            .into_connection();
        assert_eq!(
            cake::Entity::insert(cheese_cake.clone())
                .exec_with_returning(&db)
                .await,
            Err(DbErr::RecordNotInserted)
        );

        let db = MockDatabase::new(DbBackend::MySql)
            .append_exec_results([MockExecResult {
                last_insert_id: 1,
                rows_affected: 1,
            }])
            .append_query_results([Vec::<cake::Model>::new()])
            .into_connection();
        assert_eq!(
            cake::Entity::insert(cheese_cake)
                .exec_with_returning(&db)
                .await,
            Err(DbErr::RecordNotFound(
                "Failed to find inserted item".to_owned()
            ))
        );
    }

    #[cfg(all(
        feature = "sqlx-sqlite",
        feature = "sqlite-use-returning-for-3_35",
        feature = "runtime-tokio"
    ))]
    #[tokio::test]
    async fn returning_pk_with_select_as_sqlite() -> Result<(), DbErr> {
        use crate::query::insert::tests::post;
        use crate::{ConnectionTrait, Database, DbBackend, Schema, Set};

        let db = Database::connect("sqlite::memory:").await?;
        let schema = Schema::new(DbBackend::Sqlite);
        db.execute(&schema.create_table_from_entity(post::Entity))
            .await?;

        let inserted = post::Entity::insert(post::ActiveModel {
            id_primary: Set(1),
            id_secondary: Set(1001),
            title: Set("alpha".to_owned()),
            text: Set("body-1".to_owned()),
        })
        .exec(&db)
        .await?;
        assert_eq!(inserted.last_insert_id, (1, 1001));

        let keys = post::Entity::insert_many([post::ActiveModel {
            id_primary: Set(2),
            id_secondary: Set(1002),
            title: Set("beta".to_owned()),
            text: Set("body-2".to_owned()),
        }])
        .exec_with_returning_keys(&db)
        .await?;
        assert_eq!(keys, vec![(2, 1002)]);

        Ok(())
    }

    #[cfg(feature = "proxy")]
    #[test]
    fn decode_returning_pk_proxy_row_preserves_composite_pk_order() -> Result<(), DbErr> {
        use std::collections::BTreeMap;

        use super::decode_returning_pk;
        use crate::{ProxyRow, QueryResult};

        mod membership {
            use crate as sea_orm;
            use crate::entity::prelude::*;

            #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
            #[sea_orm(table_name = "memberships")]
            pub struct Model {
                #[sea_orm(primary_key, auto_increment = false)]
                pub user_id: i32,
                #[sea_orm(primary_key, auto_increment = false)]
                pub group_id: i32,
            }

            #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
            pub enum Relation {}

            impl ActiveModelBehavior for ActiveModel {}
        }

        // BTreeMap orders "group_id" before "user_id", opposite of PrimaryKey order.
        let row = QueryResult::from(ProxyRow::from(BTreeMap::from([
            ("user_id".to_owned(), 10.into()),
            ("group_id".to_owned(), 20.into()),
        ])));

        let pk = decode_returning_pk::<membership::ActiveModel>(&row)?;
        assert_eq!(pk, (10, 20));

        Ok(())
    }
}
