use std::str::FromStr;

use sea_orm::Iden;
use sea_orm::Iterable;
use sea_orm::prelude::*;
use sea_orm_macros::DeriveEntityModel;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "user", rename_all = "camelCase")]
pub struct Model {
    #[sea_orm(primary_key)]
    id: i32,
    username: String,
    first_name: String,
    middle_name: String,
    #[sea_orm(column_name = "lAsTnAmE")]
    last_name: String,
    orders_count: i32,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

#[test]
fn test_column_names() {
    let columns: Vec<String> = Column::iter().map(|item| item.to_string()).collect();

    assert_eq!(
        columns,
        vec![
            "id",
            "username",
            "firstName",
            "middleName",
            "lAsTnAmE",
            "ordersCount",
        ]
    );

    let col =
        Column::from_str("firstName").expect("column from str should recognize column_name attr");
    assert!(matches!(col, Column::FirstName));
    let col =
        Column::from_str("first_name").expect("column from str should recognize column_name attr");
    assert!(matches!(col, Column::FirstName));

    let col =
        Column::from_str("lastName").expect("column from str should recognize column_name attr");
    assert!(matches!(col, Column::LastName));
    let col =
        Column::from_str("last_name").expect("column from str should recognize column_name attr");
    assert!(matches!(col, Column::LastName));
    let col =
        Column::from_str("lAsTnAmE").expect("column from str should recognize column_name attr");
    assert!(matches!(col, Column::LastName));
}

mod model_ex {
    use sea_orm::{DbBackend, QueryTrait, entity::prelude::*};

    type Label = String;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "account")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        #[sea_orm(unique, unique_key = "address", enum_name = "LoginEmail")]
        #[sea_orm(column_type = "Char(Some(64))")]
        pub email: String,
        #[sea_orm(unique_key = "address")]
        pub r#type: i32,
        #[sea_orm(column_type = "String (StringLen::N(64))")]
        pub label: Option<Label>,
    }

    impl ActiveModelBehavior for ActiveModel {}

    #[test]
    fn unique_key_methods_filter_by_the_declared_columns_in_field_order() {
        let backend = DbBackend::Postgres;
        let email = "me@example.com";
        let by_email = Entity::find()
            .filter(Column::LoginEmail.eq(email))
            .build(backend);
        let mut loader = Entity::load().filter_by_email(email);

        assert_eq!(Entity::find_by_email(email).build(backend), by_email);
        assert_eq!(backend.build(QueryFilter::query(&mut loader)), by_email);
        assert_eq!(
            Entity::delete_by_address((email.to_owned(), 2)).build(backend),
            Entity::delete_many()
                .filter(Column::LoginEmail.eq(email))
                .filter(Column::Type.eq(2))
                .build(backend)
        );
    }

    #[test]
    fn typed_columns_use_the_explicit_type_or_fall_back_to_the_field_type() {
        assert!(matches!(
            COLUMN.label,
            sea_orm::StringColumnNullable(Column::Label)
        ));
        assert!(matches!(
            COLUMN.email,
            sea_orm::StringColumn(Column::LoginEmail)
        ));
    }
}

#[allow(dead_code)]
mod query_parameter_name_collisions {
    use sea_orm::entity::prelude::*;
    use sea_orm_macros::{DeriveEntityModel, FromQueryResult};

    #[derive(FromQueryResult)]
    struct QueryResultProjection {
        row: String,
        pre: String,
    }

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "query_parameter_name_collision")]
    pub struct Model {
        #[sea_orm(primary_key)]
        id: i32,
        row: String,
        pre: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}
