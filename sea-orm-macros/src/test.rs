use proc_macro2::TokenStream;
use quote::{ToTokens, quote};
use syn::ItemFn;

pub(crate) struct TestFn<'a>(pub(crate) &'a ItemFn);

impl ToTokens for TestFn<'_> {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        let ItemFn {
            attrs, sig, block, ..
        } = self.0;
        let name = &sig.ident;
        let output = &sig.output;

        let (features, body) = if cfg!(feature = "async") {
            (
                quote! {
                    feature = "sqlx-mysql",
                    feature = "sqlx-sqlite",
                    feature = "sqlx-postgres",
                },
                quote! { crate::block_on!(async { #block }) },
            )
        } else {
            (quote! { feature = "rusqlite", }, quote! { #block })
        };

        tokens.extend(quote! {
            #[test]
            #[cfg(any(#features))]
            #(#attrs)*
            fn #name() #output {
                let _ = ::tracing_subscriber::fmt()
                    .with_max_level(::tracing::Level::DEBUG)
                    .with_test_writer()
                    .try_init();
                #body
            }
        });
    }
}
