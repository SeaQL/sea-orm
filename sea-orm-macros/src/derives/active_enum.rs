mod storage;
mod try_getable;
mod variant;

use heck::ToUpperCamelCase;
use proc_macro2::{Ident, TokenStream};
use quote::{ToTokens, format_ident, quote};
use std::collections::{HashMap, hash_map::Entry};
use storage::{ActiveEnumAttrs, Storage};
use syn::{Data, DeriveInput, LitStr};
pub(super) use variant::VariantAttrs;
use variant::VariantValue;

pub(crate) struct DeriveActiveEnum<'a> {
    ident: &'a Ident,
    enum_name: LitStr,
    storage: Storage,
    variants: Vec<(&'a Ident, VariantValue<'a>)>,
}

impl<'a> TryFrom<&'a DeriveInput> for DeriveActiveEnum<'a> {
    type Error = syn::Error;

    fn try_from(input: &'a DeriveInput) -> syn::Result<Self> {
        let ident = &input.ident;
        let Data::Enum(data) = &input.data else {
            return Err(syn::Error::new(
                ident.span(),
                "you can only derive ActiveEnum on enums",
            ));
        };

        let attrs = ActiveEnumAttrs::try_from(input.attrs.as_slice())?;
        let storage = attrs.resolve_storage(ident.span())?;
        let variants = data
            .variants
            .iter()
            .map(|variant| {
                let value = VariantValue::from_variant(variant, attrs.rename_all)?;
                Ok((&variant.ident, value))
            })
            .collect::<syn::Result<Vec<_>>>()?;

        let Some((_, first)) = variants.first() else {
            return Err(syn::Error::new(
                ident.span(),
                "ActiveEnum requires at least one variant",
            ));
        };

        let mut labels = HashMap::new();
        for (_, value) in &variants {
            if storage.is_native_enum() && !value.is_string() {
                return Err(syn::Error::new_spanned(
                    value,
                    "`db_type = \"Enum\"` does not support `num_value` or numeric discriminants",
                ));
            }

            if value.is_string() != first.is_string() {
                return Err(syn::Error::new_spanned(
                    value,
                    "all variants must use the same kind of value, either strings or integers",
                ));
            }

            let VariantValue::String { iden, value } = value else {
                continue;
            };

            match labels.entry(iden) {
                Entry::Vacant(entry) => {
                    entry.insert(value.span());
                }
                Entry::Occupied(entry) => {
                    let message = format!(
                        "multiple labels generate the same variant `{ident}Variant::{iden}`"
                    );
                    let mut error = syn::Error::new(value.span(), message);
                    error.combine(syn::Error::new(*entry.get(), "first label defined here"));
                    return Err(error);
                }
            }
        }

        Ok(Self {
            ident,
            enum_name: attrs.enum_name.unwrap_or_else(|| {
                LitStr::new(&ident.to_string().to_upper_camel_case(), ident.span())
            }),
            storage,
            variants,
        })
    }
}

impl ToTokens for DeriveActiveEnum<'_> {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        let enum_name_iden = format_ident!("{}Enum", self.ident);
        EnumName {
            enum_name_iden: &enum_name_iden,
            enum_name: &self.enum_name,
        }
        .to_tokens(tokens);

        if self.uses_string_values() {
            EnumVariants(self).to_tokens(tokens);
        }

        self.impl_active_enum(tokens, &enum_name_iden);
        self.impl_value_type(tokens);
        self.impl_try_getable(tokens);
    }
}

impl DeriveActiveEnum<'_> {
    fn uses_string_values(&self) -> bool {
        self.variants
            .first()
            .is_some_and(|(_, value)| value.is_string())
    }

    fn impl_active_enum(&self, tokens: &mut TokenStream, enum_name_iden: &Ident) {
        let Self {
            ident,
            enum_name,
            variants,
            storage,
        } = self;
        let from_value_arms = variants
            .iter()
            .map(|(ident, value)| quote!(#value => Ok(Self::#ident),));
        let from_value = quote! {
            match value {
                #(#from_value_arms)*
                _ => Err(sea_orm::DbErr::Type(format!(
                    "unexpected value for {} enum: {}",
                    stringify!(#ident),
                    value
                ))),
            }
        };
        let value = match storage {
            Storage::Enum => quote!(v.value.as_ref()),
            Storage::StringEnum(_) => quote!(v.as_str()),
            Storage::Column { .. } if self.uses_string_values() => quote!(
                <<Self as sea_orm::ActiveEnum>::Value as std::convert::AsRef<str>>::as_ref(v)
            ),
            Storage::Column { .. } => quote!(v),
        };
        let try_from_value = if storage.is_native_enum() {
            tokens.extend(quote! {
                #[automatically_derived]
                impl std::convert::TryFrom<&str> for #ident {
                    type Error = sea_orm::DbErr;

                    fn try_from(value: &str) -> std::result::Result<Self, sea_orm::DbErr> {
                        #from_value
                    }
                }
            });
            quote!(<Self as std::convert::TryFrom<&str>>::try_from(#value))
        } else {
            quote! {
                let value = #value;
                #from_value
            }
        };

        let to_value_arms = variants
            .iter()
            .map(|(ident, value)| quote!(Self::#ident => #value,));
        let (value_type, to_value) = match storage {
            Storage::StringEnum(ty) | Storage::Column { rs_type: ty, .. } => {
                (quote!(#ty), quote!(value.to_owned()))
            }
            Storage::Enum => {
                tokens.extend(quote! {
                    #[automatically_derived]
                    impl std::convert::From<#ident> for sea_orm::sea_query::Enum {
                        fn from(source: #ident) -> Self {
                            <#ident as sea_orm::ActiveEnum>::to_value(&source)
                        }
                    }
                });
                (
                    quote!(sea_orm::sea_query::Enum),
                    quote! {
                        sea_orm::sea_query::Enum {
                            type_name: #enum_name.into(),
                            value: value.into(),
                        }
                    },
                )
            }
        };

        tokens.extend(quote! {
            #[automatically_derived]
            impl sea_orm::ActiveEnum for #ident {
                type Value = #value_type;

                type ValueVec = Vec<#value_type>;

                fn name() -> sea_orm::sea_query::DynIden {
                    #enum_name_iden.into()
                }

                fn to_value(&self) -> <Self as sea_orm::ActiveEnum>::Value {
                    let value = match self {
                        #(#to_value_arms)*
                    };
                    #to_value
                }

                fn try_from_value(v: &<Self as sea_orm::ActiveEnum>::Value) -> std::result::Result<Self, sea_orm::DbErr> {
                    #try_from_value
                }

                fn db_type() -> sea_orm::ColumnDef {
                    sea_orm::prelude::ColumnTypeTrait::def(sea_orm::ColumnType::#storage)
                }
            }

            #[automatically_derived]
            impl std::convert::From<#ident> for sea_orm::sea_query::Value {
                fn from(source: #ident) -> Self {
                    <#ident as sea_orm::ActiveEnum>::to_value(&source).into()
                }
            }

            #[automatically_derived]
            impl sea_orm::IntoActiveValue<#ident> for #ident {
                fn into_active_value(self) -> sea_orm::ActiveValue<#ident> {
                    sea_orm::ActiveValue::set(self)
                }
            }
        });
    }

    fn impl_value_type(&self, tokens: &mut TokenStream) {
        let Self {
            ident,
            enum_name,
            storage,
            ..
        } = self;
        let use_enum_value = matches!(storage, Storage::Enum);
        let try_from = if use_enum_value {
            quote! {
                use sea_orm::sea_query::{OptionEnum, Value, ValueTypeErr};

                match v {
                    Value::Enum(OptionEnum::Some(value)) => <Self as sea_orm::ActiveEnum>::try_from_value(value.as_ref())
                        .map_err(|_| ValueTypeErr),
                    _ => Err(ValueTypeErr),
                }
            }
        } else {
            quote! {
                use sea_orm::sea_query::{ValueType, ValueTypeErr};

                let value = <<Self as sea_orm::ActiveEnum>::Value as ValueType>::try_from(v)?;
                <Self as sea_orm::ActiveEnum>::try_from_value(&value).map_err(|_| ValueTypeErr)
            }
        };

        let null = if use_enum_value {
            quote! {
                use sea_orm::sea_query::{OptionEnum, Value};
                Value::Enum(OptionEnum::None(#enum_name.into()))
            }
        } else {
            quote! {
                use sea_orm::sea_query;
                <<Self as sea_orm::ActiveEnum>::Value as sea_query::Nullable>::null()
            }
        };

        let array_type = if use_enum_value {
            quote! {
                sea_orm::sea_query::ArrayType::Enum(Box::new(#enum_name.into()))
            }
        } else {
            quote! {
                <<Self as sea_orm::ActiveEnum>::Value as sea_orm::sea_query::ValueType>::array_type()
            }
        };

        let enum_type_name = if storage.is_native_enum() {
            quote! { Some(#enum_name) }
        } else {
            quote! { None }
        };

        tokens.extend(quote! {
            #[automatically_derived]
            impl sea_orm::sea_query::ValueType for #ident {
                fn try_from(v: sea_orm::sea_query::Value) -> std::result::Result<Self, sea_orm::sea_query::ValueTypeErr> {
                    #try_from
                }

                fn type_name() -> String {
                    stringify!(#ident).to_owned()
                }

                fn array_type() -> sea_orm::sea_query::ArrayType {
                    #array_type
                }

                fn column_type() -> sea_orm::sea_query::ColumnType {
                    <Self as sea_orm::ActiveEnum>::db_type()
                        .get_column_type()
                        .to_owned()
                        .into()
                }

                fn enum_type_name() -> Option<&'static str> {
                    #enum_type_name
                }
            }

            #[automatically_derived]
            impl sea_orm::sea_query::Nullable for #ident {
                fn null() -> sea_orm::sea_query::Value {
                    #null
                }
            }
        });
    }
}

struct EnumName<'a> {
    enum_name_iden: &'a Ident,
    enum_name: &'a LitStr,
}

impl ToTokens for EnumName<'_> {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        let Self {
            enum_name_iden,
            enum_name,
        } = self;
        tokens.extend(quote! {
            #[doc = " Generated by sea-orm-macros"]
            #[derive(Debug, Clone, PartialEq, Eq)]
            pub struct #enum_name_iden;

            #[automatically_derived]
            impl sea_orm::Iden for #enum_name_iden {
                fn unquoted(&self) -> &str {
                    #enum_name
                }
            }
        });
    }
}

struct EnumVariants<'a>(&'a DeriveActiveEnum<'a>);

impl ToTokens for EnumVariants<'_> {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        let DeriveActiveEnum {
            ident, variants, ..
        } = self.0;
        let enum_variant_iden = format_ident!("{}Variant", ident);
        let strings = variants.iter().filter_map(|(_, value)| match value {
            VariantValue::String { iden, value } => Some((iden, value)),
            _ => None,
        });
        let enum_variants = strings.clone().map(|(iden, _)| iden);
        let iden_arms = strings.map(|(iden, value)| quote!(Self::#iden => #value,));
        tokens.extend(quote! {
            #[doc = " Generated by sea-orm-macros"]
            #[derive(Debug, Clone, PartialEq, Eq, sea_orm::EnumIter)]
            pub enum #enum_variant_iden {
                #(
                    #[doc = " Generated by sea-orm-macros"]
                    #enum_variants,
                )*
            }

            #[automatically_derived]
            impl sea_orm::Iden for #enum_variant_iden {
                fn unquoted(&self) -> &str {
                    match self {
                        #(#iden_arms)*
                    }
                }
            }

            #[automatically_derived]
            impl #ident {
                #[doc = " Generated by sea-orm-macros"]
                pub fn iden_values() -> Vec<sea_orm::sea_query::DynIden> {
                    <#enum_variant_iden as sea_orm::strum::IntoEnumIterator>::iter()
                        // TODO: Use DynIden constructor
                        .map(|v| sea_orm::sea_query::SeaRc::new(v) as sea_orm::sea_query::DynIden)
                        .collect()
                }
            }
        });
    }
}

#[test]
fn rejects_variant_rename_with_string_value() {
    let input: DeriveInput = syn::parse_quote! {
        #[sea_orm(db_type = "Enum")]
        enum Tea {
            #[sea_orm(rename = "lowercase", string_value = "Breakfast")]
            BreakfastTea,
        }
    };

    assert!(DeriveActiveEnum::try_from(&input).is_err());
}

#[test]
fn rejects_labels_that_generate_the_same_variant() {
    let input: DeriveInput = syn::parse_quote! {
        #[sea_orm(db_type = "Enum", rename_all = "lowercase")]
        enum Example {
            Foo,
            #[sea_orm(string_value = "Foo")]
            Other,
        }
    };

    let Err(error) = DeriveActiveEnum::try_from(&input) else {
        panic!("expected a collision between foo and Foo");
    };
    assert_eq!(error.into_iter().count(), 2);
}
