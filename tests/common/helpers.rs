use sea_orm::sea_query::{Alias, Condition, Expr, Query};
use sea_orm::{DatabaseConnection, DbBackend, DbErr, query::*};

#[cfg(all(feature = "schema-sync", feature = "sqlx-dep"))]
use sea_orm::{Decisions, Plan, SchemaBuilder};

/// Plan plus its rendered SQL.
#[cfg(all(feature = "schema-sync", feature = "sqlx-dep"))]
#[derive(Debug)]
pub struct Planned {
    pub plan: Plan,
    pub sql: Vec<String>,
}

/// Entity-first plan of `builder` against `db`. Applies nothing.
///
/// Requires `sqlx-dep`: `sea_schema::Connection` for `DatabaseConnection` needs a real backend.
#[cfg(all(feature = "schema-sync", feature = "sqlx-dep"))]
pub async fn plan_with(
    db: &DatabaseConnection,
    builder: &SchemaBuilder,
    decisions: &Decisions,
) -> Result<Planned, DbErr> {
    let current = sea_orm::current_namespace(db).await?;
    let entities = sea_orm::scan_entities(builder, current.as_deref());
    let live = sea_orm::scan_database(db, &entities, &builder.scan_options()).await?;
    let plan = sea_orm::plan(&live, &entities, decisions, &Default::default())?;
    let sql = sea_orm::render(
        &plan.operations,
        db.get_database_backend(),
        current.as_deref(),
    )?
    .into_iter()
    .map(|s| s.stmt.sql)
    .collect();
    Ok(Planned { plan, sql })
}

/// [`plan_with`] without decisions, then executes it; follow-up existence checks are meaningful.
#[cfg(all(feature = "schema-sync", feature = "sqlx-dep"))]
pub async fn plan_and_apply(
    db: &DatabaseConnection,
    builder: SchemaBuilder,
) -> Result<Planned, DbErr> {
    let planned = plan_with(db, &builder, &Default::default()).await?;
    assert!(planned.plan.is_complete(), "{:?}", planned.plan.questions);
    for sql in &planned.sql {
        db.execute_unprepared(sql).await?;
    }
    Ok(planned)
}

pub async fn table_exists(db: &DatabaseConnection, table: &str) -> Result<bool, DbErr> {
    match db.get_database_backend() {
        #[cfg(feature = "sqlx-postgres")]
        DbBackend::Postgres => {
            let row = db
                .query_one(
                    Query::select()
                        .expr(Expr::cust("COUNT(*) > 0"))
                        .from((Alias::new("information_schema"), Alias::new("tables")))
                        .cond_where(
                            Condition::all()
                                .add(Expr::cust("table_schema = CURRENT_SCHEMA()"))
                                .add(Expr::col("table_name").eq(table)),
                        ),
                )
                .await?;
            Ok(row
                .map(|r| r.try_get_by_index::<bool>(0).unwrap_or(false))
                .unwrap_or(false))
        }
        #[cfg(feature = "sqlx-mysql")]
        DbBackend::MySql => {
            let row = db
                .query_one(
                    Query::select()
                        .expr(Expr::cust("COUNT(*) > 0"))
                        .from((Alias::new("information_schema"), Alias::new("tables")))
                        .cond_where(
                            Condition::all()
                                .add(Expr::cust("table_schema = DATABASE()"))
                                .add(Expr::col("table_name").eq(table)),
                        ),
                )
                .await?;
            Ok(row
                .map(|r| r.try_get_by_index::<bool>(0).unwrap_or(false))
                .unwrap_or(false))
        }
        #[cfg(any(feature = "sqlx-sqlite", feature = "rusqlite"))]
        DbBackend::Sqlite => {
            let row = db
                .query_one(
                    Query::select()
                        .expr(Expr::cust("COUNT(*) > 0"))
                        .from(Alias::new("sqlite_master"))
                        .cond_where(
                            Condition::all()
                                .add(Expr::col("type").eq("table"))
                                .add(Expr::col("name").eq(table)),
                        ),
                )
                .await?;
            Ok(row
                .map(|r| r.try_get_by_index::<bool>(0).unwrap_or(false))
                .unwrap_or(false))
        }
        _ => Ok(false),
    }
}

pub async fn column_exists(
    db: &DatabaseConnection,
    table: &str,
    column: &str,
) -> Result<bool, DbErr> {
    match db.get_database_backend() {
        #[cfg(feature = "sqlx-postgres")]
        DbBackend::Postgres => {
            let row = db
                .query_one(
                    Query::select()
                        .expr(Expr::cust("COUNT(*) > 0"))
                        .from((Alias::new("information_schema"), Alias::new("columns")))
                        .cond_where(
                            Condition::all()
                                .add(Expr::cust("table_schema = CURRENT_SCHEMA()"))
                                .add(Expr::col("table_name").eq(table))
                                .add(Expr::col("column_name").eq(column)),
                        ),
                )
                .await?;
            Ok(row
                .map(|r| r.try_get_by_index::<bool>(0).unwrap_or(false))
                .unwrap_or(false))
        }
        #[cfg(feature = "sqlx-mysql")]
        DbBackend::MySql => {
            let row = db
                .query_one(
                    Query::select()
                        .expr(Expr::cust("COUNT(*) > 0"))
                        .from((Alias::new("information_schema"), Alias::new("columns")))
                        .cond_where(
                            Condition::all()
                                .add(Expr::cust("table_schema = DATABASE()"))
                                .add(Expr::col("table_name").eq(table))
                                .add(Expr::col("column_name").eq(column)),
                        ),
                )
                .await?;
            Ok(row
                .map(|r| r.try_get_by_index::<bool>(0).unwrap_or(false))
                .unwrap_or(false))
        }
        #[cfg(any(feature = "sqlx-sqlite", feature = "rusqlite"))]
        DbBackend::Sqlite => {
            let rows = db
                .query_all_raw(sea_orm::Statement::from_string(
                    DbBackend::Sqlite,
                    format!("PRAGMA table_info(\"{table}\")"),
                ))
                .await?;
            Ok(rows.iter().any(|r| {
                r.try_get_by_index::<String>(1)
                    .map(|n| n == column)
                    .unwrap_or(false)
            }))
        }
        _ => Ok(false),
    }
}
