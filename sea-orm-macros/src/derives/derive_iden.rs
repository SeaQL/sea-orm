use super::attributes::define_attrs;
use heck::ToSnakeCase;
use proc_macro2::{Ident, TokenStream};
use quote::{ToTokens, quote};
use syn::{Data, DataEnum, DataStruct, DeriveInput, Fields, LitStr};

pub(super) fn is_static_iden(name: &str) -> bool {
    // can only begin with [a-z_]
    name.chars()
        .take(1)
        .all(|c| c == '_' || c.is_ascii_alphabetic())
        && name.chars().all(|c| c == '_' || c.is_ascii_alphanumeric())
}

define_attrs! {
    #[attrs(sea_orm)]
    struct IdenAttrs {
        iden: Option<LitStr>,
    }
}

impl IdenAttrs {
    fn resolve_name(&self, default_ident: &Ident) -> String {
        match &self.iden {
            Some(iden) => iden.value(),
            None => default_ident.to_string().to_snake_case(),
        }
    }
}

pub(crate) struct UnitStructIden<'a> {
    pub(super) ident: &'a Ident,
    pub(super) name: String,
}

impl ToTokens for UnitStructIden<'_> {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        let Self { ident, name } = self;
        let quoted = if is_static_iden(name) {
            quote! {
                fn quoted(&self) -> std::borrow::Cow<'static, str> {
                    std::borrow::Cow::Borrowed(#name)
                }
            }
        } else {
            quote! {}
        };
        tokens.extend(quote! {
            #[automatically_derived]
            impl sea_orm::Iden for #ident {
                #quoted

                fn unquoted(&self) -> &str {
                    #name
                }
            }
        });
    }
}

pub(crate) struct EnumIden<'a> {
    ident: &'a Ident,
    variants: Vec<(&'a Ident, String)>,
}

impl<'a> EnumIden<'a> {
    fn new(ident: &'a Ident, data: &'a DataEnum) -> syn::Result<Self> {
        let mut variants = Vec::new();
        for variant in &data.variants {
            let attrs = IdenAttrs::try_from(variant.attrs.as_slice())?;
            let default_ident = if variant.ident == "Table" {
                ident
            } else {
                &variant.ident
            };
            variants.push((&variant.ident, attrs.resolve_name(default_ident)));
        }
        Ok(Self { ident, variants })
    }
}

impl ToTokens for EnumIden<'_> {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        let Self { ident, variants } = self;
        if variants.is_empty() {
            return;
        }

        let match_pair = variants
            .iter()
            .map(|(var_ident, name)| quote! { Self::#var_ident => #name });
        let match_arms = quote! { #(#match_pair),* };

        let quoted = if variants.iter().all(|(_, name)| is_static_iden(name)) {
            quote! {
                fn quoted(&self) -> std::borrow::Cow<'static, str> {
                    std::borrow::Cow::Borrowed(match self {
                        #match_arms
                    })
                }
            }
        } else {
            quote! {}
        };

        tokens.extend(quote! {
            #[automatically_derived]
            impl sea_orm::Iden for #ident {
                #quoted

                fn unquoted(&self) -> &str {
                    match self {
                        #match_arms
                    }
                }
            }
        });
    }
}

pub(crate) enum DeriveIden<'a> {
    UnitStruct(UnitStructIden<'a>),
    Enum(EnumIden<'a>),
}

impl<'a> TryFrom<&'a DeriveInput> for DeriveIden<'a> {
    type Error = syn::Error;

    fn try_from(input: &'a DeriveInput) -> syn::Result<Self> {
        let ident = &input.ident;
        let attrs = IdenAttrs::try_from(input.attrs.as_slice())?;

        // Currently we only support enums and unit structs
        match &input.data {
            Data::Enum(data) => Ok(Self::Enum(EnumIden::new(ident, data)?)),
            Data::Struct(DataStruct {
                fields: Fields::Unit,
                ..
            }) => Ok(Self::UnitStruct(UnitStructIden {
                ident,
                name: attrs.resolve_name(ident),
            })),
            _ => Err(syn::Error::new(
                ident.span(),
                "you can only derive DeriveIden on unit struct or enum",
            )),
        }
    }
}

impl ToTokens for DeriveIden<'_> {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        match self {
            Self::UnitStruct(iden) => iden.to_tokens(tokens),
            Self::Enum(iden) => iden.to_tokens(tokens),
        }
    }
}
