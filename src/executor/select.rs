use super::{
    consolidate_query_result, consolidate_query_result_chain, consolidate_query_result_quad_star,
    consolidate_query_result_tee,
};
use crate::{
    ConnectionTrait, DbBackend, EntityTrait, FromQueryResult, IdenStatic, PartialModelTrait,
    QueryResult, QuerySelect, Select, SelectA, SelectB, SelectTwo, SelectTwoMany,
    SelectTwoRequired, Statement, StatementBuilder, TryGetableMany, error::*,
};
use futures_util::FutureExt;
#[cfg(feature = "stream")]
use futures_util::StreamExt;
use futures_util::TryFutureExt;

#[cfg(feature = "stream")]
pub use crate::StreamTrait;
#[cfg(feature = "stream")]
use futures_util::Stream;

use sea_query::SelectStatement;
use std::{future::Future, marker::PhantomData};

mod five;
mod four;
mod six;
mod three;

#[cfg(feature = "with-json")]
use crate::JsonValue;

#[cfg(all(not(feature = "sync"), feature = "stream"))]
type PinBoxStream<'b, S> = std::pin::Pin<Box<dyn Stream<Item = Result<S, DbErr>> + 'b + Send>>;
#[cfg(feature = "sync")]
type PinBoxStream<'b, S> = Box<dyn Iterator<Item = Result<S, DbErr>> + 'b + Send>;

/// The error returned by the `require_one` family when a query that must match a
/// row matches none.
fn record_not_found() -> DbErr {
    DbErr::RecordNotFound("None of the models match the query".to_owned())
}

/// A ready-to-execute `SELECT` query backed by a [`SelectStatement`]. The
/// type parameter `S` (a [`SelectorTrait`]) determines what each row is
/// decoded into. Build one via
/// [`Select::into_model`](crate::Select::into_model) or
/// [`Select::into_partial_model`](crate::Select::into_partial_model), then
/// call `.one(db)` / `.all(db)` / `.paginate(db, n)`.
#[derive(Clone, Debug)]
pub struct Selector<S>
where
    S: SelectorTrait,
{
    pub(crate) query: SelectStatement,
    pub(crate) persistent: bool,
    selector: PhantomData<S>,
}

/// Like [`Selector`] but executes a raw [`Statement`] (e.g. built with the
/// [`raw_sql!`](crate::raw_sql) macro) instead of a `sea_query` query.
#[derive(Clone, Debug)]
pub struct SelectorRaw<S>
where
    S: SelectorTrait,
{
    pub(crate) stmt: Statement,
    pub(super) selector: PhantomData<S>,
}

/// Decodes one row of a [`Selector`] / [`SelectorRaw`] result into a value of
/// type [`Item`](Self::Item). Implemented by the `SelectModel*` types below;
/// you usually never name this trait directly.
pub trait SelectorTrait {
    /// Type produced for each row.
    type Item: Sized;

    /// Decode one row.
    fn from_raw_query_result(res: QueryResult) -> Result<Self::Item, DbErr>;
}

/// [`SelectorTrait`] adapter that decodes each row as a tuple `T` whose
/// columns are addressed by the iden enum `C` (rather than positionally).
#[derive(Debug)]
pub struct SelectGetableValue<T, C>
where
    T: TryGetableMany,
    C: strum::IntoEnumIterator + sea_query::Iden,
{
    columns: PhantomData<C>,
    model: PhantomData<T>,
}

/// [`SelectorTrait`] adapter that decodes each row positionally into the
/// tuple type `T`.
#[derive(Debug)]
pub struct SelectGetableTuple<T>
where
    T: TryGetableMany,
{
    model: PhantomData<T>,
}

/// [`SelectorTrait`] for a query that yields a single model per row.
#[derive(Debug)]
pub struct SelectModel<M>
where
    M: FromQueryResult,
{
    model: PhantomData<M>,
}

/// [`SelectorTrait`] for a join that yields `(M, Option<N>)` per row — the
/// right side is `None` for outer-join rows with no match.
#[derive(Clone, Debug)]
pub struct SelectTwoModel<M, N>
where
    M: FromQueryResult,
    N: FromQueryResult,
{
    model: PhantomData<(M, N)>,
}

/// [`SelectorTrait`] for a join that yields `(M, N)` per row (both sides
/// required, e.g. an inner join).
#[derive(Clone, Debug)]
pub struct SelectTwoRequiredModel<M, N>
where
    M: FromQueryResult,
    N: FromQueryResult,
{
    model: PhantomData<(M, N)>,
}

/// [`SelectorTrait`] for a three-way join that yields `(M, Option<N>, Option<O>)`.
#[derive(Clone, Debug)]
pub struct SelectThreeModel<M, N, O>
where
    M: FromQueryResult,
    N: FromQueryResult,
    O: FromQueryResult,
{
    model: PhantomData<(M, N, O)>,
}

/// [`SelectorTrait`] for a four-way join that yields
/// `(M, Option<N>, Option<O>, Option<P>)`.
#[derive(Clone, Debug)]
pub struct SelectFourModel<M, N, O, P>
where
    M: FromQueryResult,
    N: FromQueryResult,
    O: FromQueryResult,
    P: FromQueryResult,
{
    model: PhantomData<(M, N, O, P)>,
}

/// [`SelectorTrait`] for a five-way join that yields
/// `(M, Option<N>, Option<O>, Option<P>, Option<Q>)`.
#[derive(Clone, Debug)]
pub struct SelectFiveModel<M, N, O, P, Q>
where
    M: FromQueryResult,
    N: FromQueryResult,
    O: FromQueryResult,
    P: FromQueryResult,
    Q: FromQueryResult,
{
    model: PhantomData<(M, N, O, P, Q)>,
}

/// [`SelectorTrait`] for a six-way join that yields
/// `(M, Option<N>, Option<O>, Option<P>, Option<Q>, Option<R>)`.
#[derive(Clone, Debug)]
pub struct SelectSixModel<M, N, O, P, Q, R>
where
    M: FromQueryResult,
    N: FromQueryResult,
    O: FromQueryResult,
    P: FromQueryResult,
    Q: FromQueryResult,
    R: FromQueryResult,
{
    model: PhantomData<(M, N, O, P, Q, R)>,
}

impl<T, C> Default for SelectGetableValue<T, C>
where
    T: TryGetableMany,
    C: strum::IntoEnumIterator + sea_query::Iden,
{
    fn default() -> Self {
        Self {
            columns: PhantomData,
            model: PhantomData,
        }
    }
}

impl<T, C> SelectorTrait for SelectGetableValue<T, C>
where
    T: TryGetableMany,
    C: strum::IntoEnumIterator + sea_query::Iden,
{
    type Item = T;

    fn from_raw_query_result(res: QueryResult) -> Result<Self::Item, DbErr> {
        let cols: Vec<String> = C::iter().map(|col| col.to_string()).collect();
        T::try_get_many(&res, "", &cols).map_err(Into::into)
    }
}

impl<T> SelectorTrait for SelectGetableTuple<T>
where
    T: TryGetableMany,
{
    type Item = T;

    fn from_raw_query_result(res: QueryResult) -> Result<Self::Item, DbErr> {
        T::try_get_many_by_index(&res).map_err(Into::into)
    }
}

impl<M> SelectorTrait for SelectModel<M>
where
    M: FromQueryResult + Sized,
{
    type Item = M;

    fn from_raw_query_result(res: QueryResult) -> Result<Self::Item, DbErr> {
        M::from_query_result(&res, "")
    }
}

impl<M, N> SelectorTrait for SelectTwoModel<M, N>
where
    M: FromQueryResult + Sized,
    N: FromQueryResult + Sized,
{
    type Item = (M, Option<N>);

    fn from_raw_query_result(res: QueryResult) -> Result<Self::Item, DbErr> {
        Ok((
            M::from_query_result(&res, SelectA.as_str())?,
            N::from_query_result_optional(&res, SelectB.as_str())?,
        ))
    }
}

impl<M, N> SelectorTrait for SelectTwoRequiredModel<M, N>
where
    M: FromQueryResult + Sized,
    N: FromQueryResult + Sized,
{
    type Item = (M, N);

    fn from_raw_query_result(res: QueryResult) -> Result<Self::Item, DbErr> {
        Ok((
            M::from_query_result(&res, SelectA.as_str())?,
            N::from_query_result(&res, SelectB.as_str())?,
        ))
    }
}

impl<E> Select<E>
where
    E: EntityTrait,
{
    /// Set whether SQLx should retain this query's prepared statement.
    ///
    /// Finish building the query before calling this method. The returned
    /// [`Selector`] supports `.one()`, `.all()`, `.stream()`, and `.paginate()`.
    /// See [`Statement::persistent`] for backend behavior.
    ///
    /// ```
    /// use sea_orm::{DbBackend, entity::*, query::*, tests_cfg::cake};
    ///
    /// let query = cake::Entity::find()
    ///     .filter(cake::Column::Id.eq(1))
    ///     .persistent(false);
    /// assert!(!query.into_statement(DbBackend::Postgres).persistent);
    /// ```
    pub fn persistent(self, persistent: bool) -> Selector<SelectModel<E::Model>> {
        self.into_model().persistent(persistent)
    }

    /// Perform a Select operation on a Model using a [Statement]
    #[allow(clippy::wrong_self_convention)]
    pub fn from_raw_sql(self, stmt: Statement) -> SelectorRaw<SelectModel<E::Model>> {
        SelectorRaw {
            stmt,
            selector: PhantomData,
        }
    }

    /// Return a [Selector] from `Self` that wraps a [SelectModel]
    pub fn into_model<M>(self) -> Selector<SelectModel<M>>
    where
        M: FromQueryResult,
    {
        Selector {
            query: self.query,
            persistent: true,
            selector: PhantomData,
        }
    }

    /// Return a [Selector] from `Self` that wraps a [SelectModel] with a [PartialModel](PartialModelTrait)
    ///
    /// ```
    /// # #[cfg(feature = "macros")]
    /// # {
    /// use sea_orm::{
    ///     entity::*,
    ///     query::*,
    ///     tests_cfg::cake::{self, Entity as Cake},
    ///     DbBackend, DerivePartialModel,
    /// };
    /// use sea_query::{Expr, Func, SimpleExpr};
    ///
    /// #[derive(DerivePartialModel)]
    /// #[sea_orm(entity = "Cake")]
    /// struct PartialCake {
    ///     name: String,
    ///     #[sea_orm(
    ///         from_expr = r#"SimpleExpr::FunctionCall(Func::upper(Expr::col((Cake, cake::Column::Name))))"#
    ///     )]
    ///     name_upper: String,
    /// }
    ///
    /// assert_eq!(
    ///     cake::Entity::find()
    ///         .into_partial_model::<PartialCake>()
    ///         .into_statement(DbBackend::Sqlite)
    ///         .to_string(),
    ///     r#"SELECT "cake"."name" AS "name", UPPER("cake"."name") AS "name_upper" FROM "cake""#
    /// );
    /// # }
    /// ```
    pub fn into_partial_model<M>(self) -> Selector<SelectModel<M>>
    where
        M: PartialModelTrait,
    {
        M::select_cols(QuerySelect::select_only(self)).into_model::<M>()
    }

    /// Get a selectable Model as a [JsonValue] for SQL JSON operations
    #[cfg(feature = "with-json")]
    pub fn into_json(self) -> Selector<SelectModel<JsonValue>> {
        Selector {
            query: self.query,
            persistent: true,
            selector: PhantomData,
        }
    }

    /// ```
    /// # use sea_orm::{error::*, tests_cfg::*, *};
    /// #
    /// # #[macro_rules_attribute::apply(smol_macros::main!)]
    /// # #[cfg(all(feature = "mock", feature = "macros"))]
    /// # async fn main() -> Result<(), DbErr> {
    /// #
    /// # let db = MockDatabase::new(DbBackend::Postgres)
    /// #     .append_query_results([[
    /// #         maplit::btreemap! {
    /// #             "cake_name" => Into::<Value>::into("Chocolate Forest"),
    /// #         },
    /// #         maplit::btreemap! {
    /// #             "cake_name" => Into::<Value>::into("New York Cheese"),
    /// #         },
    /// #     ]])
    /// #     .into_connection();
    /// #
    /// use sea_orm::{DeriveColumn, EnumIter, entity::*, query::*, tests_cfg::cake};
    ///
    /// #[derive(Copy, Clone, Debug, EnumIter, DeriveColumn)]
    /// enum QueryAs {
    ///     CakeName,
    /// }
    ///
    /// let res: Vec<String> = cake::Entity::find()
    ///     .select_only()
    ///     .column_as(cake::Column::Name, QueryAs::CakeName)
    ///     .into_values::<_, QueryAs>()
    ///     .all(&db)
    ///     .await?;
    ///
    /// assert_eq!(
    ///     res,
    ///     ["Chocolate Forest".to_owned(), "New York Cheese".to_owned()]
    /// );
    ///
    /// assert_eq!(
    ///     db.into_transaction_log(),
    ///     [Transaction::from_sql_and_values(
    ///         DbBackend::Postgres,
    ///         r#"SELECT "cake"."name" AS "cake_name" FROM "cake""#,
    ///         []
    ///     )]
    /// );
    /// #
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// ```
    /// # use sea_orm::{error::*, tests_cfg::*, *};
    /// #
    /// # #[macro_rules_attribute::apply(smol_macros::main!)]
    /// # #[cfg(all(feature = "mock", feature = "macros"))]
    /// # async fn main() -> Result<(), DbErr> {
    /// #
    /// # let db = MockDatabase::new(DbBackend::Postgres)
    /// #     .append_query_results([[
    /// #         maplit::btreemap! {
    /// #             "cake_name" => Into::<Value>::into("Chocolate Forest"),
    /// #             "num_of_cakes" => Into::<Value>::into(2i64),
    /// #         },
    /// #     ]])
    /// #     .into_connection();
    /// #
    /// use sea_orm::{DeriveColumn, EnumIter, entity::*, query::*, tests_cfg::cake};
    ///
    /// #[derive(Copy, Clone, Debug, EnumIter, DeriveColumn)]
    /// enum QueryAs {
    ///     CakeName,
    ///     NumOfCakes,
    /// }
    ///
    /// let res: Vec<(String, i64)> = cake::Entity::find()
    ///     .select_only()
    ///     .column_as(cake::Column::Name, QueryAs::CakeName)
    ///     .column_as(cake::Column::Id.count(), QueryAs::NumOfCakes)
    ///     .group_by(cake::Column::Name)
    ///     .into_values::<_, QueryAs>()
    ///     .all(&db)
    ///     .await?;
    ///
    /// assert_eq!(res, [("Chocolate Forest".to_owned(), 2i64)]);
    ///
    /// assert_eq!(
    ///     db.into_transaction_log(),
    ///     [Transaction::from_sql_and_values(
    ///         DbBackend::Postgres,
    ///         [
    ///             r#"SELECT "cake"."name" AS "cake_name", COUNT("cake"."id") AS "num_of_cakes""#,
    ///             r#"FROM "cake" GROUP BY "cake"."name""#,
    ///         ]
    ///         .join(" ")
    ///         .as_str(),
    ///         []
    ///     )]
    /// );
    /// #
    /// # Ok(())
    /// # }
    /// ```
    pub fn into_values<T, C>(self) -> Selector<SelectGetableValue<T, C>>
    where
        T: TryGetableMany,
        C: strum::IntoEnumIterator + sea_query::Iden,
    {
        Selector {
            query: self.query,
            persistent: true,
            selector: PhantomData,
        }
    }

    /// ```
    /// # use sea_orm::{error::*, tests_cfg::*, *};
    /// #
    /// # #[macro_rules_attribute::apply(smol_macros::main!)]
    /// # #[cfg(all(feature = "mock", feature = "macros"))]
    /// # async fn main() -> Result<(), DbErr> {
    /// #
    /// # let db = MockDatabase::new(DbBackend::Postgres)
    /// #     .append_query_results(vec![vec![
    /// #         maplit::btreemap! {
    /// #             "cake_name" => Into::<Value>::into("Chocolate Forest"),
    /// #         },
    /// #         maplit::btreemap! {
    /// #             "cake_name" => Into::<Value>::into("New York Cheese"),
    /// #         },
    /// #     ]])
    /// #     .into_connection();
    /// #
    /// use sea_orm::{entity::*, query::*, tests_cfg::cake};
    ///
    /// let res: Vec<String> = cake::Entity::find()
    ///     .select_only()
    ///     .column(cake::Column::Name)
    ///     .into_tuple()
    ///     .all(&db)
    ///     .await?;
    ///
    /// assert_eq!(
    ///     res,
    ///     vec!["Chocolate Forest".to_owned(), "New York Cheese".to_owned()]
    /// );
    ///
    /// assert_eq!(
    ///     db.into_transaction_log(),
    ///     vec![Transaction::from_sql_and_values(
    ///         DbBackend::Postgres,
    ///         r#"SELECT "cake"."name" FROM "cake""#,
    ///         vec![]
    ///     )]
    /// );
    /// #
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// ```
    /// # use sea_orm::{error::*, tests_cfg::*, *};
    /// #
    /// # #[macro_rules_attribute::apply(smol_macros::main!)]
    /// # #[cfg(all(feature = "mock", feature = "macros"))]
    /// # async fn main() -> Result<(), DbErr> {
    /// #
    /// # let db = MockDatabase::new(DbBackend::Postgres)
    /// #     .append_query_results(vec![vec![
    /// #         maplit::btreemap! {
    /// #             "cake_name" => Into::<Value>::into("Chocolate Forest"),
    /// #             "num_of_cakes" => Into::<Value>::into(2i64),
    /// #         },
    /// #     ]])
    /// #     .into_connection();
    /// #
    /// use sea_orm::{entity::*, query::*, tests_cfg::cake};
    ///
    /// let res: Vec<(String, i64)> = cake::Entity::find()
    ///     .select_only()
    ///     .column(cake::Column::Name)
    ///     .column(cake::Column::Id)
    ///     .group_by(cake::Column::Name)
    ///     .into_tuple()
    ///     .all(&db)
    ///     .await?;
    ///
    /// assert_eq!(res, vec![("Chocolate Forest".to_owned(), 2i64)]);
    ///
    /// assert_eq!(
    ///     db.into_transaction_log(),
    ///     vec![Transaction::from_sql_and_values(
    ///         DbBackend::Postgres,
    ///         vec![
    ///             r#"SELECT "cake"."name", "cake"."id""#,
    ///             r#"FROM "cake" GROUP BY "cake"."name""#,
    ///         ]
    ///         .join(" ")
    ///         .as_str(),
    ///         vec![]
    ///     )]
    /// );
    /// #
    /// # Ok(())
    /// # }
    /// ```
    pub fn into_tuple<T>(self) -> Selector<SelectGetableTuple<T>>
    where
        T: TryGetableMany,
    {
        Selector {
            query: self.query,
            persistent: true,
            selector: PhantomData,
        }
    }

    /// Get one Model from the SELECT query
    pub fn one<C>(self, db: &C) -> impl Future<Output = Result<Option<E::Model>, DbErr>>
    where
        C: ConnectionTrait,
    {
        self.into_model().one(db)
    }

    /// Get exactly one Model from the SELECT query, returning
    /// [`DbErr::RecordNotFound`] when nothing matches. The non-optional
    /// counterpart to [`one`](Self::one): use it when a missing row is an error,
    /// so the call site can use `?` instead of unwrapping an `Option`.
    ///
    /// ```
    /// # use sea_orm::{error::*, tests_cfg::*, *};
    /// #
    /// # #[macro_rules_attribute::apply(smol_macros::main!)]
    /// # #[cfg(feature = "mock")]
    /// # async fn main() -> Result<(), DbErr> {
    /// #
    /// # let db = MockDatabase::new(DbBackend::Postgres)
    /// #     .append_query_results([
    /// #         vec![cake::Model {
    /// #             id: 1,
    /// #             name: "New York Cheese".to_owned(),
    /// #         }],
    /// #         vec![],
    /// #     ])
    /// #     .into_connection();
    /// #
    /// use sea_orm::{entity::*, tests_cfg::cake};
    ///
    /// // A matching row is returned directly — no `Option` to unwrap.
    /// let cake = cake::Entity::find_by_id(1).require_one(&db).await?;
    /// assert_eq!(cake.name, "New York Cheese");
    ///
    /// // No matching row is a `RecordNotFound` error.
    /// assert!(matches!(
    ///     cake::Entity::find_by_id(2).require_one(&db).await,
    ///     Err(DbErr::RecordNotFound(_))
    /// ));
    /// #
    /// # Ok(())
    /// # }
    /// ```
    pub fn require_one<C>(self, db: &C) -> impl Future<Output = Result<E::Model, DbErr>>
    where
        C: ConnectionTrait,
    {
        self.into_model().require_one(db)
    }

    /// Get all Models from the SELECT query
    pub fn all<C>(self, db: &C) -> impl Future<Output = Result<Vec<E::Model>, DbErr>>
    where
        C: ConnectionTrait,
    {
        self.into_model().all(db)
    }

    /// Stream the results of a SELECT operation on a Model
    #[cfg(feature = "stream")]
    pub fn stream<'a: 'b, 'b, C>(
        self,
        db: &'a C,
    ) -> impl Future<Output = Result<PinBoxStream<'b, E::Model>, DbErr>>
    where
        C: ConnectionTrait + StreamTrait + Send,
    {
        self.into_model().stream(db)
    }

    /// Stream the result of the operation with PartialModel
    #[cfg(feature = "stream")]
    pub fn stream_partial_model<'a: 'b, 'b, C, M>(
        self,
        db: &'a C,
    ) -> impl Future<Output = Result<PinBoxStream<'b, M>, DbErr>>
    where
        C: ConnectionTrait + StreamTrait + Send,
        M: PartialModelTrait + Send + 'b,
    {
        self.into_partial_model().stream(db)
    }
}

impl<E, F> SelectTwo<E, F>
where
    E: EntityTrait,
    F: EntityTrait,
{
    /// Perform a conversion into a [SelectTwoModel]
    pub fn into_model<M, N>(self) -> Selector<SelectTwoModel<M, N>>
    where
        M: FromQueryResult,
        N: FromQueryResult,
    {
        Selector {
            query: self.query,
            persistent: true,
            selector: PhantomData,
        }
    }

    /// Perform a conversion into a [SelectTwoModel] with [PartialModel](PartialModelTrait)
    pub fn into_partial_model<M, N>(self) -> Selector<SelectTwoModel<M, N>>
    where
        M: PartialModelTrait,
        N: PartialModelTrait,
    {
        let select = QuerySelect::select_only(self);
        let select = M::select_cols(select);
        let select = N::select_cols(select);
        select.into_model::<M, N>()
    }

    /// Convert the Models into JsonValue
    #[cfg(feature = "with-json")]
    pub fn into_json(self) -> Selector<SelectTwoModel<JsonValue, JsonValue>> {
        Selector {
            query: self.query,
            persistent: true,
            selector: PhantomData,
        }
    }

    /// Get one Model from the Select query
    #[expect(clippy::type_complexity)]
    pub fn one<C>(
        self,
        db: &C,
    ) -> impl Future<Output = Result<Option<(E::Model, Option<F::Model>)>, DbErr>>
    where
        C: ConnectionTrait,
    {
        self.into_model().one(db)
    }

    /// Get exactly one row from the Select query, returning
    /// [`DbErr::RecordNotFound`] when nothing matches. The non-optional
    /// counterpart to [`one`](Self::one).
    pub fn require_one<C>(
        self,
        db: &C,
    ) -> impl Future<Output = Result<(E::Model, Option<F::Model>), DbErr>>
    where
        C: ConnectionTrait,
    {
        self.into_model().require_one(db)
    }

    /// Get all Models from the Select query
    #[expect(clippy::type_complexity)]
    pub fn all<C>(
        self,
        db: &C,
    ) -> impl Future<Output = Result<Vec<(E::Model, Option<F::Model>)>, DbErr>>
    where
        C: ConnectionTrait,
    {
        self.into_model().all(db)
    }

    /// Stream the results of a Select operation on a Model
    #[cfg(feature = "stream")]
    #[expect(clippy::type_complexity)]
    pub fn stream<'a: 'b, 'b, C>(
        self,
        db: &'a C,
    ) -> impl Future<Output = Result<PinBoxStream<'b, (E::Model, Option<F::Model>)>, DbErr>>
    where
        C: ConnectionTrait + StreamTrait + Send,
    {
        self.into_model().stream(db)
    }

    /// Stream the result of the operation with PartialModel
    #[cfg(feature = "stream")]
    pub fn stream_partial_model<'a: 'b, 'b, C, M, N>(
        self,
        db: &'a C,
    ) -> impl Future<Output = Result<PinBoxStream<'b, (M, Option<N>)>, DbErr>>
    where
        C: ConnectionTrait + StreamTrait + Send,
        M: PartialModelTrait + Send + 'b,
        N: PartialModelTrait + Send + 'b,
    {
        self.into_partial_model().stream(db)
    }
}

impl<E, F> SelectTwoMany<E, F>
where
    E: EntityTrait,
    F: EntityTrait,
{
    /// Performs a conversion to [Selector]
    fn into_model<M, N>(self) -> Selector<SelectTwoModel<M, N>>
    where
        M: FromQueryResult,
        N: FromQueryResult,
    {
        Selector {
            query: self.query,
            persistent: true,
            selector: PhantomData,
        }
    }

    /// Run the select and return all matching parent models, each paired
    /// with its related models (rows are deduplicated and grouped by left
    /// model).
    ///
    /// > `SelectTwoMany::one()` method has been dropped (#486)
    /// >
    /// > You can get `(Entity, Vec<relatedEntity>)` by first querying a single model from Entity,
    /// > then use [`ModelTrait::find_related`](crate::ModelTrait::find_related) on the model.
    /// >
    /// > See <https://www.sea-ql.org/SeaORM/docs/basic-crud/select#lazy-loading> for details.
    #[expect(clippy::type_complexity)]
    pub fn all<C>(
        self,
        db: &C,
    ) -> impl Future<Output = Result<Vec<(E::Model, Vec<F::Model>)>, DbErr>>
    where
        C: ConnectionTrait,
    {
        TryFutureExt::map_ok(self.into_model().all(db), consolidate_query_result::<E, F>)
    }

    // pub fn paginate()
    // we could not implement paginate easily, if the number of children for a
    // parent is larger than one page, then we will end up splitting it in two pages
    // so the correct way is actually perform query in two stages
    // paginate the parent model and then populate the children

    // pub fn count()
    // we should only count the number of items of the parent model
}

impl<E, F> SelectTwoRequired<E, F>
where
    E: EntityTrait,
    F: EntityTrait,
{
    /// Perform a conversion into a [SelectTwoRequiredModel]
    pub fn into_model<M, N>(self) -> Selector<SelectTwoRequiredModel<M, N>>
    where
        M: FromQueryResult,
        N: FromQueryResult,
    {
        Selector {
            query: self.query,
            persistent: true,
            selector: PhantomData,
        }
    }

    /// Perform a conversion into a [SelectTwoRequiredModel] with [PartialModel](PartialModelTrait)
    pub fn into_partial_model<M, N>(self) -> Selector<SelectTwoRequiredModel<M, N>>
    where
        M: PartialModelTrait,
        N: PartialModelTrait,
    {
        let select = QuerySelect::select_only(self);
        let select = M::select_cols(select);
        let select = N::select_cols(select);
        select.into_model::<M, N>()
    }

    /// Convert the Models into JsonValue
    #[cfg(feature = "with-json")]
    pub fn into_json(self) -> Selector<SelectTwoRequiredModel<JsonValue, JsonValue>> {
        Selector {
            query: self.query,
            persistent: true,
            selector: PhantomData,
        }
    }

    /// Get one Model from the Select query
    #[expect(clippy::type_complexity)]
    pub fn one<C>(self, db: &C) -> impl Future<Output = Result<Option<(E::Model, F::Model)>, DbErr>>
    where
        C: ConnectionTrait,
    {
        self.into_model().one(db)
    }

    /// Get exactly one row from the Select query, returning
    /// [`DbErr::RecordNotFound`] when nothing matches. The non-optional
    /// counterpart to [`one`](Self::one).
    pub fn require_one<C>(self, db: &C) -> impl Future<Output = Result<(E::Model, F::Model), DbErr>>
    where
        C: ConnectionTrait,
    {
        self.into_model().require_one(db)
    }

    /// Get all Models from the Select query
    #[expect(clippy::type_complexity)]
    pub fn all<C>(self, db: &C) -> impl Future<Output = Result<Vec<(E::Model, F::Model)>, DbErr>>
    where
        C: ConnectionTrait,
    {
        self.into_model().all(db)
    }

    /// Stream the results of a Select operation on a Model
    #[cfg(feature = "stream")]
    #[expect(clippy::type_complexity)]
    pub fn stream<'a: 'b, 'b, C>(
        self,
        db: &'a C,
    ) -> impl Future<Output = Result<PinBoxStream<'b, (E::Model, F::Model)>, DbErr>>
    where
        C: ConnectionTrait + StreamTrait + Send,
    {
        self.into_model().stream(db)
    }

    /// Stream the result of the operation with PartialModel
    #[cfg(feature = "stream")]
    pub fn stream_partial_model<'a: 'b, 'b, C, M, N>(
        self,
        db: &'a C,
    ) -> impl Future<Output = Result<PinBoxStream<'b, (M, N)>, DbErr>>
    where
        C: ConnectionTrait + StreamTrait + Send,
        M: PartialModelTrait + Send + 'b,
        N: PartialModelTrait + Send + 'b,
    {
        self.into_partial_model().stream(db)
    }
}

impl<S> Selector<S>
where
    S: SelectorTrait,
{
    /// Set whether SQLx should retain this query's prepared statement.
    /// See [`Statement::persistent`] for backend behavior.
    pub fn persistent(mut self, persistent: bool) -> Self {
        self.persistent = persistent;
        self
    }

    /// Get the SQL statement
    pub fn into_statement(self, builder: DbBackend) -> Statement {
        builder.build(&self.query).persistent(self.persistent)
    }

    /// Get an item from the Select query
    pub fn one<C>(mut self, db: &C) -> impl Future<Output = Result<Option<S::Item>, DbErr>>
    where
        C: ConnectionTrait,
    {
        self.query.limit(1);
        async move {
            let row = db
                .query_one(&self.query.persistent(self.persistent))
                .await?;
            row.map(S::from_raw_query_result).transpose()
        }
    }

    /// Get exactly one item from the Select query, returning
    /// [`DbErr::RecordNotFound`] when no row matches.
    ///
    /// This is the non-optional counterpart to [`one`](Self::one): reach for it
    /// when a missing row is an error rather than an expected `None`, so the
    /// call site can use `?` instead of unwrapping an `Option`.
    pub fn require_one<C>(self, db: &C) -> impl Future<Output = Result<S::Item, DbErr>>
    where
        C: ConnectionTrait,
    {
        let task = self.one(db);
        let convert = |result: Result<Option<S::Item>, DbErr>| result?.ok_or(record_not_found());
        #[cfg(not(feature = "sync"))]
        {
            FutureExt::map(task, convert)
        }
        #[cfg(feature = "sync")]
        convert(task)
    }

    /// Get all items from the Select query
    pub fn all<C>(self, db: &C) -> impl Future<Output = Result<Vec<S::Item>, DbErr>>
    where
        C: ConnectionTrait,
    {
        #[cfg(not(feature = "sync"))]
        {
            use futures_util::{StreamExt, TryStreamExt};

            db.query_stream(self.query, self.persistent)
                .map(|row| row.and_then(S::from_raw_query_result))
                .try_collect()
                .fuse()
        }
        #[cfg(feature = "sync")]
        db.query_all(&self.query.persistent(self.persistent))?
            .into_iter()
            .map(S::from_raw_query_result)
            .collect()
    }

    /// Stream the results of the Select operation
    #[cfg(feature = "stream")]
    pub fn stream<'a: 'b, 'b, C>(
        self,
        db: &'a C,
    ) -> impl Future<Output = Result<PinBoxStream<'b, S::Item>, DbErr>>
    where
        C: ConnectionTrait + StreamTrait + Send,
        S: 'b,
        S::Item: Send,
    {
        TryFutureExt::map_ok(
            db.stream(&self.query.persistent(self.persistent)),
            |stream| {
                Box::pin(stream.map(|row| row.and_then(S::from_raw_query_result)))
                    as PinBoxStream<'b, S::Item>
            },
        )
    }
}

impl<S> SelectorRaw<S>
where
    S: SelectorTrait,
{
    /// Set whether SQLx should retain this query's prepared statement.
    /// See [`Statement::persistent`] for backend behavior.
    pub fn persistent(mut self, persistent: bool) -> Self {
        self.stmt.persistent = persistent;
        self
    }

    /// Select a custom Model from a raw SQL [Statement].
    pub fn from_statement<M>(stmt: Statement) -> SelectorRaw<SelectModel<M>>
    where
        M: FromQueryResult,
    {
        SelectorRaw {
            stmt,
            selector: PhantomData,
        }
    }

    /// ```
    /// # use sea_orm::{error::*, tests_cfg::*, *};
    /// #
    /// # #[macro_rules_attribute::apply(smol_macros::main!)]
    /// # #[cfg(feature = "mock")]
    /// # async fn main() -> Result<(), DbErr> {
    /// #
    /// # let db = MockDatabase::new(DbBackend::Postgres)
    /// #     .append_query_results([[
    /// #         maplit::btreemap! {
    /// #             "name" => Into::<Value>::into("Chocolate Forest"),
    /// #             "num_of_cakes" => Into::<Value>::into(1),
    /// #         },
    /// #         maplit::btreemap! {
    /// #             "name" => Into::<Value>::into("New York Cheese"),
    /// #             "num_of_cakes" => Into::<Value>::into(1),
    /// #         },
    /// #     ]])
    /// #     .into_connection();
    /// #
    /// use sea_orm::{FromQueryResult, entity::*, query::*, tests_cfg::cake};
    ///
    /// #[derive(Debug, PartialEq, FromQueryResult)]
    /// struct SelectResult {
    ///     name: String,
    ///     num_of_cakes: i32,
    /// }
    ///
    /// let res: Vec<SelectResult> = cake::Entity::find()
    ///     .from_raw_sql(Statement::from_sql_and_values(
    ///         DbBackend::Postgres,
    ///         r#"SELECT "cake"."name", count("cake"."id") AS "num_of_cakes" FROM "cake""#,
    ///         [],
    ///     ))
    ///     .into_model::<SelectResult>()
    ///     .all(&db)
    ///     .await?;
    ///
    /// assert_eq!(
    ///     res,
    ///     [
    ///         SelectResult {
    ///             name: "Chocolate Forest".to_owned(),
    ///             num_of_cakes: 1,
    ///         },
    ///         SelectResult {
    ///             name: "New York Cheese".to_owned(),
    ///             num_of_cakes: 1,
    ///         },
    ///     ]
    /// );
    ///
    /// assert_eq!(
    ///     db.into_transaction_log(),
    ///     [Transaction::from_sql_and_values(
    ///         DbBackend::Postgres,
    ///         r#"SELECT "cake"."name", count("cake"."id") AS "num_of_cakes" FROM "cake""#,
    ///         []
    ///     ),]
    /// );
    /// #
    /// # Ok(())
    /// # }
    /// ```
    pub fn into_model<M>(self) -> SelectorRaw<SelectModel<M>>
    where
        M: FromQueryResult,
    {
        SelectorRaw {
            stmt: self.stmt,
            selector: PhantomData,
        }
    }

    /// ```
    /// # use sea_orm::{error::*, tests_cfg::*, *};
    /// #
    /// # #[macro_rules_attribute::apply(smol_macros::main!)]
    /// # #[cfg(feature = "mock")]
    /// # async fn main() -> Result<(), DbErr> {
    /// #
    /// # let db = MockDatabase::new(DbBackend::Postgres)
    /// #     .append_query_results([[
    /// #         maplit::btreemap! {
    /// #             "name" => Into::<Value>::into("Chocolate Forest"),
    /// #             "num_of_cakes" => Into::<Value>::into(1),
    /// #         },
    /// #         maplit::btreemap! {
    /// #             "name" => Into::<Value>::into("New York Cheese"),
    /// #             "num_of_cakes" => Into::<Value>::into(1),
    /// #         },
    /// #     ]])
    /// #     .into_connection();
    /// #
    /// use sea_orm::{entity::*, query::*, tests_cfg::cake};
    ///
    /// let res: Vec<serde_json::Value> = cake::Entity::find().from_raw_sql(
    ///     Statement::from_sql_and_values(
    ///         DbBackend::Postgres, r#"SELECT "cake"."id", "cake"."name" FROM "cake""#, []
    ///     )
    /// )
    /// .into_json()
    /// .all(&db)
    /// .await?;
    ///
    /// assert_eq!(
    ///     res,
    ///     [
    ///         serde_json::json!({
    ///             "name": "Chocolate Forest",
    ///             "num_of_cakes": 1,
    ///         }),
    ///         serde_json::json!({
    ///             "name": "New York Cheese",
    ///             "num_of_cakes": 1,
    ///         }),
    ///     ]
    /// );
    ///
    /// assert_eq!(
    ///     db.into_transaction_log(),
    ///     [
    ///     Transaction::from_sql_and_values(
    ///             DbBackend::Postgres, r#"SELECT "cake"."id", "cake"."name" FROM "cake""#, []
    ///     ),
    /// ]);
    /// #
    /// # Ok(())
    /// # }
    /// ```
    #[cfg(feature = "with-json")]
    pub fn into_json(self) -> SelectorRaw<SelectModel<JsonValue>> {
        SelectorRaw {
            stmt: self.stmt,
            selector: PhantomData,
        }
    }

    /// Get the SQL statement
    pub fn into_statement(self) -> Statement {
        self.stmt
    }

    /// Get an item from the Select query
    /// ```
    /// # use sea_orm::{error::*, tests_cfg::*, *};
    /// #
    /// # #[macro_rules_attribute::apply(smol_macros::main!)]
    /// # #[cfg(feature = "mock")]
    /// # async fn main() -> Result<(), DbErr> {
    /// #
    /// # let db = MockDatabase::new(DbBackend::Postgres)
    /// #     .append_query_results([
    /// #         [cake::Model {
    /// #             id: 1,
    /// #             name: "Cake".to_owned(),
    /// #         }],
    /// #     ])
    /// #     .into_connection();
    /// #
    /// use sea_orm::{entity::*, query::*, raw_sql, tests_cfg::cake};
    ///
    /// let id = 1;
    ///
    /// let _: Option<cake::Model> = cake::Entity::find()
    ///     .from_raw_sql(raw_sql!(
    ///         Postgres,
    ///         r#"SELECT "cake"."id", "cake"."name" FROM "cake" WHERE "id" = {id}"#
    ///     ))
    ///     .one(&db)
    ///     .await?;
    ///
    /// assert_eq!(
    ///     db.into_transaction_log(),
    ///     [Transaction::from_sql_and_values(
    ///         DbBackend::Postgres,
    ///         r#"SELECT "cake"."id", "cake"."name" FROM "cake" WHERE "id" = $1"#,
    ///         [1.into()]
    ///     ),]
    /// );
    /// #
    /// # Ok(())
    /// # }
    /// ```
    pub fn one<C>(self, db: &C) -> impl Future<Output = Result<Option<S::Item>, DbErr>>
    where
        C: ConnectionTrait,
    {
        let task = db.query_one_raw(self.stmt);
        let convert = |result: Result<Option<QueryResult>, DbErr>| {
            let row = result?;
            row.map(S::from_raw_query_result).transpose()
        };
        #[cfg(not(feature = "sync"))]
        {
            FutureExt::map(task, convert)
        }
        #[cfg(feature = "sync")]
        convert(task)
    }

    /// Get exactly one item from the query, returning [`DbErr::RecordNotFound`]
    /// when no row matches. The non-optional counterpart to [`one`](Self::one).
    pub fn require_one<C>(self, db: &C) -> impl Future<Output = Result<S::Item, DbErr>>
    where
        C: ConnectionTrait,
    {
        let task = self.one(db);
        let convert = |result: Result<Option<S::Item>, DbErr>| result?.ok_or(record_not_found());
        #[cfg(not(feature = "sync"))]
        {
            FutureExt::map(task, convert)
        }
        #[cfg(feature = "sync")]
        convert(task)
    }

    /// Get all items from the Select query
    /// ```
    /// # use sea_orm::{error::*, tests_cfg::*, *};
    /// #
    /// # #[macro_rules_attribute::apply(smol_macros::main!)]
    /// # #[cfg(feature = "mock")]
    /// # async fn main() -> Result<(), DbErr> {
    /// #
    /// # let db = MockDatabase::new(DbBackend::Postgres)
    /// #     .append_query_results([
    /// #         [cake::Model {
    /// #             id: 1,
    /// #             name: "Cake".to_owned(),
    /// #         }],
    /// #     ])
    /// #     .into_connection();
    /// #
    /// use sea_orm::{entity::*, query::*, raw_sql, tests_cfg::cake};
    ///
    /// let _: Vec<cake::Model> = cake::Entity::find()
    ///     .from_raw_sql(raw_sql!(
    ///         Postgres,
    ///         r#"SELECT "cake"."id", "cake"."name" FROM "cake""#
    ///     ))
    ///     .all(&db)
    ///     .await?;
    ///
    /// assert_eq!(
    ///     db.into_transaction_log(),
    ///     [Transaction::from_sql_and_values(
    ///         DbBackend::Postgres,
    ///         r#"SELECT "cake"."id", "cake"."name" FROM "cake""#,
    ///         []
    ///     ),]
    /// );
    /// #
    /// # Ok(())
    /// # }
    /// ```
    pub fn all<C>(self, db: &C) -> impl Future<Output = Result<Vec<S::Item>, DbErr>>
    where
        C: ConnectionTrait,
    {
        #[cfg(not(feature = "sync"))]
        {
            use futures_util::{StreamExt, TryStreamExt};

            db.query_stream_raw(self.stmt)
                .map(|row| row.and_then(S::from_raw_query_result))
                .try_collect()
                .fuse()
        }
        #[cfg(feature = "sync")]
        db.query_all_raw(self.stmt)?
            .into_iter()
            .map(S::from_raw_query_result)
            .collect()
    }

    /// Stream the results of the Select operation
    #[cfg(feature = "stream")]
    pub fn stream<'a: 'b, 'b, C>(
        self,
        db: &'a C,
    ) -> impl Future<Output = Result<PinBoxStream<'b, S::Item>, DbErr>>
    where
        C: ConnectionTrait + StreamTrait + Send,
        S: 'b,
        S::Item: Send,
    {
        TryFutureExt::map_ok(db.stream_raw(self.stmt), |stream| {
            Box::pin(stream.map(|row| row.and_then(S::from_raw_query_result)))
                as PinBoxStream<'b, S::Item>
        })
    }
}
