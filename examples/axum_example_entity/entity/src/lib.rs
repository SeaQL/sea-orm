pub mod post;

/// Entities `sea-orm-cli entity sync` compares with the database. Register each one here.
pub struct Entities;

impl sea_orm_migration::EntitySet for Entities {
    fn register(
        self,
        builder: sea_orm_migration::SchemaBuilder,
    ) -> sea_orm_migration::SchemaBuilder {
        builder.register(post::Entity)
    }
}
