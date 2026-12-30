// AI-generated: test file
//! SQLite integration test: verify LIKE escaping with actual database execution.
//! Run: cargo test -p sea-orm --test like_escape_sqlite --features sqlx-sqlite,runtime-tokio

#[cfg(all(feature = "sqlx-sqlite", feature = "runtime-tokio"))]
mod tests {
    use sea_orm::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "item")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub name: String,
    }

    impl ActiveModelBehavior for ActiveModel {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    async fn setup_db() -> DatabaseConnection {
        let db = Database::connect("sqlite::memory:").await.unwrap();
        db.execute_unprepared(
            "CREATE TABLE item (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL)",
        )
        .await
        .unwrap();

        // Insert test data
        let rows = vec![
            "cheese",
            "100%_match",
            "100_items",
            "100abc",
            "back\\slash",
            "normal",
            "",
            "日本語テスト",
            "it's quoted",
            "percent%middle",
            "under_score",
        ];
        for name in rows {
            db.execute_unprepared(&format!("INSERT INTO item (name) VALUES ('{}')", name.replace('\'', "''")))
                .await
                .unwrap();
        }
        db
    }

    #[tokio::test]
    async fn starts_with_literal_percent() {
        let db = setup_db().await;
        let results = Entity::find()
            .filter(Column::Name.starts_with("100%"))
            .all(&db)
            .await
            .unwrap();
        let names: Vec<_> = results.iter().map(|r| r.name.as_str()).collect();
        // Should match "100%_match" only, NOT "100_items" or "100abc"
        assert_eq!(names, vec!["100%_match"]);
    }

    #[tokio::test]
    async fn contains_literal_underscore() {
        let db = setup_db().await;
        let results = Entity::find()
            .filter(Column::Name.contains("_"))
            .all(&db)
            .await
            .unwrap();
        let names: Vec<_> = results.iter().map(|r| r.name.as_str()).collect();
        // Should match strings containing literal '_'
        assert!(names.contains(&"100%_match"));
        assert!(names.contains(&"100_items"));
        assert!(names.contains(&"under_score"));
        // Should NOT match "cheese", "normal", "100abc"
        assert!(!names.contains(&"cheese"));
        assert!(!names.contains(&"normal"));
        assert!(!names.contains(&"100abc"));
    }

    #[tokio::test]
    async fn ends_with_literal_backslash() {
        let db = setup_db().await;
        let results = Entity::find()
            .filter(Column::Name.ends_with("\\slash"))
            .all(&db)
            .await
            .unwrap();
        let names: Vec<_> = results.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, vec!["back\\slash"]);
    }

    #[tokio::test]
    async fn contains_empty_string() {
        let db = setup_db().await;
        let results = Entity::find()
            .filter(Column::Name.contains(""))
            .all(&db)
            .await
            .unwrap();
        // Empty pattern matches everything
        assert_eq!(results.len(), 11);
    }

    #[tokio::test]
    async fn contains_unicode() {
        let db = setup_db().await;
        let results = Entity::find()
            .filter(Column::Name.contains("テスト"))
            .all(&db)
            .await
            .unwrap();
        let names: Vec<_> = results.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, vec!["日本語テスト"]);
    }

    #[tokio::test]
    async fn contains_quote() {
        let db = setup_db().await;
        let results = Entity::find()
            .filter(Column::Name.contains("'"))
            .all(&db)
            .await
            .unwrap();
        let names: Vec<_> = results.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, vec!["it's quoted"]);
    }

    #[tokio::test]
    async fn starts_with_no_special_chars() {
        let db = setup_db().await;
        let results = Entity::find()
            .filter(Column::Name.starts_with("chee"))
            .all(&db)
            .await
            .unwrap();
        let names: Vec<_> = results.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, vec!["cheese"]);
    }

    #[tokio::test]
    async fn contains_percent_middle() {
        let db = setup_db().await;
        let results = Entity::find()
            .filter(Column::Name.contains("t%m"))
            .all(&db)
            .await
            .unwrap();
        let names: Vec<_> = results.iter().map(|r| r.name.as_str()).collect();
        // "percent%middle" contains literal "t%m"
        assert_eq!(names, vec!["percent%middle"]);
    }

    #[tokio::test]
    async fn raw_like_still_works() {
        let db = setup_db().await;
        // Raw like() should still treat % as wildcard
        let results = Entity::find()
            .filter(Column::Name.like("100%"))
            .all(&db)
            .await
            .unwrap();
        // Should match everything starting with "100"
        assert!(results.len() >= 3); // 100%_match, 100_items, 100abc
    }

    #[tokio::test]
    async fn consecutive_wildcards() {
        let db = setup_db().await;
        let results = Entity::find()
            .filter(Column::Name.contains("%_"))
            .all(&db)
            .await
            .unwrap();
        let names: Vec<_> = results.iter().map(|r| r.name.as_str()).collect();
        // Only "100%_match" contains literal "%_"
        assert_eq!(names, vec!["100%_match"]);
    }
}
