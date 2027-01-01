use sea_orm::Database;

#[tokio::main]
async fn main() -> Result<(), sea_orm::DbErr> {
    dotenvy::dotenv().ok();
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL not set");
    let db = Database::connect(url).await?;
    db.ping().await?;
    println!("Connected");
    Ok(())
}
