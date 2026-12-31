use ::sea_orm::strum::IntoEnumIterator;
use sea_orm_macros::EnumIter;

mod sea_orm {}

#[derive(Debug, PartialEq, EnumIter)]
#[strum(crate = "crate")]
pub enum Value<T>
where
    T: Default,
{
    Empty,
    #[strum(disabled)]
    Skipped,
    Pair(T, bool),
    Named {
        value: T,
    },
}

#[test]
fn iter_yields_enabled_variants_in_order_with_default_fields() {
    assert_eq!(
        Value::<i32>::iter().collect::<Vec<_>>(),
        [
            Value::Empty,
            Value::Pair(0, false),
            Value::Named { value: 0 }
        ]
    );
}
