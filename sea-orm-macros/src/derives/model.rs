use super::model_schema::{ModelField, ModelSchema};
use proc_macro2::{Span, TokenStream};
use quote::{ToTokens, quote, quote_spanned};
use syn::Type;

pub(crate) struct DeriveModel<'a>(pub(crate) &'a ModelSchema<'a>);

impl ToTokens for DeriveModel<'_> {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        let ident = self.0.ident;
        let span = Span::mixed_site();
        let mut readers = TokenStream::new();
        let mut values = TokenStream::new();
        let mut all_null = quote!(true);

        for field in &self.0.fields {
            let ModelField { ident, column, .. } = field;
            let ty = &field.original.ty;
            let Some(column) = column else {
                values.extend(quote!(#ident: Default::default(),));
                continue;
            };
            let name = quote! {
                sea_orm::IdenStatic::as_str(
                    &<<Self as sea_orm::ModelTrait>::Entity as sea_orm::EntityTrait>::Column::#column
                )
            };
            readers.extend(quote_spanned! {span=>
                let #ident = row.try_get_nullable::<Option<#ty>>(pre, #name)?;
            });
            let is_null = field.null_check();
            all_null.extend(quote!( && #is_null));
            values.extend(quote! {
                #ident: #ident.ok_or_else(|| sea_orm::DbErr::Type(
                    format!("Missing value for column '{}'", #name)
                ))?,
            });
        }

        // When a nested model is loaded via LEFT JOIN, all its fields may be NULL.
        // In that case we interpret it as "no nested row" (i.e., Option::None).
        // This check detects that condition by testing if all non-ignored fields are NULL.
        tokens.extend(quote_spanned! {span=>
            #[automatically_derived]
            impl sea_orm::FromQueryResult for #ident {
                fn from_query_result(row: &sea_orm::QueryResult, pre: &str) -> std::result::Result<Self, sea_orm::DbErr> {
                    Self::from_query_result_nullable(row, pre).map_err(Into::into)
                }

                fn from_query_result_nullable(row: &sea_orm::QueryResult, pre: &str) -> std::result::Result<Self, sea_orm::TryGetError> {
                    #readers

                    if #all_null {
                        return Err(sea_orm::TryGetError::Null("All fields of nested model are null".into()));
                    }

                    Ok(Self { #values })
                }
            }
        });
        ModelTraitImpl(self.0).to_tokens(tokens);
    }
}

pub(super) struct ModelTraitImpl<'a>(pub(super) &'a ModelSchema<'a>);

impl ToTokens for ModelTraitImpl<'_> {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        let ident = self.0.ident;
        let entity = &self.0.attrs.entity;
        let mut get = TokenStream::new();
        let mut get_value_type = TokenStream::new();
        let mut try_set = TokenStream::new();

        for ModelField {
            ident,
            original,
            column,
            ..
        } in &self.0.fields
        {
            let ty = &original.ty;
            let Some(column) = column else {
                continue;
            };
            let column = quote!(<Self::Entity as sea_orm::EntityTrait>::Column::#column);
            get.extend(quote!(#column => self.#ident.clone().into(),));
            get_value_type
                .extend(quote!(#column => <#ty as sea_orm::sea_query::ValueType>::array_type(),));
            try_set.extend(quote! {
                #column => self.#ident = sea_orm::sea_query::ValueType::try_from(v)
                    .map_err(|e| sea_orm::DbErr::Type(e.to_string()))?,
            });
        }

        let missing_field_msg = format!("field does not exist on {ident}");
        tokens.extend(quote! {
            #[automatically_derived]
            impl sea_orm::ModelTrait for #ident {
                type Entity = #entity;

                fn get(&self, c: <Self::Entity as sea_orm::EntityTrait>::Column) -> sea_orm::Value {
                    match c { #get }
                }

                fn get_value_type(c: <Self::Entity as sea_orm::EntityTrait>::Column) -> sea_orm::sea_query::ArrayType {
                    match c { #get_value_type }
                }

                fn try_set(&mut self, c: <Self::Entity as sea_orm::EntityTrait>::Column, v: sea_orm::Value) -> Result<(), sea_orm::DbErr> {
                    match c {
                        #try_set
                        _ => return Err(sea_orm::DbErr::Type(#missing_field_msg.to_owned())),
                    }
                    Ok(())
                }
            }
        });
    }
}

impl ModelField<'_> {
    fn null_check(&self) -> TokenStream {
        let ident = self.ident;
        let depth = option_nesting_depth(&self.original.ty);
        if depth == 0 {
            return quote!(#ident.is_none());
        }

        let mut present = quote!(Some(_));
        for _ in 0..depth {
            present = quote!(Some(#present));
        }
        quote!(!matches!(#ident, #present))
    }
}

/// Get the total nesting depth of `Option`.
///
/// For example:
/// - `Option<T>` => `1`
/// - `Option<Option<T>>` => `2`
/// - `Option<Option<Option<T>>>` => `3`
fn option_nesting_depth(ty: &Type) -> usize {
    match ty {
        Type::Path(type_path) if type_path.qself.is_none() => type_path
            .path
            .segments
            .last()
            .and_then(|segment| {
                if segment.ident != "Option" {
                    return None;
                }

                match &segment.arguments {
                    syn::PathArguments::AngleBracketed(args) if args.args.len() == 1 => {
                        args.args.first().map(|arg| match arg {
                            syn::GenericArgument::Type(inner) => 1 + option_nesting_depth(inner),
                            _ => 1,
                        })
                    }
                    _ => Some(1),
                }
            })
            .unwrap_or(0),
        _ => 0,
    }
}
