use super::{CompoundField, EntityLoader, ReadRoute};
use crate::derives::{
    relation_field::EntityModule,
    util::{async_body, await_token},
};
use proc_macro2::TokenStream;
use quote::quote;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ModelShape {
    Root,
    Optional,
    Grouped,
}

impl ModelShape {
    pub(super) fn body(self, loader: &EntityLoader<'_>) -> TokenStream {
        let loader_trait = match self {
            Self::Root | Self::Optional => quote!(sea_orm::LoaderTraitEx),
            Self::Grouped => quote!(sea_orm::NestedLoaderTrait),
        };

        let one = loader.fields.iter().filter(|field| field.loads_one);
        let many = loader.fields.iter().filter(|field| !field.loads_one);
        let loads = one.chain(many).filter_map(|field| self.load_field(field));

        async_body(quote! {
            use #loader_trait;
            #(#loads)*
            Ok(models)
        })
    }

    fn load_field(self, relation: &CompoundField<'_>) -> Option<TokenStream> {
        let field = relation.ident;
        let entity = relation.entity;
        let one = relation.loads_one;
        let route = &relation.route;
        let nested = self != ModelShape::Root;
        if nested && !route.supports_nested() {
            return None;
        }

        let flat_junction = nested && matches!(route, ReadRoute::Junction(_));
        let flatten = flat_junction.then(|| quote!(.flatten()));
        let query = match route {
            ReadRoute::Related => {
                if one {
                    quote!(models.as_slice().load_one_ex(#entity, db))
                } else {
                    quote!(models.as_slice().load_many_ex(#entity, db))
                }
            }
            ReadRoute::LocalRelation(variant) => {
                let method = if one {
                    quote!(load_one_ex_with_rel)
                } else {
                    quote!(load_many_ex_with_rel)
                };

                quote! {
                    models.as_slice().#method(
                        #entity,
                        sea_orm::RelationTrait::def(&Relation::#variant),
                        db,
                    )
                }
            }
            ReadRoute::Junction(junction) => {
                let source = junction.source_def();
                let target = junction.target_def(entity, None);
                quote! {
                    sea_orm::load_many_via_ex(models.iter()#flatten, #entity, (#source, #target), db)
                }
            }
            ReadRoute::SelfRelation(variant) => {
                if one {
                    quote!(models.as_slice().load_self_ex(#entity, Relation::#variant, db))
                } else {
                    quote!(models.as_slice().load_self_many_ex(#entity, Relation::#variant, db))
                }
            }
            ReadRoute::SelfVia { module, reverse } => {
                quote!(models.as_slice().load_self_via_ex(super::#module::Entity, #reverse, db))
            }
            ReadRoute::Unavailable(_) => return None,
        };

        let await_ = await_token();
        let load_nested = (self == ModelShape::Root && route.supports_nested()).then(|| {
            let module = EntityModule(entity);
            let method = if one {
                quote!(load_nest)
            } else {
                quote!(load_nest_nest)
            };

            quote!(let related = <#module EntityLoader>::#method(related, &nest.#field, db)#await_?;)
        });

        let assign = if one {
            quote!(model.#field = value.map(Into::into).map(Box::new).into();)
        } else {
            quote!(model.#field = value.into();)
        };

        let populate = match (self, flat_junction) {
            (ModelShape::Root, _) | (_, true) => quote! {
                for (model, value) in models.iter_mut()#flatten.zip(related) {
                    #assign
                }
            },
            (ModelShape::Optional, false) => quote! {
                for (model, value) in models.iter_mut().zip(related) {
                    if let Some(model) = model.as_mut() {
                        #assign
                    }
                }
            },
            (ModelShape::Grouped, false) => quote! {
                for (group, values) in models.iter_mut().zip(related) {
                    for (model, value) in group.iter_mut().zip(values) {
                        #assign
                    }
                }
            },
        };

        Some(quote! {
            if with.#field {
                let related = #query #await_?;
                #load_nested

                #populate
            }
        })
    }
}
