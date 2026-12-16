use super::attributes::{define_attrs, parse_optional_attr};
use super::value_type_match::{
    array_type_expr, can_try_from_u64, column_type_expr, option_inner_type,
};
use proc_macro2::{Ident, Span, TokenStream};
use quote::{ToTokens, quote, quote_spanned};
use syn::{
    Data, DataStruct, DeriveInput, Expr, Field, Fields, LitStr, Type, parse_quote, spanned::Spanned,
};

define_attrs! { sea_orm =>
    struct ValueTypeAttrs {
        column_type: Option<LitStr>,
        array_type: Option<LitStr>,
        value_type: Option<LitStr>,
        from_str: Option<LitStr>,
        to_str: Option<LitStr>,
        try_from_u64: bool,
        try_getable_array: bool,
    }
}

enum Storage<'a> {
    TupleStruct {
        field: &'a Field,
        inner: &'a Type,
        array_type: Option<Expr>,
        try_from_u64: bool,
        try_getable_array: bool,
    },
    String {
        from_str: Expr,
        to_str: Expr,
    },
}

pub(crate) struct DeriveValueType<'a> {
    ident: &'a Ident,
    column_type: Option<Expr>,
    storage: Storage<'a>,
}

impl<'a> TryFrom<&'a DeriveInput> for DeriveValueType<'a> {
    type Error = syn::Error;

    fn try_from(input: &'a DeriveInput) -> syn::Result<Self> {
        let attrs = ValueTypeAttrs::try_from(input.attrs.as_slice())?;
        let storage = if let Some(value_type) = &attrs.value_type {
            if value_type.value() != "String" {
                return Err(syn::Error::new(
                    value_type.span(),
                    r#"`value_type` only supports "String""#,
                ));
            }
            Storage::String {
                from_str: parse_optional_attr("from_str", attrs.from_str.as_ref())?
                    .unwrap_or_else(|| parse_quote!(std::str::FromStr::from_str)),
                to_str: parse_optional_attr("to_str", attrs.to_str.as_ref())?
                    .unwrap_or_else(|| parse_quote!(std::string::ToString::to_string)),
            }
        } else {
            let field = tuple_field(input)?;
            let inner = option_inner_type(&field.ty).unwrap_or(&field.ty);
            Storage::TupleStruct {
                field,
                inner,
                array_type: parse_optional_attr("array_type", attrs.array_type.as_ref())?,
                try_from_u64: attrs.try_from_u64 || can_try_from_u64(inner),
                try_getable_array: attrs.try_getable_array,
            }
        };

        Ok(Self {
            ident: &input.ident,
            column_type: parse_optional_attr("column_type", attrs.column_type.as_ref())?,
            storage,
        })
    }
}

impl ToTokens for DeriveValueType<'_> {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        self.impl_into_value(tokens);
        self.impl_try_getable(tokens);
        self.impl_value_type(tokens);
        self.impl_nullable(tokens);

        let ident = self.ident;
        tokens.extend(quote_spanned! {Span::mixed_site()=>
            #[automatically_derived]
            impl sea_orm::IntoActiveValue<#ident> for #ident {
                fn into_active_value(self) -> sea_orm::ActiveValue<#ident> {
                    sea_orm::ActiveValue::Set(self)
                }
            }
        });

        if cfg!(feature = "postgres-array") {
            tokens.extend(quote! {
                #[automatically_derived]
                impl sea_orm::sea_query::postgres_array::NotU8 for #ident {}
            });
        }

        let Storage::TupleStruct {
            field,
            try_from_u64,
            try_getable_array,
            ..
        } = &self.storage
        else {
            return;
        };

        if *try_from_u64 {
            self.impl_try_from_u64(tokens);
        }
        if cfg!(feature = "postgres-array") && *try_getable_array {
            self.impl_try_getable_array(tokens, &field.ty);
        }
    }
}

impl DeriveValueType<'_> {
    fn impl_into_value(&self, tokens: &mut TokenStream) {
        let ident = self.ident;
        let span = Span::mixed_site();
        let into_value = match &self.storage {
            Storage::TupleStruct { .. } => quote_spanned!(span=> source.0.into()),
            Storage::String { to_str, .. } => quote_spanned!(span=> (#to_str)(&source).into()),
        };

        tokens.extend(quote_spanned! {span=>
            #[automatically_derived]
            impl std::convert::From<#ident> for sea_orm::Value {
                fn from(source: #ident) -> Self {
                    #into_value
                }
            }
        });
    }

    fn impl_try_getable(&self, tokens: &mut TokenStream) {
        let ident = self.ident;
        let span = Span::mixed_site();
        let (try_get, try_get_optional) = match &self.storage {
            Storage::TupleStruct { field, .. } => {
                let ty = &field.ty;
                (
                    quote_spanned!(span=> <#ty as sea_orm::TryGetable>::try_get_by(res, idx).map(Self)),
                    quote_spanned! {span=>
                        <#ty as sea_orm::TryGetable>::try_get_by_optional(res, idx)
                            .map(|value| value.map(Self))
                    },
                )
            }
            Storage::String { from_str, .. } => (
                quote_spanned! {span=>
                    let string = <String as sea_orm::TryGetable>::try_get_by(res, idx)?;
                    (#from_str)(&string).map_err(|err| {
                        sea_orm::TryGetError::DbErr(sea_orm::DbErr::TryIntoErr {
                            from: "String",
                            into: stringify!(#ident),
                            source: std::sync::Arc::new(err),
                        })
                    })
                },
                quote_spanned! {span=>
                    <String as sea_orm::TryGetable>::try_get_by_optional(res, idx)?
                        .map(|string| (#from_str)(&string).map_err(|err| {
                            sea_orm::TryGetError::DbErr(sea_orm::DbErr::Type(format!("{:?}", err)))
                        }))
                        .transpose()
                },
            ),
        };

        tokens.extend(quote_spanned! {span=>
            #[automatically_derived]
            impl sea_orm::TryGetable for #ident {
                fn try_get_by<I: sea_orm::ColIdx>(res: &sea_orm::QueryResult, idx: I)
                    -> std::result::Result<Self, sea_orm::TryGetError> {
                    #try_get
                }

                fn try_get_by_optional<I: sea_orm::ColIdx>(res: &sea_orm::QueryResult, idx: I)
                    -> std::result::Result<Option<Self>, sea_orm::TryGetError> {
                    #try_get_optional
                }
            }
        });
    }

    fn impl_value_type(&self, tokens: &mut TokenStream) {
        let ident = self.ident;
        let span = Span::mixed_site();
        let (try_from, column_type, array_type) = match &self.storage {
            Storage::TupleStruct {
                field,
                inner,
                array_type,
                ..
            } => {
                let ty = &field.ty;
                (
                    quote_spanned!(span=> <#ty as sea_orm::sea_query::ValueType>::try_from(v).map(Self)),
                    column_type_expr(self.column_type.as_ref(), inner, field.span()),
                    array_type_expr(array_type.as_ref(), inner, field.span()),
                )
            }
            Storage::String { from_str, .. } => {
                let column_type = match &self.column_type {
                    Some(ty) => quote!(sea_orm::sea_query::ColumnType::#ty),
                    None => quote!(sea_orm::sea_query::ColumnType::String(
                        sea_orm::sea_query::StringLen::None
                    )),
                };
                (
                    quote_spanned! {span=>
                        let string = <String as sea_orm::sea_query::ValueType>::try_from(v)?;
                        (#from_str)(&string).map_err(|_| sea_orm::sea_query::ValueTypeErr)
                    },
                    column_type,
                    quote!(sea_orm::sea_query::ArrayType::String),
                )
            }
        };

        tokens.extend(quote_spanned! {span=>
            #[automatically_derived]
            impl sea_orm::sea_query::ValueType for #ident {
                fn try_from(v: sea_orm::Value) -> std::result::Result<Self, sea_orm::sea_query::ValueTypeErr> {
                    #try_from
                }

                fn type_name() -> std::string::String {
                    stringify!(#ident).to_owned()
                }

                fn array_type() -> sea_orm::sea_query::ArrayType {
                    #array_type
                }

                fn column_type() -> sea_orm::sea_query::ColumnType {
                    #column_type
                }
            }
        });
    }

    fn impl_nullable(&self, tokens: &mut TokenStream) {
        let ident = self.ident;
        let span = Span::mixed_site();
        let null = match &self.storage {
            Storage::TupleStruct { field, .. } => {
                let ty = &field.ty;
                quote!(<#ty as sea_orm::sea_query::Nullable>::null())
            }
            Storage::String { .. } => quote!(sea_orm::Value::String(None)),
        };

        tokens.extend(quote_spanned! {span=>
            #[automatically_derived]
            impl sea_orm::sea_query::Nullable for #ident {
                fn null() -> sea_orm::Value {
                    #null
                }
            }
        });
    }

    fn impl_try_from_u64(&self, tokens: &mut TokenStream) {
        let ident = self.ident;
        tokens.extend(quote! {
            #[automatically_derived]
            impl sea_orm::TryFromU64 for #ident {
                fn try_from_u64(n: u64) -> std::result::Result<Self, sea_orm::DbErr> {
                    use std::convert::TryInto;
                    Ok(Self(n.try_into().map_err(|e| sea_orm::DbErr::TryIntoErr {
                        from: stringify!(u64),
                        into: stringify!(#ident),
                        source: std::sync::Arc::new(e),
                    })?))
                }
            }
        });
    }

    fn impl_try_getable_array(&self, tokens: &mut TokenStream, ty: &Type) {
        let ident = self.ident;
        tokens.extend(quote! {
            #[automatically_derived]
            impl sea_orm::TryGetableArray for #ident {
                fn try_get_by<I: sea_orm::ColIdx>(res: &sea_orm::QueryResult, index: I)
                    -> std::result::Result<Vec<Self>, sea_orm::TryGetError> {
                    Ok(<Vec<#ty> as sea_orm::TryGetable>::try_get_by(res, index)?
                        .into_iter()
                        .map(Self)
                        .collect())
                }
            }
        });
    }
}

fn tuple_field(input: &DeriveInput) -> syn::Result<&Field> {
    let Data::Struct(DataStruct {
        fields: Fields::Unnamed(fields),
        ..
    }) = &input.data
    else {
        return Err(syn::Error::new(
            input.ident.span(),
            r#"`DeriveValueType` requires a tuple struct with one field unless `value_type = "String"` is set"#,
        ));
    };
    let mut iter = fields.unnamed.iter();
    let Some(field) = iter.next() else {
        return Err(syn::Error::new_spanned(
            fields,
            "expected one unnamed field",
        ));
    };
    if let Some(extra) = iter.next() {
        return Err(syn::Error::new_spanned(
            extra,
            "expected only one unnamed field",
        ));
    }

    Ok(field)
}
