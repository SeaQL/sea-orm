use super::attributes::{define_attrs, parse_attr_value, parse_optional_attr};
use heck::ToLowerCamelCase;
use proc_macro_crate::{FoundCrate, crate_name};
use proc_macro2::{Ident, Span, TokenStream};
use quote::{ToTokens, quote};
use syn::{Data, DeriveInput, Expr, LitStr, Type, Variant, parse_quote};

define_attrs! { sea_orm =>
    struct RelatedEntityAttrs {
        entity: Option<LitStr>,
        def: Option<LitStr>,
    }
}

struct RelatedEntityVariant<'a> {
    ident: &'a Ident,
    target: Type,
    def: Option<Expr>,
}

impl<'a> TryFrom<&'a Variant> for RelatedEntityVariant<'a> {
    type Error = syn::Error;

    fn try_from(variant: &'a Variant) -> syn::Result<Self> {
        let attrs = RelatedEntityAttrs::try_from(variant.attrs.as_slice())?;
        let Some(entity) = &attrs.entity else {
            return Err(syn::Error::new(
                variant.ident.span(),
                "specify the target entity in `#[sea_orm(entity = \"...\")]` on this variant",
            ));
        };

        Ok(Self {
            ident: &variant.ident,
            target: parse_attr_value("entity", entity)?,
            def: parse_optional_attr("def", attrs.def.as_ref())?,
        })
    }
}

pub(crate) struct DeriveRelatedEntity<'a> {
    ident: &'a Ident,
    entity: Type,
    variants: Vec<RelatedEntityVariant<'a>>,
}

impl<'a> TryFrom<&'a DeriveInput> for DeriveRelatedEntity<'a> {
    type Error = syn::Error;

    fn try_from(input: &'a DeriveInput) -> syn::Result<Self> {
        let Data::Enum(data) = &input.data else {
            return Err(syn::Error::new(
                input.ident.span(),
                "`DeriveRelatedEntity` requires an enum with one variant per related entity",
            ));
        };

        let attrs = RelatedEntityAttrs::try_from(input.attrs.as_slice())?;
        let entity = parse_optional_attr("entity", attrs.entity.as_ref())?
            .unwrap_or_else(|| parse_quote!(Entity));
        let variants = data
            .variants
            .iter()
            .map(RelatedEntityVariant::try_from)
            .collect::<syn::Result<_>>()?;
        Ok(Self {
            ident: &input.ident,
            entity,
            variants,
        })
    }
}

impl ToTokens for DeriveRelatedEntity<'_> {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        let Self {
            ident,
            entity,
            variants,
        } = self;
        let mut relations = TokenStream::new();
        let mut names = TokenStream::new();
        let mut filters = TokenStream::new();

        for RelatedEntityVariant { ident, target, def } in variants {
            let name = ident.to_string().to_lower_camel_case();
            if let Some(def) = def {
                let relation = quote! {
                    Self::#ident => builder.get_relation::<#entity, #target>(#name, #def),
                };
                relation.to_tokens(&mut relations);
                filters.extend(relation);
                names.extend(quote! {
                    Self::#ident => builder.get_relation_name::<#entity, #target>(#name, #def),
                });
            } else {
                relations.extend(quote! {
                    Self::#ident => via_builder.get_relation::<#entity, #target>(#name),
                });
                names.extend(quote! {
                    Self::#ident => via_builder.get_relation_name::<#entity, #target>(#name),
                });
                filters.extend(quote! {
                    Self::#ident => builder.get_relation_via::<#entity, #target>(#name),
                });
            }
        }

        // Get the path of the `async-graphql` on the application's Cargo.toml
        let async_graphql_crate = match crate_name("async-graphql") {
            // if found, use application's `async-graphql`
            Ok(FoundCrate::Name(name)) => {
                let ident = Ident::new(&name, Span::call_site());
                quote! { #ident }
            }
            Ok(FoundCrate::Itself) => quote! { async_graphql },
            // if not, then use the `async-graphql` re-exported by `seaography`
            Err(_) => quote! { seaography::async_graphql },
        };

        tokens.extend(quote! {
            #[automatically_derived]
            impl seaography::RelationBuilder for #ident {
                fn get_relation(&self, context: &'static seaography::BuilderContext) -> #async_graphql_crate::dynamic::Field {
                    let builder = seaography::EntityObjectRelationBuilder { context };
                    let via_builder = seaography::EntityObjectViaRelationBuilder { context };
                    match self {
                        #relations
                        _ => panic!("No relations for this entity"),
                    }
                }

                fn get_relation_name(&self, context: &'static seaography::BuilderContext) -> String {
                    let builder = seaography::EntityObjectRelationBuilder { context };
                    let via_builder = seaography::EntityObjectViaRelationBuilder { context };
                    match self {
                        #names
                        _ => panic!("No relations for this entity"),
                    }
                }

                fn get_related_entity_filter(&self, context: &'static seaography::BuilderContext) -> seaography::RelatedEntityFilterField {
                    let builder = seaography::RelatedEntityFilterBuilder { context };
                    match self {
                        #filters
                        _ => panic!("No relations for this entity"),
                    }
                }
            }
        });
    }
}
