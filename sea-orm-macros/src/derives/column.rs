use super::{attributes::define_attrs, derive_iden::is_static_iden};
use heck::{ToLowerCamelCase, ToSnakeCase};
use proc_macro2::{Ident, TokenStream};
use quote::{ToTokens, quote};
use syn::{Data, DataEnum, DeriveInput, LitStr, Variant};

define_attrs! {
    #[attrs(sea_orm)]
    struct ColumnAttrs {
        column_name: Option<LitStr>,
        table_name: Option<LitStr>,
    }
}

pub(super) struct ColumnVariant<'a> {
    pub(super) ident: &'a Ident,
    pub(super) column_name: Option<String>,
}

impl<'a> TryFrom<&'a Variant> for ColumnVariant<'a> {
    type Error = syn::Error;

    fn try_from(variant: &'a Variant) -> syn::Result<Self> {
        let attrs = ColumnAttrs::try_from(variant.attrs.as_slice())?;
        if let Some(name) = &attrs.table_name {
            if variant.ident != "Table" {
                return Err(syn::Error::new_spanned(
                    name,
                    "`table_name` is only valid on `Table`",
                ));
            }
            if attrs.column_name.is_some() {
                return Err(syn::Error::new_spanned(
                    name,
                    "use only one of `column_name` or `table_name`",
                ));
            }
        }
        Ok(Self {
            ident: &variant.ident,
            column_name: attrs
                .column_name
                .or(attrs.table_name)
                .map(|name| name.value()),
        })
    }
}

struct ColumnIdenImpl<'a> {
    ident: &'a Ident,
    arms: TokenStream,
    all_static: bool,
}

impl<'a> ColumnIdenImpl<'a> {
    fn new(ident: &'a Ident) -> Self {
        Self {
            ident,
            arms: TokenStream::new(),
            all_static: true,
        }
    }

    fn push(&mut self, ident: &Ident, name: &str) {
        self.all_static &= is_static_iden(name);
        self.arms.extend(quote! {
            Self::#ident { .. } => #name,
        });
    }
}

impl ToTokens for ColumnIdenImpl<'_> {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        let Self {
            ident,
            arms,
            all_static,
        } = self;
        let quoted = if *all_static {
            quote! {
                fn quoted(&self) -> std::borrow::Cow<'static, str> {
                    std::borrow::Cow::Borrowed(sea_orm::IdenStatic::as_str(self))
                }
            }
        } else {
            quote! {}
        };

        tokens.extend(quote! {
            #[automatically_derived]
            impl sea_orm::IdenStatic for #ident {
                fn as_str(&self) -> &'static str {
                    match self {
                        #arms
                    }
                }
            }

            #[automatically_derived]
            impl sea_orm::Iden for #ident {
                #quoted

                fn unquoted(&self) -> &str {
                    sea_orm::IdenStatic::as_str(self)
                }
            }
        });
    }
}

/// Derive a Column name for an enum type
pub(super) struct ColumnIden<'a> {
    pub(super) ident: &'a Ident,
    pub(super) variants: Vec<ColumnVariant<'a>>,
}

impl<'a> ColumnIden<'a> {
    pub(super) fn new(ident: &'a Ident, data: &'a DataEnum) -> syn::Result<Self> {
        let variants = data
            .variants
            .iter()
            .map(ColumnVariant::try_from)
            .collect::<syn::Result<_>>()?;
        Ok(Self { ident, variants })
    }
}

impl ToTokens for ColumnIden<'_> {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        let mut iden = ColumnIdenImpl::new(self.ident);
        for variant in &self.variants {
            match &variant.column_name {
                Some(name) => iden.push(variant.ident, name),
                None => iden.push(variant.ident, &variant.ident.to_string().to_snake_case()),
            }
        }
        iden.to_tokens(tokens);
    }
}

/// Implement a column for an enum using [DeriveColumn](sea_orm::DeriveColumn)
pub(crate) struct DeriveColumn<'a>(ColumnIden<'a>);

impl<'a> TryFrom<&'a DeriveInput> for DeriveColumn<'a> {
    type Error = syn::Error;

    fn try_from(input: &'a DeriveInput) -> syn::Result<Self> {
        let Data::Enum(data) = &input.data else {
            return Err(syn::Error::new(
                input.ident.span(),
                "you can only derive DeriveColumn on enums",
            ));
        };
        Ok(Self(ColumnIden::new(&input.ident, data)?))
    }
}

impl ToTokens for DeriveColumn<'_> {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        let Self(ColumnIden { ident, variants }) = self;
        let mut iden = ColumnIdenImpl::new(ident);
        let mut columns = TokenStream::new();
        for variant in variants {
            let column_iden = variant.ident;
            let name = column_iden.to_string();
            let column_str_snake = name.to_snake_case();
            let column_str_mixed = name.to_lower_camel_case();
            let column_name = variant.column_name.as_deref().unwrap_or(&column_str_snake);
            iden.push(column_iden, column_name);

            let mut names = Vec::with_capacity(3);
            for name in [
                column_str_snake.as_str(),
                column_str_mixed.as_str(),
                column_name,
            ] {
                if !names.contains(&name) {
                    names.push(name);
                }
            }
            columns.extend(quote! {
                #(#names)|* => Ok(#ident::#column_iden),
            });
        }

        tokens.extend(quote! {
            #[automatically_derived]
            impl std::str::FromStr for #ident {
                type Err = sea_orm::ColumnFromStrErr;

                fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
                    match s {
                        #columns
                        _ => Err(sea_orm::ColumnFromStrErr(s.to_owned())),
                    }
                }
            }

            #iden
        });
    }
}

#[cfg(test)]
mod test {
    use super::ColumnVariant;
    use syn::{Variant, parse_quote};

    #[test]
    fn column_variants_reject_model_field_attributes() {
        let variant: Variant = parse_quote! {
            #[sea_orm(column_name = "cake_id", primary_key)]
            Id
        };
        assert!(ColumnVariant::try_from(&variant).is_err());
    }
}
