use super::entity;
use crate::{ConnectionTrait, DbErr, EntityTrait, RelationDef, Schema};

#[derive(Debug, Default)]
pub struct RbacCreateTablesParams {
    pub user_override_relation: Option<RelationDef>,
    pub user_role_relation: Option<RelationDef>,
}

/// Create RBAC tables, will currently fail if any of them already exsits
#[cfg_attr(
    not(feature = "sync"),
    expect(
        clippy::large_futures,
        reason = "ConnectionTrait::execute overrides may borrow the table builder across the await"
    )
)]
pub fn create_tables<C: ConnectionTrait>(
    db: &C,
    mut params: RbacCreateTablesParams,
) -> impl Future<Output = Result<(), DbErr>> {
    async move {
        create_table(db, entity::permission::Entity, None).await?;
        create_table(db, entity::resource::Entity, None).await?;
        create_table(db, entity::role::Entity, None).await?;
        create_table(db, entity::role_hierarchy::Entity, None).await?;
        create_table(db, entity::role_permission::Entity, None).await?;
        create_table(
            db,
            entity::user_override::Entity,
            Some(&mut params.user_override_relation),
        )
        .await?;
        create_table(
            db,
            entity::user_role::Entity,
            Some(&mut params.user_role_relation),
        )
        .await?;

        Ok(())
    }
}

/// All tables associated with RBAC, created by SeaORM
pub fn all_tables() -> Vec<&'static str> {
    use crate::EntityName;

    vec![
        entity::permission::Entity.table_name(),
        entity::resource::Entity.table_name(),
        entity::role::Entity.table_name(),
        entity::role_hierarchy::Entity.table_name(),
        entity::role_permission::Entity.table_name(),
        entity::user_override::Entity.table_name(),
        entity::user_role::Entity.table_name(),
    ]
}

async fn create_table<C, E>(
    db: &C,
    entity: E,
    rel: Option<&mut Option<RelationDef>>,
) -> Result<(), DbErr>
where
    C: ConnectionTrait,
    E: EntityTrait,
{
    let backend = db.get_database_backend();
    let schema = Schema::new(backend);

    {
        let mut stmt = schema.create_table_from_entity(entity);
        if let Some(rel) = rel.and_then(Option::take) {
            stmt.foreign_key(&mut rel.into());
        }
        db.execute(&stmt).await?;
    }

    for stmt in schema.create_index_from_entity(entity) {
        db.execute(&stmt).await?;
    }

    Ok(())
}
