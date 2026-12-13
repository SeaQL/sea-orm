use super::active_enum::VariantAttrs;
use proc_macro2::{Ident, TokenStream};
use quote::{ToTokens, quote};
use syn::{Data, DeriveInput, LitStr, Variant};

struct DisplayVariant<'a> {
    ident: &'a Ident,
    display_value: LitStr,
}

impl<'a> TryFrom<&'a Variant> for DisplayVariant<'a> {
    type Error = syn::Error;

    fn try_from(variant: &'a Variant) -> syn::Result<Self> {
        let attrs = VariantAttrs::try_from(variant.attrs.as_slice())?;
        let ident = &variant.ident;
        Ok(Self {
            ident,
            display_value: attrs
                .display_value
                .unwrap_or_else(|| LitStr::new(&ident.to_string(), ident.span())),
        })
    }
}

impl ToTokens for DisplayVariant<'_> {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        let Self {
            ident,
            display_value,
        } = self;
        tokens.extend(quote! { Self::#ident => #display_value });
    }
}

pub(crate) struct Display<'a> {
    ident: &'a Ident,
    variants: Vec<DisplayVariant<'a>>,
}

impl<'a> TryFrom<&'a DeriveInput> for Display<'a> {
    type Error = syn::Error;

    fn try_from(input: &'a DeriveInput) -> syn::Result<Self> {
        let Data::Enum(data) = &input.data else {
            return Err(syn::Error::new(
                input.ident.span(),
                "you can only derive EnumDisplay on enums",
            ));
        };

        let variants = data
            .variants
            .iter()
            .map(DisplayVariant::try_from)
            .collect::<syn::Result<_>>()?;
        Ok(Self {
            ident: &input.ident,
            variants,
        })
    }
}

impl ToTokens for Display<'_> {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        let Self { ident, variants } = self;
        tokens.extend(quote! {
            #[automatically_derived]
            impl std::fmt::Display for #ident {
                fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    write!(f, "{}", match self {
                        #(#variants,)*
                    })
                }
            }
        });
    }
}

#[test]
fn rejects_duplicate_display_values() {
    let input: DeriveInput = syn::parse_quote! {
        enum Tea {
            #[sea_orm(display_value = "Breakfast")]
            #[sea_orm(display_value = "Morning")]
            Breakfast,
        }
    };

    assert!(Display::try_from(&input).is_err());
}
