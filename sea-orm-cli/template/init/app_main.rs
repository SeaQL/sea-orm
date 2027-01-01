use sea_orm::{Database, EntityTrait};

#[tokio::main]
async fn main() -> Result<(), sea_orm::DbErr> {
    dotenvy::dotenv().ok();
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL not set");
    let db = Database::connect(url).await?;
    let posts = entity::post::Entity::find().all(&db).await?;
    println!("{} posts", posts.len());
    Ok(())
}
