use proc_macro2::TokenStream;
use quote::{ToTokens, format_ident, quote};
use syn::{Data, DeriveInput, Fields, FieldsNamed, Generics, Ident, Path, Visibility};

use super::helpers::{HasStrumVariantProperties, HasTypeProperties};

enum Variant<'a> {
    Unit(&'a Ident),
    Tuple(&'a Ident, usize),
    Named(&'a Ident, &'a FieldsNamed),
}

impl ToTokens for Variant<'_> {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        match self {
            Self::Unit(ident) => ident.to_tokens(tokens),
            Self::Tuple(ident, count) => {
                let defaults =
                    std::iter::repeat_n(quote!(::core::default::Default::default()), *count);
                tokens.extend(quote! { #ident(#(#defaults),*) });
            }
            Self::Named(ident, fields) => {
                let names = fields.named.iter().map(|field| &field.ident);
                tokens
                    .extend(quote! { #ident { #(#names: ::core::default::Default::default()),* } });
            }
        }
    }
}

pub(crate) struct EnumIter<'a> {
    name: &'a Ident,
    vis: &'a Visibility,
    generics: &'a Generics,
    strum_module_path: Path,
    variants: Vec<Variant<'a>>,
}

impl<'a> TryFrom<&'a DeriveInput> for EnumIter<'a> {
    type Error = syn::Error;

    fn try_from(input: &'a DeriveInput) -> syn::Result<Self> {
        let strum_module_path = input.get_type_properties()?.crate_module_path();

        if let Some(param) = input.generics.lifetimes().next() {
            return Err(syn::Error::new_spanned(
                &param.lifetime,
                "This macro doesn't support enums with lifetimes. \
                 The resulting enums would be unbounded.",
            ));
        }

        let Data::Enum(data) = &input.data else {
            return Err(syn::Error::new(
                input.ident.span(),
                "This macro only supports enums.",
            ));
        };

        let mut variants = Vec::new();
        for variant in &data.variants {
            if variant.get_variant_properties()?.disabled.is_some() {
                continue;
            }

            let ident = &variant.ident;
            variants.push(match &variant.fields {
                Fields::Unit => Variant::Unit(ident),
                Fields::Unnamed(fields) => Variant::Tuple(ident, fields.unnamed.len()),
                Fields::Named(fields) => Variant::Named(ident, fields),
            });
        }

        Ok(Self {
            name: &input.ident,
            vis: &input.vis,
            generics: &input.generics,
            strum_module_path,
            variants,
        })
    }
}

impl ToTokens for EnumIter<'_> {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        let Self {
            name,
            vis,
            generics,
            strum_module_path,
            variants,
        } = self;
        let (impl_generics, ty_generics, where_clause) = generics.split_for_impl();
        let type_params = generics.type_params().map(|param| &param.ident);
        let iter_name = format_ident!("{}Iter", name);
        let iter_name_debug_struct = format!("{name}Iter");
        let doc_comment = format!("An iterator over the variants of [{name}]");
        let variant_count = variants.len();
        let indices = 0..variant_count;

        tokens.extend(quote! {
            #[doc = #doc_comment]
            #[allow(
                missing_copy_implementations,
            )]
            #vis struct #iter_name #impl_generics {
                idx: usize,
                back_idx: usize,
                marker: ::core::marker::PhantomData<(#(#type_params),*)>,
            }

            impl #impl_generics ::core::fmt::Debug for #iter_name #ty_generics #where_clause {
                fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                    // We don't know if the variants implement debug themselves so the only thing we
                    // can really show is how many elements are left.
                    f.debug_struct(#iter_name_debug_struct)
                        .field("len", &self.len())
                        .finish()
                }
            }

            impl #impl_generics #iter_name #ty_generics #where_clause {
                fn get(&self, idx: usize) -> ::core::option::Option<#name #ty_generics> {
                    match idx {
                        #(#indices => ::core::option::Option::Some(#name::#variants),)*
                        _ => ::core::option::Option::None,
                    }
                }
            }

            impl #impl_generics #strum_module_path::IntoEnumIterator for #name #ty_generics #where_clause {
                type Iterator = #iter_name #ty_generics;
                fn iter() -> #iter_name #ty_generics {
                    #iter_name {
                        idx: 0,
                        back_idx: 0,
                        marker: ::core::marker::PhantomData,
                    }
                }
            }

            impl #impl_generics Iterator for #iter_name #ty_generics #where_clause {
                type Item = #name #ty_generics;

                fn next(&mut self) -> ::core::option::Option<<Self as Iterator>::Item> {
                    self.nth(0)
                }

                fn size_hint(&self) -> (usize, ::core::option::Option<usize>) {
                    let t = if self.idx + self.back_idx >= #variant_count { 0 } else { #variant_count - self.idx - self.back_idx };
                    (t, Some(t))
                }

                fn nth(&mut self, n: usize) -> ::core::option::Option<<Self as Iterator>::Item> {
                    let idx = self.idx + n + 1;
                    if idx + self.back_idx > #variant_count {
                        // We went past the end of the iterator. Freeze idx at #variant_count
                        // so that it doesn't overflow if the user calls this repeatedly.
                        // See PR #76 for context.
                        self.idx = #variant_count;
                        ::core::option::Option::None
                    } else {
                        self.idx = idx;
                        #iter_name::get(self, idx - 1)
                    }
                }
            }

            impl #impl_generics ExactSizeIterator for #iter_name #ty_generics #where_clause {
                fn len(&self) -> usize {
                    self.size_hint().0
                }
            }

            impl #impl_generics DoubleEndedIterator for #iter_name #ty_generics #where_clause {
                fn next_back(&mut self) -> ::core::option::Option<<Self as Iterator>::Item> {
                    let back_idx = self.back_idx + 1;

                    if self.idx + back_idx > #variant_count {
                        // We went past the end of the iterator. Freeze back_idx at #variant_count
                        // so that it doesn't overflow if the user calls this repeatedly.
                        // See PR #76 for context.
                        self.back_idx = #variant_count;
                        ::core::option::Option::None
                    } else {
                        self.back_idx = back_idx;
                        #iter_name::get(self, #variant_count - self.back_idx)
                    }
                }
            }

            impl #impl_generics ::core::iter::FusedIterator for #iter_name #ty_generics #where_clause { }

            impl #impl_generics Clone for #iter_name #ty_generics #where_clause {
                fn clone(&self) -> #iter_name #ty_generics {
                    #iter_name {
                        idx: self.idx,
                        back_idx: self.back_idx,
                        marker: self.marker.clone(),
                    }
                }
            }
        });
    }
}
