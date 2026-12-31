use super::DeriveActiveEnum;
use proc_macro2::TokenStream;
use quote::quote;

impl DeriveActiveEnum<'_> {
    pub(super) fn impl_try_getable(&self, tokens: &mut TokenStream) {
        let Self {
            ident,
            enum_name,
            storage,
            ..
        } = self;
        let is_enum = storage.is_native_enum();
        let sqlx_postgres = cfg!(feature = "sqlx-postgres") && is_enum;
        let pg_get = sqlx_postgres.then(|| {
            quote! {
                if let Some(result) = res.try_get_from_sqlx_postgres(idx) {
                    return result;
                }
            }
        });
        let pg_get_optional = sqlx_postgres.then(|| {
            quote! {
                if let Some(result) = res.try_get_from_sqlx_postgres_optional(idx) {
                    return result;
                }
            }
        });
        let (read_type, convert) = if is_enum {
            (
                quote!(String),
                quote!(<Self as std::convert::TryFrom<&str>>::try_from(
                    value.as_str()
                )),
            )
        } else {
            (
                quote!(<Self as sea_orm::ActiveEnum>::Value),
                quote!(<Self as sea_orm::ActiveEnum>::try_from_value(&value)),
            )
        };

        tokens.extend(quote! {
            #[automatically_derived]
            impl sea_orm::TryGetable for #ident {
                fn try_get_by<I: sea_orm::ColIdx>(res: &sea_orm::QueryResult, idx: I) -> std::result::Result<Self, sea_orm::TryGetError> {
                    #pg_get
                    let value = <#read_type as sea_orm::TryGetable>::try_get_by(res, idx)?;
                    #convert.map_err(sea_orm::TryGetError::DbErr)
                }

                fn try_get_by_optional<I: sea_orm::ColIdx>(res: &sea_orm::QueryResult, idx: I) -> std::result::Result<Option<Self>, sea_orm::TryGetError> {
                    #pg_get_optional
                    <#read_type as sea_orm::TryGetable>::try_get_by_optional(res, idx)?
                        .map(|value| #convert.map_err(sea_orm::TryGetError::DbErr))
                        .transpose()
                }
            }
        });

        if sqlx_postgres {
            tokens.extend(quote! {
                #[automatically_derived]
                impl sea_orm::sqlx::Type<sea_orm::sqlx::Postgres> for #ident {
                    fn type_info() -> sea_orm::sqlx::postgres::PgTypeInfo {
                        sea_orm::sqlx::postgres::PgTypeInfo::with_name(#enum_name)
                    }
                }

                #[automatically_derived]
                impl<'r> sea_orm::sqlx::decode::Decode<'r, sea_orm::sqlx::Postgres> for #ident {
                    fn decode(
                        value: sea_orm::sqlx::postgres::PgValueRef<'r>,
                    ) -> std::result::Result<
                        Self,
                        std::boxed::Box<
                            dyn std::error::Error + 'static + std::marker::Send + std::marker::Sync,
                        >,
                    > {
                        let value = <&'r str as sea_orm::sqlx::decode::Decode<
                            'r,
                            sea_orm::sqlx::Postgres,
                        >>::decode(value)?;

                        <Self as std::convert::TryFrom<&str>>::try_from(value)
                            .map_err(|_| format!("invalid value {:?} for enum {}", value, stringify!(#ident)).into())
                    }
                }

                #[automatically_derived]
                impl sea_orm::sqlx::postgres::PgHasArrayType for #ident {
                    fn array_type_info() -> sea_orm::sqlx::postgres::PgTypeInfo {
                        sea_orm::sqlx::postgres::PgTypeInfo::array_of(#enum_name)
                    }
                }
            });
        }

        if cfg!(feature = "postgres-array") {
            tokens.extend(quote! {
                #[automatically_derived]
                impl sea_orm::sea_query::postgres_array::NotU8 for #ident {}

                #[automatically_derived]
                impl sea_orm::TryGetableArray for #ident {
                    fn try_get_by<I: sea_orm::ColIdx>(res: &sea_orm::QueryResult, idx: I) -> std::result::Result<Vec<Self>, sea_orm::TryGetError> {
                        #pg_get
                        <<Self as sea_orm::ActiveEnum>::Value as sea_orm::ActiveEnumValue>::try_get_vec_by(res, idx)?
                            .into_iter()
                            .map(|value| <Self as sea_orm::ActiveEnum>::try_from_value(&value).map_err(Into::into))
                            .collect()
                    }

                    fn try_get_by_optional<I: sea_orm::ColIdx>(
                        res: &sea_orm::QueryResult,
                        idx: I,
                    ) -> std::result::Result<Option<Vec<Self>>, sea_orm::TryGetError> {
                        #pg_get_optional
                        <<Self as sea_orm::ActiveEnum>::Value as sea_orm::ActiveEnumValue>::try_get_vec_by_optional(res, idx)?
                            .map(|values| {
                                values.into_iter()
                                    .map(|value| <Self as sea_orm::ActiveEnum>::try_from_value(&value).map_err(Into::into))
                                    .collect()
                            })
                            .transpose()
                    }
                }
            });
        }
    }
}
