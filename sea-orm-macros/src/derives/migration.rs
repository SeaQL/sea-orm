use proc_macro2::{Ident, TokenStream};
use quote::{ToTokens, quote};

pub(crate) struct DeriveMigrationName<'a>(pub(crate) &'a Ident);

impl ToTokens for DeriveMigrationName<'_> {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        let ident = self.0;
        tokens.extend(quote! {
            #[automatically_derived]
            impl sea_orm_migration::MigrationName for #ident {
                fn name(&self) -> &str {
                    sea_orm_migration::util::get_file_stem(file!())
                }
            }
        });
    }
}
