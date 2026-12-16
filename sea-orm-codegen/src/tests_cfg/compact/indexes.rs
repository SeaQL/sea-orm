//! An entity definition for testing table index creation.
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "indexes")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub indexes_id: i32,
    #[sea_orm(unique)]
    pub unique_attr: i32,
    #[sea_orm(unique_key = "my_unique")]
    pub unique_key_a: String,
    #[sea_orm(unique_key = "my_unique")]
    pub unique_key_b: String,
    #[sea_orm(unique_key = "list_position", unique_key = "list_title")]
    pub list_id: i32,
    #[sea_orm(unique_key = "list_title")]
    pub title: String,
    #[sea_orm(unique_key = "list_position")]
    pub position: i32,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
