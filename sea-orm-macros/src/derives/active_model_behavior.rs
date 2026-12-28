use proc_macro2::TokenStream;
use quote::{ToTokens, quote};

pub(crate) struct DeriveActiveModelBehavior;

impl ToTokens for DeriveActiveModelBehavior {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        tokens.extend(quote! {
            #[automatically_derived]
            impl sea_orm::ActiveModelBehavior for ActiveModel {}
        });
    }
}
