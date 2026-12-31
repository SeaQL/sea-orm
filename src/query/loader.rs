use super::get_key_from_model;
use super::util::{column_tuple_in_condition_by_qualifier, create_table_columns, table_column};
use crate::{
    ColumnTrait, Condition, ConnectionTrait, DbBackend, DbErr, EntityTrait, Identity, JoinType,
    ModelTrait, QueryFilter, QuerySelect, Related, RelatedSelfVia, RelationDef, RelationTrait,
    RelationType, Select, dynamic, query_err,
};
#[cfg(not(feature = "sync"))]
use futures_util::future::lazy;
use futures_util::future::ready;
use futures_util::{FutureExt, TryFutureExt};
use sea_query::{ColumnRef, DynIden, Expr, ExprTrait, TableName, TableRef, ValueTuple};
use std::{collections::HashMap, future::Future, str::FromStr};

// TODO: Replace DynIden::inner with a better API that without clone

/// Either an `Entity` or a `Select<Entity>`; accepted by [`LoaderTrait`] so
/// you can pass the entity directly when no filtering is needed, or a
/// pre-filtered [`Select`] when it is.
pub trait EntityOrSelect<E: EntityTrait>: Send {
    /// Lift `self` into a [`Select<E>`]. For an entity, this is `E::find()`;
    /// for an existing `Select<E>`, the value is returned as-is.
    fn select(self) -> Select<E>;
}

type LoaderEntity<T> = <<T as LoaderTrait>::Model as ModelTrait>::Entity;
type LoaderModel<T> = <<<T as LoaderTrait>::Model as ModelTrait>::Entity as EntityTrait>::Model;
type LoaderRelation<T> =
    <<<T as LoaderTrait>::Model as ModelTrait>::Entity as EntityTrait>::Relation;

/// Batch-load related entities for a slice of parent models, avoiding the
/// N+1 query problem.
///
/// Given a `Vec<Parent>`, [`load_one`](Self::load_one) /
/// [`load_many`](Self::load_many) / [`load_many_to_many`](Self::load_many_to_many)
/// issue a single `WHERE … IN (…)` query for each relation hop and
/// reassemble the results, grouped per parent.
#[async_trait::async_trait]
pub trait LoaderTrait {
    /// Source model
    type Model: ModelTrait;

    /// Used to eager load self_ref relations
    async fn load_self<S, C>(
        &self,
        stmt: S,
        relation_enum: LoaderRelation<Self>,
        db: &C,
    ) -> Result<Vec<Option<LoaderModel<Self>>>, DbErr>
    where
        C: ConnectionTrait,
        LoaderModel<Self>: Send + Sync,
        LoaderRelation<Self>: Send,
        S: EntityOrSelect<LoaderEntity<Self>>;

    /// Used to eager load self_ref relations in reverse, output is `Vec<Model>` instead of
    /// `Option<Model>` of `load_self`.
    async fn load_self_many<S, C>(
        &self,
        stmt: S,
        relation_enum: LoaderRelation<Self>,
        db: &C,
    ) -> Result<Vec<Vec<LoaderModel<Self>>>, DbErr>
    where
        C: ConnectionTrait,
        LoaderModel<Self>: Send + Sync,
        LoaderRelation<Self>: Send,
        S: EntityOrSelect<LoaderEntity<Self>>;

    /// Used to eager load self_ref + via relations
    async fn load_self_via<V, C>(
        &self,
        via: V,
        db: &C,
    ) -> Result<Vec<Vec<LoaderModel<Self>>>, DbErr>
    where
        C: ConnectionTrait,
        V: EntityTrait,
        LoaderModel<Self>: Send + Sync,
        LoaderEntity<Self>: RelatedSelfVia<V>;

    /// Used to eager load self_ref + via relations, but in reverse
    async fn load_self_via_rev<V, C>(
        &self,
        via: V,
        db: &C,
    ) -> Result<Vec<Vec<LoaderModel<Self>>>, DbErr>
    where
        C: ConnectionTrait,
        V: EntityTrait,
        LoaderModel<Self>: Send + Sync,
        LoaderEntity<Self>: RelatedSelfVia<V>;

    /// Used to eager load has_one relations
    async fn load_one<R, S, C>(&self, stmt: S, db: &C) -> Result<Vec<Option<R::Model>>, DbErr>
    where
        C: ConnectionTrait,
        R: EntityTrait,
        R::Model: Send + Sync,
        S: EntityOrSelect<R>,
        <Self::Model as ModelTrait>::Entity: Related<R>;

    /// Used to eager load has_many relations
    async fn load_many<R, S, C>(&self, stmt: S, db: &C) -> Result<Vec<Vec<R::Model>>, DbErr>
    where
        C: ConnectionTrait,
        R: EntityTrait,
        R::Model: Send + Sync,
        S: EntityOrSelect<R>,
        <Self::Model as ModelTrait>::Entity: Related<R>;

    /// Used to eager load many_to_many relations. In SeaORM 2.0 `load_many` already support M-N
    /// relations so this method is not needed, only kept as legacy.
    async fn load_many_to_many<R, S, V, C>(
        &self,
        stmt: S,
        via: V,
        db: &C,
    ) -> Result<Vec<Vec<R::Model>>, DbErr>
    where
        C: ConnectionTrait,
        R: EntityTrait,
        R::Model: Send + Sync,
        S: EntityOrSelect<R>,
        V: EntityTrait,
        V::Model: Send + Sync,
        <Self::Model as ModelTrait>::Entity: Related<R>;
}

type LoaderExEntity<T> = <<T as LoaderTraitEx>::Model as ModelTrait>::Entity;
type LoaderExModel<T> = <<<T as LoaderTraitEx>::Model as ModelTrait>::Entity as EntityTrait>::Model;
type LoaderExModelEx<T> =
    <<<T as LoaderTraitEx>::Model as ModelTrait>::Entity as EntityTrait>::ModelEx;
type LoaderExRelation<T> =
    <<<T as LoaderTraitEx>::Model as ModelTrait>::Entity as EntityTrait>::Relation;

#[doc(hidden)]
#[async_trait::async_trait]
pub trait LoaderTraitEx {
    type Model: ModelTrait;

    async fn load_self_ex<S, C>(
        &self,
        stmt: S,
        relation_enum: LoaderExRelation<Self>,
        db: &C,
    ) -> Result<Vec<Option<LoaderExModelEx<Self>>>, DbErr>
    where
        C: ConnectionTrait,
        LoaderExModel<Self>: Send + Sync,
        LoaderExModelEx<Self>: From<LoaderExModel<Self>>,
        LoaderExRelation<Self>: Send,
        S: EntityOrSelect<LoaderExEntity<Self>>;

    async fn load_self_many_ex<S, C>(
        &self,
        stmt: S,
        relation_enum: LoaderExRelation<Self>,
        db: &C,
    ) -> Result<Vec<Vec<LoaderExModelEx<Self>>>, DbErr>
    where
        C: ConnectionTrait,
        LoaderExModel<Self>: Send + Sync,
        LoaderExModelEx<Self>: From<LoaderExModel<Self>>,
        LoaderExRelation<Self>: Send,
        S: EntityOrSelect<LoaderExEntity<Self>>;

    async fn load_self_via_ex<V, C>(
        &self,
        via: V,
        is_reverse: bool,
        db: &C,
    ) -> Result<Vec<Vec<LoaderExModelEx<Self>>>, DbErr>
    where
        C: ConnectionTrait,
        V: EntityTrait,
        LoaderExModel<Self>: Send + Sync,
        LoaderExModelEx<Self>: From<LoaderExModel<Self>>,
        LoaderExEntity<Self>: RelatedSelfVia<V>;

    async fn load_one_ex<R, S, C>(&self, stmt: S, db: &C) -> Result<Vec<Option<R::ModelEx>>, DbErr>
    where
        C: ConnectionTrait,
        R: EntityTrait,
        R::Model: Send + Sync,
        S: EntityOrSelect<R>,
        R::ModelEx: From<R::Model>,
        <Self::Model as ModelTrait>::Entity: Related<R>;

    async fn load_one_ex_with_rel<R>(
        &self,
        stmt: impl EntityOrSelect<R>,
        rel_def: RelationDef,
        db: &impl ConnectionTrait,
    ) -> Result<Vec<Option<R::ModelEx>>, DbErr>
    where
        R: EntityTrait,
        R::Model: Send + Sync,
        R::ModelEx: From<R::Model>;

    async fn load_many_ex<R, S, C>(&self, stmt: S, db: &C) -> Result<Vec<Vec<R::ModelEx>>, DbErr>
    where
        C: ConnectionTrait,
        R: EntityTrait,
        R::Model: Send + Sync,
        S: EntityOrSelect<R>,
        R::ModelEx: From<R::Model>,
        <Self::Model as ModelTrait>::Entity: Related<R>;

    async fn load_many_ex_with_rel<R>(
        &self,
        stmt: impl EntityOrSelect<R>,
        rel_def: RelationDef,
        db: &impl ConnectionTrait,
    ) -> Result<Vec<Vec<R::ModelEx>>, DbErr>
    where
        R: EntityTrait,
        R::Model: Send + Sync,
        R::ModelEx: From<R::Model>;
}

type NestedEntity<T> = <<T as NestedLoaderTrait>::Model as ModelTrait>::Entity;
type NestedModel<T> =
    <<<T as NestedLoaderTrait>::Model as ModelTrait>::Entity as EntityTrait>::Model;
type NestedModelEx<T> =
    <<<T as NestedLoaderTrait>::Model as ModelTrait>::Entity as EntityTrait>::ModelEx;
type NestedLoaderRelation<T> =
    <<<T as NestedLoaderTrait>::Model as ModelTrait>::Entity as EntityTrait>::Relation;

#[doc(hidden)]
#[async_trait::async_trait]
pub trait NestedLoaderTrait {
    type Model: ModelTrait;

    async fn load_self_ex<S, C>(
        &self,
        stmt: S,
        relation_enum: NestedLoaderRelation<Self>,
        db: &C,
    ) -> Result<Vec<Vec<Option<NestedModelEx<Self>>>>, DbErr>
    where
        C: ConnectionTrait,
        NestedModel<Self>: Send + Sync,
        NestedModelEx<Self>: From<NestedModel<Self>>,
        NestedLoaderRelation<Self>: Send,
        S: EntityOrSelect<<<Self as NestedLoaderTrait>::Model as ModelTrait>::Entity>;

    async fn load_self_many_ex<S, C>(
        &self,
        stmt: S,
        relation_enum: NestedLoaderRelation<Self>,
        db: &C,
    ) -> Result<Vec<Vec<Vec<NestedModelEx<Self>>>>, DbErr>
    where
        C: ConnectionTrait,
        NestedModel<Self>: Send + Sync,
        NestedModelEx<Self>: From<NestedModel<Self>>,
        NestedLoaderRelation<Self>: Send,
        S: EntityOrSelect<<<Self as NestedLoaderTrait>::Model as ModelTrait>::Entity>;

    async fn load_self_via_ex<V, C>(
        &self,
        via: V,
        is_reverse: bool,
        db: &C,
    ) -> Result<Vec<Vec<Vec<NestedModelEx<Self>>>>, DbErr>
    where
        C: ConnectionTrait,
        V: EntityTrait,
        NestedModel<Self>: Send + Sync,
        NestedModelEx<Self>: From<NestedModel<Self>>,
        NestedEntity<Self>: RelatedSelfVia<V>;

    async fn load_one_ex<R, S, C>(
        &self,
        stmt: S,
        db: &C,
    ) -> Result<Vec<Vec<Option<R::ModelEx>>>, DbErr>
    where
        C: ConnectionTrait,
        R: EntityTrait,
        R::Model: Send + Sync,
        S: EntityOrSelect<R>,
        R::ModelEx: From<R::Model>,
        <Self::Model as ModelTrait>::Entity: Related<R>;

    async fn load_one_ex_with_rel<R>(
        &self,
        stmt: impl EntityOrSelect<R>,
        rel_def: RelationDef,
        db: &impl ConnectionTrait,
    ) -> Result<Vec<Vec<Option<R::ModelEx>>>, DbErr>
    where
        R: EntityTrait,
        R::Model: Send + Sync,
        R::ModelEx: From<R::Model>;

    async fn load_many_ex<R, S, C>(
        &self,
        stmt: S,
        db: &C,
    ) -> Result<Vec<Vec<Vec<R::ModelEx>>>, DbErr>
    where
        C: ConnectionTrait,
        R: EntityTrait,
        R::Model: Send + Sync,
        S: EntityOrSelect<R>,
        R::ModelEx: From<R::Model>,
        <Self::Model as ModelTrait>::Entity: Related<R>;

    async fn load_many_ex_with_rel<R>(
        &self,
        stmt: impl EntityOrSelect<R>,
        rel_def: RelationDef,
        db: &impl ConnectionTrait,
    ) -> Result<Vec<Vec<Vec<R::ModelEx>>>, DbErr>
    where
        R: EntityTrait,
        R::Model: Send + Sync,
        R::ModelEx: From<R::Model>;
}

impl<E> EntityOrSelect<E> for E
where
    E: EntityTrait,
{
    fn select(self) -> Select<E> {
        E::find().order_by_id_asc()
    }
}

impl<E> EntityOrSelect<E> for Select<E>
where
    E: EntityTrait,
{
    fn select(self) -> Select<E> {
        self
    }
}

fn self_via_relation_defs<E, V>(is_reverse: bool) -> (RelationDef, RelationDef)
where
    E: RelatedSelfVia<V>,
    V: EntityTrait,
{
    if !is_reverse {
        (E::to(), E::via())
    } else {
        (E::via().rev(), E::to().rev())
    }
}

trait Container: Default + Clone {
    type Item;
    fn store(&mut self, item: Self::Item);
}

impl<T: Clone> Container for Vec<T> {
    type Item = T;
    fn store(&mut self, item: Self::Item) {
        self.push(item);
    }
}

impl<T: Clone> Container for Option<T> {
    type Item = T;
    fn store(&mut self, item: Self::Item) {
        self.replace(item);
    }
}

/// Hand out `hashmap[key]` for each key in order. A value is moved out at the last
/// occurrence of its key, so only keys that repeat (e.g. many fruits of one cake) pay for a clone.
fn distribute_by_key<T: Clone + Default>(
    keys: &[ValueTuple],
    mut hashmap: HashMap<ValueTuple, T>,
) -> Vec<T> {
    let mut remaining: HashMap<&ValueTuple, usize> = HashMap::with_capacity(keys.len());
    for key in keys {
        *remaining.entry(key).or_default() += 1;
    }

    keys.iter()
        .map(|key| match remaining.get_mut(key) {
            Some(count) if *count > 1 => {
                *count -= 1;
                hashmap.get(key).cloned().unwrap_or_default()
            }
            _ => hashmap.remove(key).unwrap_or_default(),
        })
        .collect()
}

fn arity_mismatch(expected: usize, actual: &ValueTuple) -> DbErr {
    DbErr::Type(format!(
        "Loader: arity mismatch: expected {expected}, got {} in {actual:?}",
        actual.arity()
    ))
}

type ModelColumn<M> = <<M as ModelTrait>::Entity as EntityTrait>::Column;

type ColumnPairs<M> = (Vec<ModelColumn<M>>, Vec<ColumnRef>);

fn try_conv_ident_to_column<Model>(ident: &DynIden) -> Result<ModelColumn<Model>, DbErr>
where
    Model: ModelTrait,
{
    let column_name = ident.inner();
    ModelColumn::<Model>::from_str(&column_name)
        .map_err(|_| DbErr::Type(format!("Failed at mapping '{column_name}' to column")))
}

fn parse_identity_columns<Model>(identity: &Identity) -> Result<Vec<ModelColumn<Model>>, DbErr>
where
    Model: ModelTrait,
{
    identity
        .iter()
        .map(|from_col| try_conv_ident_to_column::<Model>(from_col))
        .collect()
}

fn column_refs_from_identity(table: &DynIden, identity: &Identity) -> Vec<ColumnRef> {
    identity
        .iter()
        .map(|col| table_column(table, col))
        .collect()
}

fn resolve_column_pairs<Model>(
    table: &DynIden,
    from: &Identity,
    to: &Identity,
) -> Result<ColumnPairs<Model>, DbErr>
where
    Model: ModelTrait,
    ModelColumn<Model>: ColumnTrait,
{
    let from_columns = parse_identity_columns::<Model>(from)?;
    let to_columns = column_refs_from_identity(table, to);

    if from_columns.len() != to_columns.len() {
        return Err(DbErr::Type(format!(
            "Loader: identity column count mismatch between {from:?} and {to:?}"
        )));
    }

    Ok((from_columns, to_columns))
}

/// Apply `save_as` to each value in the tuple, e.g. `(Cast(val1 as type1), Cast(val2 as type2), ...)`
fn apply_save_as<M: ModelTrait>(cols: &[ModelColumn<M>], values: ValueTuple) -> Expr {
    let values_expr_iter = values.into_iter().map(Expr::val);

    let tuple_exprs: Vec<_> = cols
        .iter()
        .zip(values_expr_iter)
        .map(|(model_column, value)| model_column.save_as(value))
        .collect();

    Expr::tuple(tuple_exprs)
}

fn prepare_condition_with_save_as<Model>(
    table: &DynIden,
    from: &Identity,
    to: &Identity,
    keys: &[ValueTuple],
) -> Result<Condition, DbErr>
where
    Model: ModelTrait,
{
    use itertools::Itertools;

    let (from_cols, to_cols) = resolve_column_pairs::<Model>(table, from, to)?;

    if from_cols.is_empty() || to_cols.is_empty() {
        return Err(DbErr::Type(format!(
            "Loader: resolved zero columns for identities {from:?} -> {to:?}"
        )));
    }

    let arity = from_cols.len();

    // One array parameter keeps the SQL the same for any number of keys, and
    // isn't subject to the bind parameter limit.
    #[cfg(feature = "postgres-array")]
    if let ([from_col], [to_col]) = (from_cols.as_slice(), to_cols.as_slice()) {
        use crate::entity::column::{bind_array, bindable_array_type};
        use sea_query::extension::postgres::PgFunc;

        let array_type = keys
            .iter()
            .find_map(|key| match key {
                ValueTuple::One(value) if value.is_some() => Some(value),
                _ => None,
            })
            .and_then(|value| bindable_array_type(from_col, value));

        if let Some(array_type) = array_type {
            // NULL matches no row, and sea-query-sqlx 0.9.1 panics on it in an array
            let values = keys
                .iter()
                .unique()
                .filter_map(|key| match key {
                    ValueTuple::One(value) => value.is_some().then(|| Ok(value.clone())),
                    _ => Some(Err(arity_mismatch(arity, key))),
                })
                .collect::<Result<Vec<_>, DbErr>>()?;
            let array = bind_array(from_col, array_type, values);
            return Ok(Expr::col(to_col.clone()).eq(PgFunc::any(array)).into());
        }
    }

    let value_tuples = keys
        .iter()
        .unique()
        .map(|key| {
            let key_arity = key.arity();
            if arity != key_arity {
                return Err(arity_mismatch(arity, key));
            }

            // For Postgres, we need to use `AS` to cast the value to the correct type
            Ok(apply_save_as::<Model>(&from_cols, key.clone()))
        })
        .collect::<Result<Vec<_>, DbErr>>()?;

    // Build `(c1, c2, ...) IN ((v11, v12, ...), (v21, v22, ...), ...)`
    let expr = Expr::tuple(create_table_columns(table, to)).is_in(value_tuples);

    Ok(expr.into())
}

fn prepare_condition<Model>(
    table: &DynIden,
    from: &Identity,
    to: &Identity,
    keys: &[ValueTuple],
    db_backend: DbBackend,
) -> Result<Condition, DbErr>
where
    Model: ModelTrait,
{
    if matches!(db_backend, DbBackend::Postgres) {
        prepare_condition_with_save_as::<Model>(table, from, to, keys)
    } else {
        #[cfg(feature = "sqlite-use-json-each-for-3_38")]
        if let (DbBackend::Sqlite, Identity::Unary(to_col)) = (db_backend, to) {
            use sea_query::{Func, Query};

            if let Some(array) = json_array(keys) {
                // An `IN` list has no affinity, but a subquery keeps its column's.
                // The unary `+` drops it: https://www.sqlite.org/datatype3.html#affinity_of_expressions
                let values = Query::select()
                    .expr(Expr::cust(r#"+"value""#))
                    .from_function(Func::cust("json_each").arg(array), "json_each")
                    .take();
                return Ok(Expr::col(table_column(table, to_col))
                    .in_subquery(values)
                    .into());
            }
        }
        column_tuple_in_condition_by_qualifier(table, to, keys, db_backend)
    }
}

// AI-generated:
/// Encode single-column keys as a JSON array for SQLite's `json_each`.
/// NULL keys are left out, since they match no row.
///
/// Returns `None` if a key wouldn't come back as the same SQLite value. Integers above
/// `i64::MAX` become REAL, and strings can be cut at NUL.
#[cfg(feature = "sqlite-use-json-each-for-3_38")]
fn json_array(keys: &[ValueTuple]) -> Option<String> {
    use itertools::Itertools;
    use sea_query::{Value, sea_value_to_json_value};

    // Check every key first, so that falling back to `IN` costs no hashing or encoding
    let encodable = keys.iter().all(|key| match key {
        ValueTuple::One(value) => match value {
            Value::TinyInt(_)
            | Value::SmallInt(_)
            | Value::Int(_)
            | Value::BigInt(_)
            | Value::TinyUnsigned(_)
            | Value::SmallUnsigned(_)
            | Value::Unsigned(_) => true,
            Value::BigUnsigned(Some(v)) => i64::try_from(*v).is_ok(),
            Value::String(Some(v)) => !v.contains('\0'),
            value => !value.is_some(),
        },
        _ => false,
    });
    if !encodable {
        return None;
    }

    let array = keys
        .iter()
        .filter_map(|key| match key {
            ValueTuple::One(value) if value.is_some() => Some(value),
            _ => None,
        })
        .unique()
        .map(sea_value_to_json_value)
        .collect();

    Some(serde_json::Value::Array(array).to_string())
}

struct DirectRelation {
    from_col: Identity,
    to_col: Identity,
    to_qualifier: DynIden,
}

impl DirectRelation {
    fn with_type(
        RelationDef {
            rel_type,
            from_col,
            to_col,
            to_tbl,
            ..
        }: RelationDef,
    ) -> (RelationType, Self) {
        // Move the same identifier that TableRef::sea_orm_table supplies to the filter.
        let to_qualifier = match to_tbl {
            TableRef::Table(TableName(_, table), _)
            | TableRef::SubQuery(_, table)
            | TableRef::ValuesList(_, table)
            | TableRef::FunctionCall(_, table) => table,
            table => table.sea_orm_table().clone(),
        };
        (
            rel_type,
            Self {
                from_col,
                to_col,
                to_qualifier,
            },
        )
    }
    #[cfg(not(feature = "sync"))]
    fn prepare_query<'task, T, F>(
        self,
        prepare: impl FnOnce(Self) -> Result<F, DbErr> + Send + 'task,
    ) -> crate::database::BoxFuture<'task, Result<T, DbErr>>
    where
        F: Future<Output = Result<T, DbErr>> + Send + 'task,
    {
        let Self {
            from_col,
            to_col,
            to_qualifier,
        } = self;
        match (from_col, to_col) {
            (Identity::Unary(from_col), Identity::Unary(to_col)) => lazy(move |_| {
                prepare(Self {
                    from_col: Identity::Unary(from_col),
                    to_col: Identity::Unary(to_col),
                    to_qualifier,
                })
            })
            .try_flatten()
            .boxed(),
            (from_col, to_col) => lazy(move |_| {
                prepare(Self {
                    from_col,
                    to_col,
                    to_qualifier,
                })
            })
            .try_flatten()
            .boxed(),
        }
    }
}

impl From<RelationDef> for DirectRelation {
    fn from(rel_def: RelationDef) -> Self {
        let (_, relation) = Self::with_type(rel_def);
        relation
    }
}

fn load_directly<'a, Model, Iter, R, C, T>(
    items: Iter,
    stmt: Select<R>,
    relation: DirectRelation,
    db: &C,
) -> impl Future<Output = Result<Vec<T>, DbErr>>
where
    Model: ModelTrait + Sync + 'a,
    Iter: Iterator<Item = &'a Model> + 'a,
    C: ConnectionTrait,
    R: EntityTrait,
    R::Model: Send + Sync,
    T: Container,
    T::Item: From<R::Model>,
{
    let prepare = || -> Result<_, DbErr> {
        let keys = items
            .map(|model| get_key_from_model(&relation.from_col, model))
            .collect::<Result<Vec<_>, _>>()?;
        if keys.is_empty() {
            return Ok(None);
        }

        let condition = prepare_condition::<Model>(
            &relation.to_qualifier,
            &relation.from_col,
            &relation.to_col,
            &keys,
            db.get_database_backend(),
        )?;

        let stmt = QueryFilter::filter(stmt, condition);

        let to_col = relation.to_col;
        let query = stmt.all(db);

        let group_related = move |result: Result<Vec<R::Model>, DbErr>| {
            let data = result?;
            let mut hashmap = HashMap::<ValueTuple, T>::new();

            for item in data {
                let key = get_key_from_model(&to_col, &item)?;
                let holder = hashmap.entry(key).or_default();
                holder.store(item.into());
            }

            Ok(distribute_by_key(&keys, hashmap))
        };
        #[cfg(not(feature = "sync"))]
        let task = FutureExt::map(query, group_related);
        #[cfg(feature = "sync")]
        let task = group_related(query);
        Ok(Some(task))
    };

    #[cfg(not(feature = "sync"))]
    match prepare() {
        Ok(Some(task)) => task.left_future(),
        Ok(None) => ready(Ok(Vec::new())).right_future(),
        Err(err) => ready(Err(err)).right_future(),
    }
    #[cfg(feature = "sync")]
    prepare()?.unwrap_or_else(|| Ok(Vec::new()))
}

fn extract_col_type<Model>(
    left: &Identity,
    right: &Identity,
) -> Result<Vec<dynamic::FieldType>, DbErr>
where
    Model: ModelTrait,
{
    use itertools::Itertools;

    if left.arity() != right.arity() {
        return Err(DbErr::Type(format!(
            "Identity mismatch: left: {} != right: {}",
            left.arity(),
            right.arity()
        )));
    }

    let vec = left
        .iter()
        .zip_eq(right.iter())
        .map(|(l, r)| {
            let col_a =
                <<<Model as ModelTrait>::Entity as EntityTrait>::Column as FromStr>::from_str(
                    &l.inner(),
                )
                .map_err(|_| DbErr::Type(format!("Failed at mapping '{l}'")))?;
            Ok(dynamic::FieldType::new(
                r.clone(),
                Model::get_value_type(col_a),
            ))
        })
        .collect::<Result<Vec<_>, DbErr>>()?;

    Ok(vec)
}

#[allow(clippy::unwrap_used)]
fn dyn_model_to_key(dyn_model: dynamic::Model) -> Result<ValueTuple, DbErr> {
    Ok(match dyn_model.fields.len() {
        0 => return Err(DbErr::Type("Identity zero?".into())),
        1 => ValueTuple::One(dyn_model.fields.into_iter().next().unwrap().value),
        2 => {
            let mut iter = dyn_model.fields.into_iter();
            ValueTuple::Two(iter.next().unwrap().value, iter.next().unwrap().value)
        }
        3 => {
            let mut iter = dyn_model.fields.into_iter();
            ValueTuple::Three(
                iter.next().unwrap().value,
                iter.next().unwrap().value,
                iter.next().unwrap().value,
            )
        }
        _ => ValueTuple::Many(dyn_model.fields.into_iter().map(|v| v.value).collect()),
    })
}

fn load_with_relation<'a, Model, Iter, R, C, T>(
    items: Iter,
    stmt: Select<R>,
    rel_def: RelationDef,
    via_def: Option<RelationDef>,
    db: &C,
) -> impl Future<Output = Result<Vec<T>, DbErr>>
where
    Model: ModelTrait + Sync + 'a,
    Iter: Iterator<Item = &'a Model> + 'a,
    C: ConnectionTrait,
    R: EntityTrait,
    R::Model: Send + Sync,
    T: Container,
    T::Item: From<R::Model>,
{
    let Some(via_def) = via_def else {
        let task = load_directly(items, stmt, rel_def.into(), db);
        #[cfg(not(feature = "sync"))]
        return task.right_future();
        #[cfg(feature = "sync")]
        return task;
    };

    let prepare = || -> Result<_, DbErr> {
        let keys = items
            .map(|model| get_key_from_model(&via_def.from_col, model))
            .collect::<Result<Vec<_>, _>>()?;
        if keys.is_empty() {
            return Ok(None);
        }

        let condition = prepare_condition::<Model>(
            via_def.to_tbl.sea_orm_table(),
            &via_def.from_col,
            &via_def.to_col,
            &keys,
            db.get_database_backend(),
        )?;

        let stmt = QueryFilter::filter(stmt.join_rev(JoinType::InnerJoin, rel_def), condition);

        // The idea is to do a SelectTwo with join, then extract key via a dynamic model
        // i.e. select (baker + cake_baker) and extract cake_id from result rows
        // SELECT "baker"."id", "baker"."name", "baker"."contact_details", "baker"."bakery_id",
        //     "cakes_bakers"."cake_id" <- extra select
        // FROM "baker" <- target
        // INNER JOIN "cakes_bakers" <- junction
        //     ON "cakes_bakers"."baker_id" = "baker"."id" <- relation
        // WHERE "cakes_bakers"."cake_id" IN (..)

        let query = stmt
            .select_also_dyn_model(
                via_def.to_tbl.sea_orm_table().clone(),
                dynamic::ModelType {
                    // we uses the left Model's type but the right Model's field
                    fields: extract_col_type::<Model>(&via_def.from_col, &via_def.to_col)?,
                },
            )
            .all(db);

        let group_related = move |result: Result<Vec<(R::Model, dynamic::Model)>, DbErr>| {
            let data = result?;
            let mut hashmap: HashMap<ValueTuple, T> =
                keys.iter()
                    .fold(HashMap::new(), |mut acc, key: &ValueTuple| {
                        acc.insert(key.clone(), T::default());
                        acc
                    });

            for (item, key) in data {
                let key = dyn_model_to_key(key)?;

                let vec = hashmap.get_mut(&key).ok_or_else(|| {
                    DbErr::RecordNotFound(format!("Loader: failed to find model for {key:?}"))
                })?;

                vec.store(item.into());
            }

            Ok(distribute_by_key(&keys, hashmap))
        };
        #[cfg(not(feature = "sync"))]
        let task = FutureExt::map(query, group_related);
        #[cfg(feature = "sync")]
        let task = group_related(query);
        Ok(Some(task))
    };

    #[cfg(not(feature = "sync"))]
    {
        let task = match prepare() {
            Ok(Some(task)) => task.left_future(),
            Ok(None) => ready(Ok(Vec::new())).right_future(),
            Err(err) => ready(Err(err)).right_future(),
        };
        task.left_future()
    }
    #[cfg(feature = "sync")]
    prepare()?.unwrap_or_else(|| Ok(Vec::new()))
}

#[doc(hidden)]
pub fn load_many_via_ex<'a, M, R, C>(
    models: impl Iterator<Item = &'a M> + 'a,
    target: R,
    (source_def, target_def): (RelationDef, RelationDef),
    db: &C,
) -> impl Future<Output = Result<Vec<Vec<R::ModelEx>>, DbErr>>
where
    M: ModelTrait + Sync + 'a,
    R: EntityTrait,
    R::Model: Send + Sync,
    R::ModelEx: From<R::Model>,
    C: ConnectionTrait,
{
    load_with_relation(
        models,
        target.select(),
        target_def,
        Some(source_def.rev()),
        db,
    )
}

fn load_related<'a, Model, Iter, R, C, T>(
    items: Iter,
    stmt: Select<R>,
    db: &C,
) -> impl Future<Output = Result<Vec<T>, DbErr>>
where
    Model: ModelTrait + Sync + 'a,
    Iter: Iterator<Item = &'a Model> + 'a,
    C: ConnectionTrait,
    R: EntityTrait,
    R::Model: Send + Sync,
    Model::Entity: Related<R>,
    T: Container,
    T::Item: From<R::Model>,
{
    load_with_relation(
        items,
        stmt,
        <Model::Entity as Related<R>>::to(),
        <Model::Entity as Related<R>>::via(),
        db,
    )
}

fn load_many_to_many<M, R, S, V, C>(
    models: &[M],
    stmt: S,
    via: V,
    db: &C,
) -> impl Future<Output = Result<Vec<Vec<R::Model>>, DbErr>>
where
    M: ModelTrait + Sync,
    C: ConnectionTrait,
    R: EntityTrait,
    R::Model: Send + Sync,
    S: EntityOrSelect<R>,
    V: EntityTrait,
    V::Model: Send + Sync,
    M::Entity: Related<R>,
{
    let models = models.iter();

    async move {
        let (pkeys, target_to_col, keymap, target_query) = {
            let (
                pkeys,
                junction_stmt,
                junction_to_col,
                target_from_col,
                target_table,
                target_to_col,
            ) = {
                let Some(via_rel) = <M::Entity as Related<R>>::via() else {
                    return Err(query_err("Relation is not ManyToMany"));
                };

                let rel_def = <M::Entity as Related<R>>::to();
                if rel_def.rel_type != RelationType::HasOne {
                    return Err(query_err("Relation to is not HasOne"));
                }

                if !cmp_table_ref(&via_rel.to_tbl, &via.table_ref()) {
                    return Err(query_err(format!(
                        "The given via Entity is incorrect: expected: {:?}, given: {:?}",
                        via_rel.to_tbl,
                        via.table_ref()
                    )));
                }

                if models.as_slice().is_empty() {
                    return Ok(Vec::new());
                }

                let pkeys = models
                    .map(|model| get_key_from_model(&via_rel.from_col, model))
                    .collect::<Result<Vec<_>, _>>()?;

                let condition = prepare_condition::<M>(
                    via_rel.to_tbl.sea_orm_table(),
                    &via_rel.from_col,
                    &via_rel.to_col,
                    &pkeys,
                    db.get_database_backend(),
                )?;
                let junction_stmt = V::find().filter(condition);

                (
                    pkeys,
                    junction_stmt,
                    via_rel.to_col,
                    rel_def.from_col,
                    rel_def.to_tbl,
                    rel_def.to_col,
                )
            };

            let data = junction_stmt.all(db).await?;

            // Map of M::PK -> Vec<R::PK>
            let mut keymap = HashMap::<ValueTuple, Vec<ValueTuple>>::new();
            for model in data {
                let pk = get_key_from_model(&junction_to_col, &model)?;
                let entry = keymap.entry(pk).or_default();

                let fk = get_key_from_model(&target_from_col, &model)?;
                entry.push(fk);
            }

            let keys: Vec<ValueTuple> = keymap.values().flatten().cloned().collect();
            let condition = prepare_condition::<V::Model>(
                target_table.sea_orm_table(),
                &target_from_col,
                &target_to_col,
                &keys,
                db.get_database_backend(),
            )?;
            let target_query = QueryFilter::filter(stmt.select(), condition).all(db);
            (pkeys, target_to_col, keymap, target_query)
        };

        let models = target_query.await?;

        // Map of R::PK -> R::Model
        let data = models.into_iter().try_fold(
            HashMap::<ValueTuple, <R as EntityTrait>::Model>::new(),
            |mut acc, model| {
                get_key_from_model(&target_to_col, &model).map(|key| {
                    acc.insert(key, model);

                    acc
                })
            },
        )?;

        let result: Vec<Vec<R::Model>> = pkeys
            .into_iter()
            .map(|pkey| {
                keymap
                    .get(&pkey)
                    .into_iter()
                    .flatten()
                    .filter_map(|fkey| data.get(fkey).cloned())
                    .collect()
            })
            .collect();

        Ok(result)
    }
}

// Share the loader bodies without an extra boxed future for either receiver.
macro_rules! impl_loader {
    ($models:ty) => {
        #[async_trait::async_trait]
        impl<M> LoaderTrait for $models
        where
            M: ModelTrait + Sync,
        {
            type Model = M;

            #[cfg(not(feature = "sync"))]
            fn load_self<'models, 'db, 'task, S, C>(
                &'models self,
                stmt: S,
                relation_enum: LoaderRelation<Self>,
                db: &'db C,
            ) -> crate::database::BoxFuture<'task, Result<Vec<Option<LoaderModel<Self>>>, DbErr>>
            where
                'models: 'task,
                'db: 'task,
                C: ConnectionTrait + 'task,
                LoaderModel<Self>: Send + Sync,
                LoaderRelation<Self>: Send,
                S: EntityOrSelect<LoaderEntity<Self>> + 'task,
                Self: 'task,
            {
                lazy(move |_| {
                    let rel_def = relation_enum.def();
                    check_self_ref(&rel_def)?;
                    Ok(load_directly(
                        self.iter(),
                        stmt.select(),
                        rel_def.into(),
                        db,
                    ))
                })
                .try_flatten()
                .boxed()
            }

            #[cfg(feature = "sync")]
            fn load_self<S, C>(
                &self,
                stmt: S,
                relation_enum: LoaderRelation<Self>,
                db: &C,
            ) -> Result<Vec<Option<LoaderModel<Self>>>, DbErr>
            where
                C: ConnectionTrait,
                LoaderModel<Self>: Send + Sync,
                LoaderRelation<Self>: Send,
                S: EntityOrSelect<LoaderEntity<Self>>,
            {
                let rel_def = relation_enum.def();
                check_self_ref(&rel_def)?;
                load_directly(self.iter(), stmt.select(), rel_def.into(), db)
            }

            #[cfg(not(feature = "sync"))]
            fn load_self_many<'models, 'db, 'task, S, C>(
                &'models self,
                stmt: S,
                relation_enum: LoaderRelation<Self>,
                db: &'db C,
            ) -> crate::database::BoxFuture<'task, Result<Vec<Vec<LoaderModel<Self>>>, DbErr>>
            where
                'models: 'task,
                'db: 'task,
                C: ConnectionTrait + 'task,
                LoaderModel<Self>: Send + Sync,
                LoaderRelation<Self>: Send,
                S: EntityOrSelect<LoaderEntity<Self>> + 'task,
                Self: 'task,
            {
                lazy(move |_| {
                    let mut rel_def = relation_enum.def();
                    if rel_def.from_tbl != rel_def.to_tbl {
                        return Err(query_err("Relation must be self referencing"));
                    }
                    if !rel_def.is_owner {
                        // flip belongs_to
                        rel_def = rel_def.rev();
                    }
                    Ok(load_directly(
                        self.iter(),
                        stmt.select(),
                        rel_def.into(),
                        db,
                    ))
                })
                .try_flatten()
                .boxed()
            }

            #[cfg(feature = "sync")]
            fn load_self_many<S, C>(
                &self,
                stmt: S,
                relation_enum: LoaderRelation<Self>,
                db: &C,
            ) -> Result<Vec<Vec<LoaderModel<Self>>>, DbErr>
            where
                C: ConnectionTrait,
                LoaderModel<Self>: Send + Sync,
                LoaderRelation<Self>: Send,
                S: EntityOrSelect<LoaderEntity<Self>>,
            {
                let mut rel_def = relation_enum.def();
                if rel_def.from_tbl != rel_def.to_tbl {
                    return Err(query_err("Relation must be self referencing"));
                }
                if !rel_def.is_owner {
                    // flip belongs_to
                    rel_def = rel_def.rev();
                }
                load_directly(self.iter(), stmt.select(), rel_def.into(), db)
            }

            async fn load_self_via<V, C>(
                &self,
                _: V,
                db: &C,
            ) -> Result<Vec<Vec<LoaderModel<Self>>>, DbErr>
            where
                C: ConnectionTrait,
                V: EntityTrait,
                LoaderModel<Self>: Send + Sync,
                LoaderEntity<Self>: RelatedSelfVia<V>,
            {
                let (rel_def, rel_via) = self_via_relation_defs::<LoaderEntity<Self>, V>(false);
                load_with_relation(
                    self.iter(),
                    EntityOrSelect::select(LoaderEntity::<Self>::default()),
                    rel_def,
                    Some(rel_via),
                    db,
                )
                .await
            }

            async fn load_self_via_rev<V, C>(
                &self,
                _: V,
                db: &C,
            ) -> Result<Vec<Vec<LoaderModel<Self>>>, DbErr>
            where
                C: ConnectionTrait,
                V: EntityTrait,
                LoaderModel<Self>: Send + Sync,
                LoaderEntity<Self>: RelatedSelfVia<V>,
            {
                let (rel_def, rel_via) = self_via_relation_defs::<LoaderEntity<Self>, V>(true);
                load_with_relation(
                    self.iter(),
                    EntityOrSelect::select(LoaderEntity::<Self>::default()),
                    rel_def,
                    Some(rel_via),
                    db,
                )
                .await
            }

            #[cfg(not(feature = "sync"))]
            fn load_one<'models, 'db, 'task, R, S, C>(
                &'models self,
                stmt: S,
                db: &'db C,
            ) -> crate::database::BoxFuture<'task, Result<Vec<Option<R::Model>>, DbErr>>
            where
                'models: 'task,
                'db: 'task,
                C: ConnectionTrait + 'task,
                R: EntityTrait + 'task,
                R::Model: Send + Sync,
                S: EntityOrSelect<R> + 'task,
                <Self::Model as ModelTrait>::Entity: Related<R>,
                Self: 'task,
            {
                lazy(move |_| {
                    let rel_type =
                        <<Self::Model as ModelTrait>::Entity as Related<R>>::to().rel_type;
                    if rel_type != RelationType::HasOne {
                        return Err(query_err("Relation is HasMany instead of HasOne"));
                    }
                    Ok(load_related(self.iter(), stmt.select(), db))
                })
                .try_flatten()
                .boxed()
            }

            #[cfg(feature = "sync")]
            fn load_one<R, S, C>(&self, stmt: S, db: &C) -> Result<Vec<Option<R::Model>>, DbErr>
            where
                C: ConnectionTrait,
                R: EntityTrait,
                R::Model: Send + Sync,
                S: EntityOrSelect<R>,
                <Self::Model as ModelTrait>::Entity: Related<R>,
            {
                let rel_type = <<Self::Model as ModelTrait>::Entity as Related<R>>::to().rel_type;
                if rel_type != RelationType::HasOne {
                    return Err(query_err("Relation is HasMany instead of HasOne"));
                }
                load_related(self.iter(), stmt.select(), db)
            }

            #[cfg(not(feature = "sync"))]
            fn load_many<'models, 'db, 'task, R, S, C>(
                &'models self,
                stmt: S,
                db: &'db C,
            ) -> crate::database::BoxFuture<'task, Result<Vec<Vec<R::Model>>, DbErr>>
            where
                'models: 'task,
                'db: 'task,
                C: ConnectionTrait + 'task,
                R: EntityTrait + 'task,
                R::Model: Send + Sync,
                S: EntityOrSelect<R> + 'task,
                <Self::Model as ModelTrait>::Entity: Related<R>,
                Self: 'task,
            {
                lazy(move |_| load_related(self.iter(), stmt.select(), db))
                    .flatten()
                    .boxed()
            }

            #[cfg(feature = "sync")]
            fn load_many<R, S, C>(&self, stmt: S, db: &C) -> Result<Vec<Vec<R::Model>>, DbErr>
            where
                C: ConnectionTrait,
                R: EntityTrait,
                R::Model: Send + Sync,
                S: EntityOrSelect<R>,
                <Self::Model as ModelTrait>::Entity: Related<R>,
            {
                load_related(self.iter(), stmt.select(), db)
            }

            #[cfg(not(feature = "sync"))]
            fn load_many_to_many<'models, 'db, 'task, R, S, V, C>(
                &'models self,
                stmt: S,
                via: V,
                db: &'db C,
            ) -> crate::database::BoxFuture<'task, Result<Vec<Vec<R::Model>>, DbErr>>
            where
                'models: 'task,
                'db: 'task,
                C: ConnectionTrait + 'task,
                R: EntityTrait + 'task,
                R::Model: Send + Sync,
                S: EntityOrSelect<R> + 'task,
                V: EntityTrait + 'task,
                V::Model: Send + Sync,
                <Self::Model as ModelTrait>::Entity: Related<R>,
                Self: 'task,
            {
                Box::pin(load_many_to_many(self, stmt, via, db))
            }

            #[cfg(feature = "sync")]
            fn load_many_to_many<R, S, V, C>(
                &self,
                stmt: S,
                via: V,
                db: &C,
            ) -> Result<Vec<Vec<R::Model>>, DbErr>
            where
                C: ConnectionTrait,
                R: EntityTrait,
                R::Model: Send + Sync,
                S: EntityOrSelect<R>,
                V: EntityTrait,
                V::Model: Send + Sync,
                <Self::Model as ModelTrait>::Entity: Related<R>,
            {
                load_many_to_many(self, stmt, via, db)
            }
        }
    };
}

impl_loader!(Vec<M>);
impl_loader!(&[M]);

#[async_trait::async_trait]
impl<M> LoaderTraitEx for &[M]
where
    M: ModelTrait + Sync,
{
    type Model = M;

    #[cfg(not(feature = "sync"))]
    fn load_self_ex<'models, 'db, 'task, S, C>(
        &'models self,
        stmt: S,
        relation_enum: LoaderExRelation<Self>,
        db: &'db C,
    ) -> crate::database::BoxFuture<'task, Result<Vec<Option<LoaderExModelEx<Self>>>, DbErr>>
    where
        'models: 'task,
        'db: 'task,
        C: ConnectionTrait + 'task,
        LoaderExModel<Self>: Send + Sync,
        LoaderExModelEx<Self>: From<LoaderExModel<Self>>,
        LoaderExRelation<Self>: Send,
        S: EntityOrSelect<LoaderExEntity<Self>> + 'task,
        Self: 'task,
    {
        lazy(move |_| {
            let rel_def = relation_enum.def();
            check_self_ref(&rel_def)?;
            Ok(load_directly(
                self.iter(),
                stmt.select(),
                rel_def.into(),
                db,
            ))
        })
        .try_flatten()
        .boxed()
    }

    #[cfg(feature = "sync")]
    fn load_self_ex<S, C>(
        &self,
        stmt: S,
        relation_enum: LoaderExRelation<Self>,
        db: &C,
    ) -> Result<Vec<Option<LoaderExModelEx<Self>>>, DbErr>
    where
        C: ConnectionTrait,
        LoaderExModel<Self>: Send + Sync,
        LoaderExModelEx<Self>: From<LoaderExModel<Self>>,
        LoaderExRelation<Self>: Send,
        S: EntityOrSelect<LoaderExEntity<Self>>,
    {
        let rel_def = relation_enum.def();
        check_self_ref(&rel_def)?;
        load_directly(self.iter(), stmt.select(), rel_def.into(), db)
    }

    #[cfg(not(feature = "sync"))]
    fn load_self_many_ex<'models, 'db, 'task, S, C>(
        &'models self,
        stmt: S,
        relation_enum: LoaderExRelation<Self>,
        db: &'db C,
    ) -> crate::database::BoxFuture<'task, Result<Vec<Vec<LoaderExModelEx<Self>>>, DbErr>>
    where
        'models: 'task,
        'db: 'task,
        C: ConnectionTrait + 'task,
        LoaderExModel<Self>: Send + Sync,
        LoaderExModelEx<Self>: From<LoaderExModel<Self>>,
        LoaderExRelation<Self>: Send,
        S: EntityOrSelect<LoaderExEntity<Self>> + 'task,
        Self: 'task,
    {
        lazy(move |_| {
            let rel_def = relation_enum.def();
            check_self_ref_many(&rel_def)?;
            Ok(load_directly(
                self.iter(),
                stmt.select(),
                rel_def.into(),
                db,
            ))
        })
        .try_flatten()
        .boxed()
    }

    #[cfg(feature = "sync")]
    fn load_self_many_ex<S, C>(
        &self,
        stmt: S,
        relation_enum: LoaderExRelation<Self>,
        db: &C,
    ) -> Result<Vec<Vec<LoaderExModelEx<Self>>>, DbErr>
    where
        C: ConnectionTrait,
        LoaderExModel<Self>: Send + Sync,
        LoaderExModelEx<Self>: From<LoaderExModel<Self>>,
        LoaderExRelation<Self>: Send,
        S: EntityOrSelect<LoaderExEntity<Self>>,
    {
        let rel_def = relation_enum.def();
        check_self_ref_many(&rel_def)?;
        load_directly(self.iter(), stmt.select(), rel_def.into(), db)
    }

    async fn load_self_via_ex<V, C>(
        &self,
        _: V,
        is_reverse: bool,
        db: &C,
    ) -> Result<Vec<Vec<LoaderExModelEx<Self>>>, DbErr>
    where
        C: ConnectionTrait,
        V: EntityTrait,
        LoaderExModel<Self>: Send + Sync,
        LoaderExModelEx<Self>: From<LoaderExModel<Self>>,
        LoaderExEntity<Self>: RelatedSelfVia<V>,
    {
        let (rel_def, rel_via) = self_via_relation_defs::<LoaderExEntity<Self>, V>(is_reverse);
        load_with_relation(
            self.iter(),
            EntityOrSelect::select(LoaderExEntity::<Self>::default()),
            rel_def,
            Some(rel_via),
            db,
        )
        .await
    }

    #[cfg(not(feature = "sync"))]
    fn load_one_ex<'models, 'db, 'task, R, S, C>(
        &'models self,
        stmt: S,
        db: &'db C,
    ) -> crate::database::BoxFuture<'task, Result<Vec<Option<R::ModelEx>>, DbErr>>
    where
        'models: 'task,
        'db: 'task,
        C: ConnectionTrait + 'task,
        R: EntityTrait + 'task,
        R::Model: Send + Sync,
        S: EntityOrSelect<R> + 'task,
        R::ModelEx: From<R::Model>,
        <Self::Model as ModelTrait>::Entity: Related<R>,
        Self: 'task,
    {
        lazy(move |_| {
            let rel_type = <<Self::Model as ModelTrait>::Entity as Related<R>>::to().rel_type;
            if rel_type != RelationType::HasOne {
                return Err(query_err("Relation is HasMany instead of HasOne"));
            }
            Ok(load_related(self.iter(), stmt.select(), db))
        })
        .try_flatten()
        .boxed()
    }

    #[cfg(feature = "sync")]
    fn load_one_ex<R, S, C>(&self, stmt: S, db: &C) -> Result<Vec<Option<R::ModelEx>>, DbErr>
    where
        C: ConnectionTrait,
        R: EntityTrait,
        R::Model: Send + Sync,
        S: EntityOrSelect<R>,
        R::ModelEx: From<R::Model>,
        <Self::Model as ModelTrait>::Entity: Related<R>,
    {
        let rel_type = <<Self::Model as ModelTrait>::Entity as Related<R>>::to().rel_type;
        if rel_type != RelationType::HasOne {
            return Err(query_err("Relation is HasMany instead of HasOne"));
        }
        load_related(self.iter(), stmt.select(), db)
    }

    #[cfg(not(feature = "sync"))]
    fn load_one_ex_with_rel<'models, 'db, 'task, R>(
        &'models self,
        stmt: impl EntityOrSelect<R> + 'task,
        rel_def: RelationDef,
        db: &'db (impl ConnectionTrait + 'task),
    ) -> crate::database::BoxFuture<'task, Result<Vec<Option<R::ModelEx>>, DbErr>>
    where
        'models: 'task,
        'db: 'task,
        R: EntityTrait + 'task,
        R::Model: Send + Sync,
        R::ModelEx: From<R::Model>,
        Self: 'task,
    {
        let (rel_type, relation) = DirectRelation::with_type(rel_def);
        relation.prepare_query(move |relation| {
            if rel_type != RelationType::HasOne {
                return Err(query_err("Relation is HasMany instead of HasOne"));
            }
            Ok(load_directly(self.iter(), stmt.select(), relation, db))
        })
    }

    #[cfg(feature = "sync")]
    fn load_one_ex_with_rel<R>(
        &self,
        stmt: impl EntityOrSelect<R>,
        rel_def: RelationDef,
        db: &impl ConnectionTrait,
    ) -> Result<Vec<Option<R::ModelEx>>, DbErr>
    where
        R: EntityTrait,
        R::Model: Send + Sync,
        R::ModelEx: From<R::Model>,
    {
        if rel_def.rel_type != RelationType::HasOne {
            return Err(query_err("Relation is HasMany instead of HasOne"));
        }
        load_directly(self.iter(), stmt.select(), rel_def.into(), db)
    }

    #[cfg(not(feature = "sync"))]
    fn load_many_ex<'models, 'db, 'task, R, S, C>(
        &'models self,
        stmt: S,
        db: &'db C,
    ) -> crate::database::BoxFuture<'task, Result<Vec<Vec<R::ModelEx>>, DbErr>>
    where
        'models: 'task,
        'db: 'task,
        C: ConnectionTrait + 'task,
        R: EntityTrait + 'task,
        R::Model: Send + Sync,
        S: EntityOrSelect<R> + 'task,
        R::ModelEx: From<R::Model>,
        <Self::Model as ModelTrait>::Entity: Related<R>,
        Self: 'task,
    {
        lazy(move |_| load_related(self.iter(), stmt.select(), db))
            .flatten()
            .boxed()
    }

    #[cfg(feature = "sync")]
    fn load_many_ex<R, S, C>(&self, stmt: S, db: &C) -> Result<Vec<Vec<R::ModelEx>>, DbErr>
    where
        C: ConnectionTrait,
        R: EntityTrait,
        R::Model: Send + Sync,
        S: EntityOrSelect<R>,
        R::ModelEx: From<R::Model>,
        <Self::Model as ModelTrait>::Entity: Related<R>,
    {
        load_related(self.iter(), stmt.select(), db)
    }

    #[cfg(not(feature = "sync"))]
    fn load_many_ex_with_rel<'models, 'db, 'task, R>(
        &'models self,
        stmt: impl EntityOrSelect<R> + 'task,
        rel_def: RelationDef,
        db: &'db (impl ConnectionTrait + 'task),
    ) -> crate::database::BoxFuture<'task, Result<Vec<Vec<R::ModelEx>>, DbErr>>
    where
        'models: 'task,
        'db: 'task,
        R: EntityTrait + 'task,
        R::Model: Send + Sync,
        R::ModelEx: From<R::Model>,
        Self: 'task,
    {
        let relation = DirectRelation::from(rel_def);
        relation.prepare_query(move |relation| {
            Ok(load_directly(self.iter(), stmt.select(), relation, db))
        })
    }

    #[cfg(feature = "sync")]
    fn load_many_ex_with_rel<R>(
        &self,
        stmt: impl EntityOrSelect<R>,
        rel_def: RelationDef,
        db: &impl ConnectionTrait,
    ) -> Result<Vec<Vec<R::ModelEx>>, DbErr>
    where
        R: EntityTrait,
        R::Model: Send + Sync,
        R::ModelEx: From<R::Model>,
    {
        load_directly(self.iter(), stmt.select(), rel_def.into(), db)
    }
}

#[async_trait::async_trait]
impl<M> LoaderTraitEx for &[Option<M>]
where
    M: ModelTrait + Sync,
{
    type Model = M;

    #[cfg(not(feature = "sync"))]
    fn load_self_ex<'models, 'db, 'task, S, C>(
        &'models self,
        stmt: S,
        relation_enum: LoaderExRelation<Self>,
        db: &'db C,
    ) -> crate::database::BoxFuture<'task, Result<Vec<Option<LoaderExModelEx<Self>>>, DbErr>>
    where
        'models: 'task,
        'db: 'task,
        C: ConnectionTrait + 'task,
        LoaderExModel<Self>: Send + Sync,
        LoaderExModelEx<Self>: From<LoaderExModel<Self>>,
        LoaderExRelation<Self>: Send,
        S: EntityOrSelect<LoaderExEntity<Self>> + 'task,
        Self: 'task,
    {
        lazy(move |_| {
            let rel_def = relation_enum.def();
            check_self_ref(&rel_def)?;
            let task = load_directly(
                self.iter().filter_map(|o| o.as_ref()),
                stmt.select(),
                rel_def.into(),
                db,
            );
            Ok(task.map(move |result| result.map(|items| assemble_options(self, items))))
        })
        .try_flatten()
        .boxed()
    }

    #[cfg(feature = "sync")]
    fn load_self_ex<S, C>(
        &self,
        stmt: S,
        relation_enum: LoaderExRelation<Self>,
        db: &C,
    ) -> Result<Vec<Option<LoaderExModelEx<Self>>>, DbErr>
    where
        C: ConnectionTrait,
        LoaderExModel<Self>: Send + Sync,
        LoaderExModelEx<Self>: From<LoaderExModel<Self>>,
        LoaderExRelation<Self>: Send,
        S: EntityOrSelect<LoaderExEntity<Self>>,
    {
        let rel_def = relation_enum.def();
        check_self_ref(&rel_def)?;
        let items: Vec<Option<_>> = load_directly(
            self.iter().filter_map(|o| o.as_ref()),
            stmt.select(),
            rel_def.into(),
            db,
        )?;
        Ok(assemble_options(self, items))
    }

    #[cfg(not(feature = "sync"))]
    fn load_self_many_ex<'models, 'db, 'task, S, C>(
        &'models self,
        stmt: S,
        relation_enum: LoaderExRelation<Self>,
        db: &'db C,
    ) -> crate::database::BoxFuture<'task, Result<Vec<Vec<LoaderExModelEx<Self>>>, DbErr>>
    where
        'models: 'task,
        'db: 'task,
        C: ConnectionTrait + 'task,
        LoaderExModel<Self>: Send + Sync,
        LoaderExModelEx<Self>: From<LoaderExModel<Self>>,
        LoaderExRelation<Self>: Send,
        S: EntityOrSelect<LoaderExEntity<Self>> + 'task,
        Self: 'task,
    {
        lazy(move |_| {
            let rel_def = relation_enum.def();
            check_self_ref_many(&rel_def)?;
            let task = load_directly(
                self.iter().filter_map(|o| o.as_ref()),
                stmt.select(),
                rel_def.into(),
                db,
            );
            Ok(task.map(move |result| result.map(|items| assemble_options(self, items))))
        })
        .try_flatten()
        .boxed()
    }

    #[cfg(feature = "sync")]
    fn load_self_many_ex<S, C>(
        &self,
        stmt: S,
        relation_enum: LoaderExRelation<Self>,
        db: &C,
    ) -> Result<Vec<Vec<LoaderExModelEx<Self>>>, DbErr>
    where
        C: ConnectionTrait,
        LoaderExModel<Self>: Send + Sync,
        LoaderExModelEx<Self>: From<LoaderExModel<Self>>,
        LoaderExRelation<Self>: Send,
        S: EntityOrSelect<LoaderExEntity<Self>>,
    {
        let rel_def = relation_enum.def();
        check_self_ref_many(&rel_def)?;
        let items: Vec<Vec<_>> = load_directly(
            self.iter().filter_map(|o| o.as_ref()),
            stmt.select(),
            rel_def.into(),
            db,
        )?;
        Ok(assemble_options(self, items))
    }

    async fn load_self_via_ex<V, C>(
        &self,
        _: V,
        is_reverse: bool,
        db: &C,
    ) -> Result<Vec<Vec<LoaderExModelEx<Self>>>, DbErr>
    where
        C: ConnectionTrait,
        V: EntityTrait,
        LoaderExModel<Self>: Send + Sync,
        LoaderExModelEx<Self>: From<LoaderExModel<Self>>,
        LoaderExEntity<Self>: RelatedSelfVia<V>,
    {
        let (rel_def, rel_via) = self_via_relation_defs::<LoaderExEntity<Self>, V>(is_reverse);
        let items: Vec<Vec<_>> = load_with_relation(
            self.iter().filter_map(|o| o.as_ref()),
            EntityOrSelect::select(LoaderExEntity::<Self>::default()),
            rel_def,
            Some(rel_via),
            db,
        )
        .await?;
        Ok(assemble_options(self, items))
    }

    #[cfg(not(feature = "sync"))]
    fn load_one_ex<'models, 'db, 'task, R, S, C>(
        &'models self,
        stmt: S,
        db: &'db C,
    ) -> crate::database::BoxFuture<'task, Result<Vec<Option<R::ModelEx>>, DbErr>>
    where
        'models: 'task,
        'db: 'task,
        C: ConnectionTrait + 'task,
        R: EntityTrait + 'task,
        R::Model: Send + Sync,
        S: EntityOrSelect<R> + 'task,
        R::ModelEx: From<R::Model>,
        <Self::Model as ModelTrait>::Entity: Related<R>,
        Self: 'task,
    {
        lazy(move |_| {
            let rel_type = <<Self::Model as ModelTrait>::Entity as Related<R>>::to().rel_type;
            if rel_type != RelationType::HasOne {
                return Err(query_err("Relation is HasMany instead of HasOne"));
            }
            Ok(
                load_related(self.iter().filter_map(|o| o.as_ref()), stmt.select(), db)
                    .map_ok(move |items| assemble_options(self, items)),
            )
        })
        .try_flatten()
        .boxed()
    }

    #[cfg(feature = "sync")]
    fn load_one_ex<R, S, C>(&self, stmt: S, db: &C) -> Result<Vec<Option<R::ModelEx>>, DbErr>
    where
        C: ConnectionTrait,
        R: EntityTrait,
        R::Model: Send + Sync,
        S: EntityOrSelect<R>,
        R::ModelEx: From<R::Model>,
        <Self::Model as ModelTrait>::Entity: Related<R>,
    {
        let rel_type = <<Self::Model as ModelTrait>::Entity as Related<R>>::to().rel_type;
        if rel_type != RelationType::HasOne {
            return Err(query_err("Relation is HasMany instead of HasOne"));
        }
        let items: Vec<Option<R::ModelEx>> =
            load_related(self.iter().filter_map(|o| o.as_ref()), stmt.select(), db)?;
        Ok(assemble_options(self, items))
    }

    #[cfg(not(feature = "sync"))]
    fn load_one_ex_with_rel<'models, 'db, 'task, R>(
        &'models self,
        stmt: impl EntityOrSelect<R> + 'task,
        rel_def: RelationDef,
        db: &'db (impl ConnectionTrait + 'task),
    ) -> crate::database::BoxFuture<'task, Result<Vec<Option<R::ModelEx>>, DbErr>>
    where
        'models: 'task,
        'db: 'task,
        R: EntityTrait + 'task,
        R::Model: Send + Sync,
        R::ModelEx: From<R::Model>,
        Self: 'task,
    {
        let (rel_type, relation) = DirectRelation::with_type(rel_def);
        relation.prepare_query(move |relation| {
            if rel_type != RelationType::HasOne {
                return Err(query_err("Relation is HasMany instead of HasOne"));
            }
            Ok(load_directly(
                self.iter().filter_map(|o| o.as_ref()),
                stmt.select(),
                relation,
                db,
            )
            .map_ok(move |items| assemble_options(self, items)))
        })
    }

    #[cfg(feature = "sync")]
    fn load_one_ex_with_rel<R>(
        &self,
        stmt: impl EntityOrSelect<R>,
        rel_def: RelationDef,
        db: &impl ConnectionTrait,
    ) -> Result<Vec<Option<R::ModelEx>>, DbErr>
    where
        R: EntityTrait,
        R::Model: Send + Sync,
        R::ModelEx: From<R::Model>,
    {
        if rel_def.rel_type != RelationType::HasOne {
            return Err(query_err("Relation is HasMany instead of HasOne"));
        }
        let items: Vec<Option<R::ModelEx>> = load_directly(
            self.iter().filter_map(|o| o.as_ref()),
            stmt.select(),
            rel_def.into(),
            db,
        )?;
        Ok(assemble_options(self, items))
    }

    #[cfg(not(feature = "sync"))]
    fn load_many_ex<'models, 'db, 'task, R, S, C>(
        &'models self,
        stmt: S,
        db: &'db C,
    ) -> crate::database::BoxFuture<'task, Result<Vec<Vec<R::ModelEx>>, DbErr>>
    where
        'models: 'task,
        'db: 'task,
        C: ConnectionTrait + 'task,
        R: EntityTrait + 'task,
        R::Model: Send + Sync,
        S: EntityOrSelect<R> + 'task,
        R::ModelEx: From<R::Model>,
        <Self::Model as ModelTrait>::Entity: Related<R>,
        Self: 'task,
    {
        lazy(move |_| {
            load_related(self.iter().filter_map(|o| o.as_ref()), stmt.select(), db)
                .map_ok(move |items| assemble_options(self, items))
        })
        .flatten()
        .boxed()
    }

    #[cfg(feature = "sync")]
    fn load_many_ex<R, S, C>(&self, stmt: S, db: &C) -> Result<Vec<Vec<R::ModelEx>>, DbErr>
    where
        C: ConnectionTrait,
        R: EntityTrait,
        R::Model: Send + Sync,
        S: EntityOrSelect<R>,
        R::ModelEx: From<R::Model>,
        <Self::Model as ModelTrait>::Entity: Related<R>,
    {
        let items: Vec<Vec<R::ModelEx>> =
            load_related(self.iter().filter_map(|o| o.as_ref()), stmt.select(), db)?;
        Ok(assemble_options(self, items))
    }

    #[cfg(not(feature = "sync"))]
    fn load_many_ex_with_rel<'models, 'db, 'task, R>(
        &'models self,
        stmt: impl EntityOrSelect<R> + 'task,
        rel_def: RelationDef,
        db: &'db (impl ConnectionTrait + 'task),
    ) -> crate::database::BoxFuture<'task, Result<Vec<Vec<R::ModelEx>>, DbErr>>
    where
        'models: 'task,
        'db: 'task,
        R: EntityTrait + 'task,
        R::Model: Send + Sync,
        R::ModelEx: From<R::Model>,
        Self: 'task,
    {
        let relation = DirectRelation::from(rel_def);
        relation.prepare_query(move |relation| {
            Ok(load_directly(
                self.iter().filter_map(|o| o.as_ref()),
                stmt.select(),
                relation,
                db,
            )
            .map_ok(move |items| assemble_options(self, items)))
        })
    }

    #[cfg(feature = "sync")]
    fn load_many_ex_with_rel<R>(
        &self,
        stmt: impl EntityOrSelect<R>,
        rel_def: RelationDef,
        db: &impl ConnectionTrait,
    ) -> Result<Vec<Vec<R::ModelEx>>, DbErr>
    where
        R: EntityTrait,
        R::Model: Send + Sync,
        R::ModelEx: From<R::Model>,
    {
        let items: Vec<Vec<R::ModelEx>> = load_directly(
            self.iter().filter_map(|o| o.as_ref()),
            stmt.select(),
            rel_def.into(),
            db,
        )?;
        Ok(assemble_options(self, items))
    }
}

#[async_trait::async_trait]
impl<M> NestedLoaderTrait for &[Vec<M>]
where
    M: ModelTrait + Sync,
{
    type Model = M;

    #[cfg(not(feature = "sync"))]
    fn load_self_ex<'models, 'db, 'task, S, C>(
        &'models self,
        stmt: S,
        relation_enum: NestedLoaderRelation<Self>,
        db: &'db C,
    ) -> crate::database::BoxFuture<'task, Result<Vec<Vec<Option<NestedModelEx<Self>>>>, DbErr>>
    where
        'models: 'task,
        'db: 'task,
        C: ConnectionTrait + 'task,
        NestedModel<Self>: Send + Sync,
        NestedModelEx<Self>: From<NestedModel<Self>>,
        NestedLoaderRelation<Self>: Send,
        S: EntityOrSelect<<<Self as NestedLoaderTrait>::Model as ModelTrait>::Entity> + 'task,
        Self: 'task,
    {
        lazy(move |_| {
            let rel_def = relation_enum.def();
            check_self_ref(&rel_def)?;
            let task = load_directly(self.iter().flatten(), stmt.select(), rel_def.into(), db);
            Ok(task.map(move |result| result.map(|items| assemble_vectors(self, items))))
        })
        .try_flatten()
        .boxed()
    }

    #[cfg(feature = "sync")]
    fn load_self_ex<S, C>(
        &self,
        stmt: S,
        relation_enum: NestedLoaderRelation<Self>,
        db: &C,
    ) -> Result<Vec<Vec<Option<NestedModelEx<Self>>>>, DbErr>
    where
        C: ConnectionTrait,
        NestedModel<Self>: Send + Sync,
        NestedModelEx<Self>: From<NestedModel<Self>>,
        NestedLoaderRelation<Self>: Send,
        S: EntityOrSelect<<<Self as NestedLoaderTrait>::Model as ModelTrait>::Entity>,
    {
        let rel_def = relation_enum.def();
        check_self_ref(&rel_def)?;
        let items: Vec<Option<_>> =
            load_directly(self.iter().flatten(), stmt.select(), rel_def.into(), db)?;
        Ok(assemble_vectors(self, items))
    }

    #[cfg(not(feature = "sync"))]
    fn load_self_many_ex<'models, 'db, 'task, S, C>(
        &'models self,
        stmt: S,
        relation_enum: NestedLoaderRelation<Self>,
        db: &'db C,
    ) -> crate::database::BoxFuture<'task, Result<Vec<Vec<Vec<NestedModelEx<Self>>>>, DbErr>>
    where
        'models: 'task,
        'db: 'task,
        C: ConnectionTrait + 'task,
        NestedModel<Self>: Send + Sync,
        NestedModelEx<Self>: From<NestedModel<Self>>,
        NestedLoaderRelation<Self>: Send,
        S: EntityOrSelect<<<Self as NestedLoaderTrait>::Model as ModelTrait>::Entity> + 'task,
        Self: 'task,
    {
        lazy(move |_| {
            let rel_def = relation_enum.def();
            check_self_ref_many(&rel_def)?;
            let task = load_directly(self.iter().flatten(), stmt.select(), rel_def.into(), db);
            Ok(task.map(move |result| result.map(|items| assemble_vectors(self, items))))
        })
        .try_flatten()
        .boxed()
    }

    #[cfg(feature = "sync")]
    fn load_self_many_ex<S, C>(
        &self,
        stmt: S,
        relation_enum: NestedLoaderRelation<Self>,
        db: &C,
    ) -> Result<Vec<Vec<Vec<NestedModelEx<Self>>>>, DbErr>
    where
        C: ConnectionTrait,
        NestedModel<Self>: Send + Sync,
        NestedModelEx<Self>: From<NestedModel<Self>>,
        NestedLoaderRelation<Self>: Send,
        S: EntityOrSelect<<<Self as NestedLoaderTrait>::Model as ModelTrait>::Entity>,
    {
        let rel_def = relation_enum.def();
        check_self_ref_many(&rel_def)?;
        let items: Vec<Vec<_>> =
            load_directly(self.iter().flatten(), stmt.select(), rel_def.into(), db)?;
        Ok(assemble_vectors(self, items))
    }

    async fn load_self_via_ex<V, C>(
        &self,
        _: V,
        is_reverse: bool,
        db: &C,
    ) -> Result<Vec<Vec<Vec<NestedModelEx<Self>>>>, DbErr>
    where
        C: ConnectionTrait,
        V: EntityTrait,
        NestedModel<Self>: Send + Sync,
        NestedModelEx<Self>: From<NestedModel<Self>>,
        NestedEntity<Self>: RelatedSelfVia<V>,
    {
        let (rel_def, rel_via) = self_via_relation_defs::<NestedEntity<Self>, V>(is_reverse);
        let items: Vec<Vec<_>> = load_with_relation(
            self.iter().flatten(),
            EntityOrSelect::select(NestedEntity::<Self>::default()),
            rel_def,
            Some(rel_via),
            db,
        )
        .await?;
        Ok(assemble_vectors(self, items))
    }

    #[cfg(not(feature = "sync"))]
    fn load_one_ex<'models, 'db, 'task, R, S, C>(
        &'models self,
        stmt: S,
        db: &'db C,
    ) -> crate::database::BoxFuture<'task, Result<Vec<Vec<Option<R::ModelEx>>>, DbErr>>
    where
        'models: 'task,
        'db: 'task,
        C: ConnectionTrait + 'task,
        R: EntityTrait + 'task,
        R::Model: Send + Sync,
        S: EntityOrSelect<R> + 'task,
        R::ModelEx: From<R::Model>,
        <Self::Model as ModelTrait>::Entity: Related<R>,
        Self: 'task,
    {
        lazy(move |_| {
            let rel_type = <<Self::Model as ModelTrait>::Entity as Related<R>>::to().rel_type;
            if rel_type != RelationType::HasOne {
                return Err(query_err("Relation is HasMany instead of HasOne"));
            }
            Ok(load_related(self.iter().flatten(), stmt.select(), db)
                .map_ok(move |items| assemble_vectors(self, items)))
        })
        .try_flatten()
        .boxed()
    }

    #[cfg(feature = "sync")]
    fn load_one_ex<R, S, C>(&self, stmt: S, db: &C) -> Result<Vec<Vec<Option<R::ModelEx>>>, DbErr>
    where
        C: ConnectionTrait,
        R: EntityTrait,
        R::Model: Send + Sync,
        S: EntityOrSelect<R>,
        R::ModelEx: From<R::Model>,
        <Self::Model as ModelTrait>::Entity: Related<R>,
    {
        let rel_type = <<Self::Model as ModelTrait>::Entity as Related<R>>::to().rel_type;
        if rel_type != RelationType::HasOne {
            return Err(query_err("Relation is HasMany instead of HasOne"));
        }
        let items: Vec<Option<R::ModelEx>> =
            load_related(self.iter().flatten(), stmt.select(), db)?;
        Ok(assemble_vectors(self, items))
    }

    #[cfg(not(feature = "sync"))]
    fn load_one_ex_with_rel<'models, 'db, 'task, R>(
        &'models self,
        stmt: impl EntityOrSelect<R> + 'task,
        rel_def: RelationDef,
        db: &'db (impl ConnectionTrait + 'task),
    ) -> crate::database::BoxFuture<'task, Result<Vec<Vec<Option<R::ModelEx>>>, DbErr>>
    where
        'models: 'task,
        'db: 'task,
        R: EntityTrait + 'task,
        R::Model: Send + Sync,
        R::ModelEx: From<R::Model>,
        Self: 'task,
    {
        let (rel_type, relation) = DirectRelation::with_type(rel_def);
        relation.prepare_query(move |relation| {
            if rel_type != RelationType::HasOne {
                return Err(query_err("Relation is HasMany instead of HasOne"));
            }
            Ok(
                load_directly(self.iter().flatten(), stmt.select(), relation, db)
                    .map_ok(move |items| assemble_vectors(self, items)),
            )
        })
    }

    #[cfg(feature = "sync")]
    fn load_one_ex_with_rel<R>(
        &self,
        stmt: impl EntityOrSelect<R>,
        rel_def: RelationDef,
        db: &impl ConnectionTrait,
    ) -> Result<Vec<Vec<Option<R::ModelEx>>>, DbErr>
    where
        R: EntityTrait,
        R::Model: Send + Sync,
        R::ModelEx: From<R::Model>,
    {
        if rel_def.rel_type != RelationType::HasOne {
            return Err(query_err("Relation is HasMany instead of HasOne"));
        }
        let items: Vec<Option<R::ModelEx>> =
            load_directly(self.iter().flatten(), stmt.select(), rel_def.into(), db)?;
        Ok(assemble_vectors(self, items))
    }

    #[cfg(not(feature = "sync"))]
    fn load_many_ex<'models, 'db, 'task, R, S, C>(
        &'models self,
        stmt: S,
        db: &'db C,
    ) -> crate::database::BoxFuture<'task, Result<Vec<Vec<Vec<R::ModelEx>>>, DbErr>>
    where
        'models: 'task,
        'db: 'task,
        C: ConnectionTrait + 'task,
        R: EntityTrait + 'task,
        R::Model: Send + Sync,
        S: EntityOrSelect<R> + 'task,
        R::ModelEx: From<R::Model>,
        <Self::Model as ModelTrait>::Entity: Related<R>,
        Self: 'task,
    {
        lazy(move |_| {
            load_related(self.iter().flatten(), stmt.select(), db)
                .map_ok(move |items| assemble_vectors(self, items))
        })
        .flatten()
        .boxed()
    }

    #[cfg(feature = "sync")]
    fn load_many_ex<R, S, C>(&self, stmt: S, db: &C) -> Result<Vec<Vec<Vec<R::ModelEx>>>, DbErr>
    where
        C: ConnectionTrait,
        R: EntityTrait,
        R::Model: Send + Sync,
        S: EntityOrSelect<R>,
        R::ModelEx: From<R::Model>,
        <Self::Model as ModelTrait>::Entity: Related<R>,
    {
        let items: Vec<Vec<R::ModelEx>> = load_related(self.iter().flatten(), stmt.select(), db)?;
        Ok(assemble_vectors(self, items))
    }

    #[cfg(not(feature = "sync"))]
    fn load_many_ex_with_rel<'models, 'db, 'task, R>(
        &'models self,
        stmt: impl EntityOrSelect<R> + 'task,
        rel_def: RelationDef,
        db: &'db (impl ConnectionTrait + 'task),
    ) -> crate::database::BoxFuture<'task, Result<Vec<Vec<Vec<R::ModelEx>>>, DbErr>>
    where
        'models: 'task,
        'db: 'task,
        R: EntityTrait + 'task,
        R::Model: Send + Sync,
        R::ModelEx: From<R::Model>,
        Self: 'task,
    {
        let relation = DirectRelation::from(rel_def);
        relation.prepare_query(move |relation| {
            Ok(
                load_directly(self.iter().flatten(), stmt.select(), relation, db)
                    .map_ok(move |items| assemble_vectors(self, items)),
            )
        })
    }

    #[cfg(feature = "sync")]
    fn load_many_ex_with_rel<R>(
        &self,
        stmt: impl EntityOrSelect<R>,
        rel_def: RelationDef,
        db: &impl ConnectionTrait,
    ) -> Result<Vec<Vec<Vec<R::ModelEx>>>, DbErr>
    where
        R: EntityTrait,
        R::Model: Send + Sync,
        R::ModelEx: From<R::Model>,
    {
        let items: Vec<Vec<R::ModelEx>> =
            load_directly(self.iter().flatten(), stmt.select(), rel_def.into(), db)?;
        Ok(assemble_vectors(self, items))
    }
}

fn assemble_options<I, T: Default>(input: &[Option<I>], items: Vec<T>) -> Vec<T> {
    let mut items = items.into_iter();
    let mut output = Vec::new();
    for input in input.iter() {
        if input.is_some() {
            output.push(items.next().unwrap_or_default());
        } else {
            output.push(T::default());
        }
    }
    output
}

fn assemble_vectors<I, T: Default>(input: &[Vec<I>], items: Vec<T>) -> Vec<Vec<T>> {
    let mut items = items.into_iter();

    let mut output = Vec::new();

    for input in input.iter() {
        output.push(Vec::new());

        for _inner in input.iter() {
            output
                .last_mut()
                .expect("Pushed above")
                .push(items.next().unwrap_or_default());
        }
    }

    output
}

fn cmp_table_ref(left: &TableRef, right: &TableRef) -> bool {
    left == right
}

fn check_self_ref(rel_def: &RelationDef) -> Result<(), DbErr> {
    if rel_def.from_tbl != rel_def.to_tbl {
        return Err(query_err("Relation must be self referencing"));
    }
    if rel_def.is_owner {
        return Err(query_err("Relation must be belongs_to"));
    }
    Ok(())
}

fn check_self_ref_many(rel_def: &RelationDef) -> Result<(), DbErr> {
    if rel_def.from_tbl != rel_def.to_tbl {
        return Err(query_err("Relation must be self referencing"));
    }
    if !rel_def.is_owner {
        return Err(query_err("Relation must not be belongs_to"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    fn cake_model(id: i32) -> sea_orm::tests_cfg::cake::Model {
        let name = match id {
            1 => "apple cake",
            2 => "orange cake",
            3 => "fruit cake",
            4 => "chocolate cake",
            _ => "",
        }
        .to_string();
        sea_orm::tests_cfg::cake::Model { id, name }
    }

    fn fruit_model(id: i32, cake_id: Option<i32>) -> sea_orm::tests_cfg::fruit::Model {
        let name = match id {
            1 => "apple",
            2 => "orange",
            3 => "grape",
            4 => "strawberry",
            _ => "",
        }
        .to_string();
        sea_orm::tests_cfg::fruit::Model { id, name, cake_id }
    }

    fn filling_model(id: i32) -> sea_orm::tests_cfg::filling::Model {
        let name = match id {
            1 => "apple juice",
            2 => "orange jam",
            3 => "chocolate crust",
            4 => "strawberry jam",
            _ => "",
        }
        .to_string();
        sea_orm::tests_cfg::filling::Model {
            id,
            name,
            vendor_id: Some(1),
            ignored_attr: 0,
        }
    }

    fn cake_filling_model(
        cake_id: i32,
        filling_id: i32,
    ) -> sea_orm::tests_cfg::cake_filling::Model {
        sea_orm::tests_cfg::cake_filling::Model {
            cake_id,
            filling_id,
        }
    }

    #[tokio::test]
    async fn test_load_one() {
        use sea_orm::{DbBackend, LoaderTrait, MockDatabase, entity::prelude::*, tests_cfg::*};

        let db = MockDatabase::new(DbBackend::Postgres)
            .append_query_results([[cake_model(1), cake_model(2)]])
            .into_connection();

        let fruits = vec![fruit_model(1, Some(1))];

        let cakes = fruits
            .load_one(cake::Entity::find(), &db)
            .await
            .expect("Should return something");

        assert_eq!(cakes, [Some(cake_model(1))]);
    }

    #[tokio::test]
    async fn test_load_one_same_cake() {
        use sea_orm::{DbBackend, LoaderTrait, MockDatabase, entity::prelude::*, tests_cfg::*};

        let db = MockDatabase::new(DbBackend::Postgres)
            .append_query_results([[cake_model(1), cake_model(2)]])
            .into_connection();

        let fruits = vec![fruit_model(1, Some(1)), fruit_model(2, Some(1))];

        let cakes = fruits
            .load_one(cake::Entity::find(), &db)
            .await
            .expect("Should return something");

        assert_eq!(cakes, [Some(cake_model(1)), Some(cake_model(1))]);
    }

    #[tokio::test]
    async fn test_load_one_empty() {
        use sea_orm::{DbBackend, LoaderTrait, MockDatabase, entity::prelude::*, tests_cfg::*};

        let db = MockDatabase::new(DbBackend::Postgres)
            .append_query_results([[cake_model(1), cake_model(2)]])
            .into_connection();

        let fruits: Vec<fruit::Model> = vec![];

        let cakes = fruits
            .load_one(cake::Entity::find(), &db)
            .await
            .expect("Should return something");

        assert_eq!(cakes, []);
    }

    #[tokio::test]
    async fn test_load_many() {
        use sea_orm::{DbBackend, LoaderTrait, MockDatabase, entity::prelude::*, tests_cfg::*};

        let db = MockDatabase::new(DbBackend::Postgres)
            .append_query_results([[fruit_model(1, Some(1))]])
            .into_connection();

        let cakes = vec![cake_model(1), cake_model(2)];

        let fruits = cakes
            .load_many(fruit::Entity::find(), &db)
            .await
            .expect("Should return something");

        assert_eq!(fruits, [vec![fruit_model(1, Some(1))], vec![]]);
    }

    #[tokio::test]
    async fn test_load_many_same_fruit() {
        use sea_orm::{DbBackend, LoaderTrait, MockDatabase, entity::prelude::*, tests_cfg::*};

        let db = MockDatabase::new(DbBackend::Postgres)
            .append_query_results([[fruit_model(1, Some(1)), fruit_model(2, Some(1))]])
            .into_connection();

        let cakes = vec![cake_model(1), cake_model(2)];

        let fruits = cakes
            .load_many(fruit::Entity::find(), &db)
            .await
            .expect("Should return something");

        assert_eq!(
            fruits,
            [
                vec![fruit_model(1, Some(1)), fruit_model(2, Some(1))],
                vec![]
            ]
        );
    }

    #[tokio::test]
    async fn test_load_many_empty() {
        use sea_orm::{DbBackend, MockDatabase, entity::prelude::*, tests_cfg::*};

        let db = MockDatabase::new(DbBackend::Postgres).into_connection();

        let cakes: Vec<cake::Model> = vec![];

        let fruits = cakes
            .load_many(fruit::Entity::find(), &db)
            .await
            .expect("Should return something");

        let empty_vec: Vec<Vec<fruit::Model>> = vec![];

        assert_eq!(fruits, empty_vec);
    }

    #[tokio::test]
    async fn test_load_many_to_many_base() {
        use sea_orm::{DbBackend, IntoMockRow, LoaderTrait, MockDatabase, tests_cfg::*};

        let db = MockDatabase::new(DbBackend::Postgres)
            .append_query_results([
                [cake_filling_model(1, 1).into_mock_row()],
                [filling_model(1).into_mock_row()],
            ])
            .into_connection();

        let cakes = vec![cake_model(1)];

        let fillings = cakes
            .load_many_to_many(Filling, CakeFilling, &db)
            .await
            .expect("Should return something");

        assert_eq!(fillings, vec![vec![filling_model(1)]]);
    }

    #[tokio::test]
    async fn test_load_many_to_many_complex() {
        use sea_orm::{DbBackend, IntoMockRow, LoaderTrait, MockDatabase, tests_cfg::*};

        let db = MockDatabase::new(DbBackend::Postgres)
            .append_query_results([
                [
                    cake_filling_model(1, 1).into_mock_row(),
                    cake_filling_model(1, 2).into_mock_row(),
                    cake_filling_model(1, 3).into_mock_row(),
                    cake_filling_model(2, 1).into_mock_row(),
                    cake_filling_model(2, 2).into_mock_row(),
                ],
                [
                    filling_model(1).into_mock_row(),
                    filling_model(2).into_mock_row(),
                    filling_model(3).into_mock_row(),
                    filling_model(4).into_mock_row(),
                    filling_model(5).into_mock_row(),
                ],
            ])
            .into_connection();

        let cakes = vec![cake_model(1), cake_model(2), cake_model(3)];

        let fillings = cakes
            .load_many_to_many(Filling, CakeFilling, &db)
            .await
            .expect("Should return something");

        assert_eq!(
            fillings,
            vec![
                vec![filling_model(1), filling_model(2), filling_model(3)],
                vec![filling_model(1), filling_model(2)],
                vec![],
            ]
        );
    }

    #[tokio::test]
    async fn test_load_many_to_many_empty() {
        use sea_orm::{DbBackend, IntoMockRow, LoaderTrait, MockDatabase, tests_cfg::*};

        let db = MockDatabase::new(DbBackend::Postgres)
            .append_query_results([
                [cake_filling_model(1, 1).into_mock_row()],
                [filling_model(1).into_mock_row()],
            ])
            .into_connection();

        let cakes: Vec<cake::Model> = vec![];

        let fillings = cakes
            .load_many_to_many(Filling, CakeFilling, &db)
            .await
            .expect("Should return something");

        let empty_vec: Vec<Vec<filling::Model>> = vec![];

        assert_eq!(fillings, empty_vec);
    }

    #[tokio::test]
    async fn test_load_one_duplicate_keys() {
        use sea_orm::{DbBackend, LoaderTrait, MockDatabase, entity::prelude::*, tests_cfg::*};

        let db = MockDatabase::new(DbBackend::Postgres)
            .append_query_results([[cake_model(1), cake_model(2)]])
            .into_connection();

        let fruits = vec![
            fruit_model(1, Some(1)),
            fruit_model(2, Some(1)),
            fruit_model(3, Some(1)),
            fruit_model(4, Some(1)),
        ];

        let cakes = fruits
            .load_one(cake::Entity::find(), &db)
            .await
            .expect("Should return something");

        assert_eq!(cakes.len(), 4);
        for cake in &cakes {
            assert_eq!(cake, &Some(cake_model(1)));
        }
        let logs = db.into_transaction_log();
        let stmt = &logs[0].statements()[0];

        assert!(stmt.sql.ends_with("= ANY($1)"), "{}", stmt.sql);
        assert_eq!(
            stmt.values,
            Some(sea_query::Values(vec![vec![1].into()])),
            "Duplicate values were not removed"
        );
    }

    #[tokio::test]
    async fn test_load_many_duplicate_keys() {
        use sea_orm::{DbBackend, LoaderTrait, MockDatabase, entity::prelude::*, tests_cfg::*};

        let db = MockDatabase::new(DbBackend::Postgres)
            .append_query_results([[
                fruit_model(1, Some(1)),
                fruit_model(2, Some(1)),
                fruit_model(3, Some(2)),
            ]])
            .into_connection();

        let cakes = vec![cake_model(1), cake_model(1), cake_model(2), cake_model(2)];

        let fruits = cakes
            .load_many(fruit::Entity::find(), &db)
            .await
            .expect("Should return something");

        assert_eq!(
            fruits,
            [
                vec![fruit_model(1, Some(1)), fruit_model(2, Some(1))],
                vec![fruit_model(1, Some(1)), fruit_model(2, Some(1))],
                vec![fruit_model(3, Some(2))],
                vec![fruit_model(3, Some(2))],
            ]
        );

        let logs = db.into_transaction_log();
        let stmt = &logs[0].statements()[0];

        assert!(stmt.sql.ends_with("= ANY($1)"), "{}", stmt.sql);
        assert_eq!(
            stmt.values,
            Some(sea_query::Values(vec![vec![1, 2].into()])),
            "Duplicate values were not removed"
        );
    }

    #[test]
    fn test_prepare_condition_postgres() {
        use super::prepare_condition;
        use crate::{DbBackend, IntoIdentity, entity::prelude::*, tests_cfg::lunch_set};
        use sea_query::{IntoIden, PostgresQueryBuilder, Query, Value, ValueTuple};

        mod parent {
            use crate as sea_orm;
            use crate::entity::prelude::*;

            #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
            #[sea_orm(table_name = "parent")]
            pub struct Model {
                #[sea_orm(primary_key)]
                pub id: i32,
                #[sea_orm(save_as = "citext")]
                pub name: String,
                #[sea_orm(column_type = "JsonBinary")]
                pub tags: Vec<Json>,
            }

            #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
            pub enum Relation {}

            impl ActiveModelBehavior for ActiveModel {}
        }

        fn sql<M: ModelTrait>(
            from: <M::Entity as EntityTrait>::Column,
            keys: impl IntoIterator<Item = Value>,
        ) -> String {
            let keys: Vec<_> = keys.into_iter().map(ValueTuple::One).collect();
            let condition = prepare_condition::<M>(
                &"child".into_iden(),
                &from.into_identity(),
                &"key".into_identity(),
                &keys,
                DbBackend::Postgres,
            )
            .unwrap();
            let sql = Query::select()
                .cond_where(condition)
                .to_string(PostgresQueryBuilder);
            sql.strip_prefix(r#"SELECT  WHERE "#).unwrap().to_owned()
        }

        use parent::{Column, Model};

        assert_eq!(
            sql::<Model>(Column::Id, [None, Some(1), None, Some(2)].map(Value::Int)),
            r#""child"."key" = ANY(ARRAY [1,2])"#
        );
        assert_eq!(
            sql::<Model>(Column::Name, ["a".into(), "b".into()]),
            r#""child"."key" = ANY(CAST(ARRAY ['a','b'] AS citext[]))"#
        );

        // These keep the `IN` list
        assert_eq!(
            sql::<Model>(Column::Id, [Value::Int(None)]),
            r#"("child"."key") IN ((NULL))"#
        );
        assert_eq!(
            sql::<Model>(Column::Id, [vec![1, 2].into(), vec![3].into()]),
            r#"("child"."key") IN ((ARRAY [1,2]), (ARRAY [3]))"#
        );
        assert_eq!(
            sql::<Model>(Column::Tags, [vec![Json::from("a")].into()]),
            r#"("child"."key") IN (('["a"]'))"#
        );
        assert_eq!(
            sql::<lunch_set::Model>(lunch_set::Column::Tea, ["EverydayTea".into()]),
            r#"("child"."key") IN ((CAST('EverydayTea' AS "tea")))"#
        );
        #[cfg(feature = "postgres-vector")]
        assert_eq!(
            sql::<Model>(Column::Id, [PgVector::from(vec![1.0]).into()]),
            r#"("child"."key") IN (('[1]'))"#
        );
    }

    #[cfg(feature = "sqlite-use-json-each-for-3_38")]
    #[test]
    fn test_prepare_condition_sqlite() {
        use super::prepare_condition;
        use crate::{DbBackend, IntoIdentity, tests_cfg::cake};
        use sea_query::{IntoIden, Query, SqliteQueryBuilder, Value, ValueTuple};

        fn build(keys: impl IntoIterator<Item = Value>) -> (String, Vec<Value>) {
            let keys: Vec<_> = keys.into_iter().map(ValueTuple::One).collect();
            let condition = prepare_condition::<cake::Model>(
                &"child".into_iden(),
                &cake::Column::Id.into_identity(),
                &"key".into_identity(),
                &keys,
                DbBackend::Sqlite,
            )
            .unwrap();
            let (sql, values) = Query::select()
                .cond_where(condition)
                .build(SqliteQueryBuilder);
            let sql = sql.strip_prefix(r#"SELECT  WHERE "#).unwrap().to_owned();
            (sql, values.0)
        }

        // One bound value, however many keys there are
        let json_each = r#""child"."key" IN (SELECT +"value" FROM json_each(?) AS "json_each")"#;
        for (keys, array) in [
            (
                [Some(1), None, Some(2), Some(1)].map(Value::Int).to_vec(),
                "[1,2]",
            ),
            (vec!["a".into(), "b\"".into()], r#"["a","b\""]"#),
            (vec![(i64::MAX as u64).into()], "[9223372036854775807]"),
            (vec![Value::Int(None)], "[]"),
        ] {
            assert_eq!(build(keys), (json_each.to_owned(), vec![array.into()]));
        }

        // One key that can't be encoded puts the whole load back on `IN`
        for keys in [
            [1.5.into(), 2.5.into()],
            [1u64.into(), u64::MAX.into()],
            ["a".into(), "a\0b".into()],
        ] {
            assert_eq!(
                build(keys.clone()),
                (r#""child"."key" IN (?, ?)"#.to_owned(), keys.to_vec())
            );
        }
    }

    #[test]
    fn test_assemble_vectors() {
        use super::assemble_vectors;

        assert_eq!(
            assemble_vectors(&[vec![1], vec![], vec![2, 3], vec![]], vec![11, 22, 33]),
            [vec![11], vec![], vec![22, 33], vec![]]
        );
    }
}
