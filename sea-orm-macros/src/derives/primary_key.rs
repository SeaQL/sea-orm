use super::column::ColumnIden;
use proc_macro2::{Ident, TokenStream};
use quote::{ToTokens, quote};
use syn::{Data, DeriveInput};

pub(crate) struct DerivePrimaryKey<'a>(ColumnIden<'a>);

impl<'a> TryFrom<&'a DeriveInput> for DerivePrimaryKey<'a> {
    type Error = syn::Error;

    fn try_from(input: &'a DeriveInput) -> syn::Result<Self> {
        let ident = &input.ident;
        let Data::Enum(data) = &input.data else {
            return Err(syn::Error::new(
                ident.span(),
                "you can only derive DerivePrimaryKey on enums",
            ));
        };
        if data.variants.is_empty() {
            return Err(syn::Error::new(
                ident.span(),
                "Entity must have a primary key column. See <https://github.com/SeaQL/sea-orm/issues/485> for details.",
            ));
        }

        Ok(Self(ColumnIden::new(ident, data)?))
    }
}

impl<'a> DerivePrimaryKey<'a> {
    fn variant_idents(&self) -> impl Iterator<Item = &'a Ident> {
        self.0.variants.iter().map(|variant| variant.ident)
    }
}

impl ToTokens for DerivePrimaryKey<'_> {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        let Self(iden) = self;
        let ident = iden.ident;
        let primary_key = self.variant_idents();
        let column = self.variant_idents();

        tokens.extend(quote! {
            #[automatically_derived]
            impl sea_orm::PrimaryKeyToColumn for #ident {
                type Column = Column;

                fn into_column(self) -> Self::Column {
                    match self {
                        #(Self::#primary_key { .. } => Self::Column::#primary_key,)*
                    }
                }

                fn from_column(col: Self::Column) -> Option<Self> {
                    match col {
                        #(Self::Column::#column { .. } => Some(Self::#column),)*
                        _ => None,
                    }
                }
            }

            #iden
        });
    }
}
