use proc_macro2::{Ident, TokenStream};
use quote::{ToTokens, quote};

pub(crate) struct DeriveFromJsonQueryResult<'a>(pub(crate) &'a Ident);

impl ToTokens for DeriveFromJsonQueryResult<'_> {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        let ident = self.0;
        tokens.extend(quote! {
            #[automatically_derived]
            impl sea_orm::TryGetableFromJson for #ident {
                fn try_get_from_json_optional<I: sea_orm::ColIdx>(
                    res: &sea_orm::QueryResult,
                    idx: I,
                ) -> std::result::Result<Option<Self>, sea_orm::TryGetError> {
                    res.try_get_from_json_optional(idx)
                }
            }

            #[automatically_derived]
            impl std::convert::From<#ident> for sea_orm::Value {
                fn from(source: #ident) -> Self {
                    sea_orm::Value::Json(
                        Some(std::boxed::Box::new(
                            serde_json::to_value(&source)
                                .expect(concat!("Failed to serialize '", stringify!(#ident), "'"))
                        ))
                    )
                }
            }

            #[automatically_derived]
            impl sea_orm::sea_query::ValueType for #ident {
                fn try_from(v: sea_orm::Value) -> Result<Self, sea_orm::sea_query::ValueTypeErr> {
                    match v {
                        sea_orm::Value::Json(Some(json)) => {
                            serde_json::from_value(*json).map_err(|_| sea_orm::sea_query::ValueTypeErr)
                        }
                        _ => Err(sea_orm::sea_query::ValueTypeErr),
                    }
                }

                fn type_name() -> String {
                    stringify!(#ident).to_owned()
                }

                fn array_type() -> sea_orm::sea_query::ArrayType {
                    sea_orm::sea_query::ArrayType::Json
                }

                fn column_type() -> sea_orm::sea_query::ColumnType {
                    sea_orm::sea_query::ColumnType::Json
                }
            }

            #[automatically_derived]
            impl sea_orm::sea_query::Nullable for #ident {
                fn null() -> sea_orm::Value {
                    sea_orm::Value::Json(None)
                }
            }

            #[automatically_derived]
            impl sea_orm::IntoActiveValue<#ident> for #ident {
                fn into_active_value(self) -> sea_orm::ActiveValue<#ident> {
                    sea_orm::ActiveValue::set(self)
                }
            }
        });

        #[cfg(feature = "postgres-array")]
        tokens.extend(quote! {
            #[automatically_derived]
            impl sea_orm::sea_query::postgres_array::NotU8 for #ident {}
        });
    }
}
