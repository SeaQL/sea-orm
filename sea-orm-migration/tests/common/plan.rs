//! Entity-first planning helpers for integration tests.
#![allow(dead_code)] // shared by test binaries using different parts

use sea_orm::{DatabaseConnection, DbErr, Decisions, Plan, Schema};
use sea_orm_migration::{EntitySet, SchemaBuilder};

/// Plan plus its rendered SQL.
#[derive(Debug)]
pub struct Planned {
    pub plan: Plan,
    pub sql: Vec<String>,
}

impl Planned {
    pub fn sql_upper(&self) -> String {
        self.sql.join(" ").to_uppercase()
    }

    /// Answer first question with its first choice.
    pub fn first_choice(&self) -> Decisions {
        let q = &self.plan.questions[0];
        Decisions {
            answers: [(q.id.clone(), q.choices[0].id.clone())].into(),
        }
    }

    /// Answer first question `Unrelated`.
    pub fn unrelated(&self) -> Decisions {
        Decisions {
            answers: [(
                self.plan.questions[0].id.clone(),
                sea_orm::ChoiceId::Unrelated,
            )]
            .into(),
        }
    }
}

/// Plan `builder` against `db`. Applies nothing.
pub async fn plan_builder(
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

/// Plan `set` against `db`, migration table excluded. Applies nothing.
pub async fn plan_with(
    db: &DatabaseConnection,
    set: impl EntitySet,
    decisions: &Decisions,
) -> Result<Planned, DbErr> {
    let builder = set
        .register(Schema::new(db.get_database_backend()).builder())
        .exclude("seaql_migrations");
    plan_builder(db, &builder, decisions).await
}

/// Plan `builder` without decisions, then execute it.
pub async fn apply_plan(
    db: &DatabaseConnection,
    builder: &SchemaBuilder,
) -> Result<Planned, DbErr> {
    use sea_orm::ConnectionTrait;
    let planned = plan_builder(db, builder, &Default::default()).await?;
    assert!(planned.plan.is_complete(), "{:?}", planned.plan.questions);
    for sql in &planned.sql {
        db.execute_unprepared(sql).await?;
    }
    Ok(planned)
}
