//! CLI that `sea-orm-cli entity` drives: diffs `Entities` against the database.

#[tokio::main]
async fn main() {
    sea_orm_migration::entity_cli::run_cli(entity::Entities, migration::Migrator).await;
}
