use super::super::{
    relation_field::{RelationField, RelationName, is_self_entity},
    util::{await_token, box_pin, clone_with_mixed_site_span},
};
use proc_macro2::{Ident, TokenStream};
use quote::{ToTokens, quote};
use syn::TypePath;

enum Detach {
    Replace,
    Delete,
}

impl ToTokens for Detach {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        let await_ = await_token();
        let delete = quote!(item.into_ex().delete(db)#await_?);
        let cascade = match self {
            Self::Replace => delete,
            Self::Delete => quote!(deleted.merge(#delete)),
        };

        tokens.extend(quote! {
            let mut item = item.into_active_model();
            if item.clear_parent_key::<Entity>()? {
                item.update(db)#await_?;
            } else {
                #cascade; // deep delete
            }
        });
    }
}

pub(super) struct HasOne<'a> {
    pub(super) ident: &'a Ident,
    pub(super) entity: &'a TypePath,
}

impl HasOne<'_> {
    pub(super) fn take(&self) -> TokenStream {
        let ident = self.ident;
        let binding = clone_with_mixed_site_span(ident);
        quote! {
            let #binding = std::mem::take(&mut self.#ident);
        }
    }

    pub(super) fn delete(&self) -> TokenStream {
        let await_ = await_token();
        let related_entity = self.entity;
        let detach = Detach::Delete;

        quote! {
            if let Some(item) = self.find_related(#related_entity).one(db)#await_? {
                #detach
            }
        }
    }
}

impl ToTokens for HasOne<'_> {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        let await_ = await_token();
        let box_pin = box_pin();
        let detach = Detach::Replace;
        let ident = self.ident;
        let binding = clone_with_mixed_site_span(ident);
        let related_entity = self.entity;

        let detach_previous_child = quote! {
            if let Some(item) = model.find_related(#related_entity).one(db)#await_? {
                let item_pk = sea_orm::ModelTrait::get_primary_key_value(&item);
                let child_pk = sea_orm::ActiveModelTrait::get_primary_key_value(&child);
                if child_pk.as_ref() != Some(&item_pk) {
                    #detach
                }
            }
        };
        let save_child = quote! {
            #detach_previous_child
            child.set_parent_key(&model)?;
            let child = if child.is_changed() {
                #box_pin(child.action(action, db))#await_?
            } else {
                child
            };
            model.#ident = ActiveHasOne::<#related_entity>::set(Some(child));
        };

        tokens.extend(quote! {
            match #binding {
                ActiveHasOne::NotSet => {}
                ActiveHasOne::Set(Some(child)) => {
                    let mut child = *child;
                    #save_child
                }
                ActiveHasOne::Set(None) => {
                    if let Some(item) = model.find_related(#related_entity).one(db)#await_? {
                        #detach
                    }
                    model.#ident = ActiveHasOne::Set(None);
                }
            }
        });
    }
}

enum HasManyTarget<'a> {
    Related(&'a TypePath),
    Reverse(Ident),
}

impl HasManyTarget<'_> {
    fn query(&self) -> TokenStream {
        match self {
            Self::Related(entity) => quote!(find_related(#entity)),
            Self::Reverse(variant) => {
                quote!(find_belongs_to_self(Relation::#variant, db.get_database_backend())?)
            }
        }
    }

    fn detach(&self, operation: Detach) -> TokenStream {
        match self {
            Self::Related(_) => operation.into_token_stream(),
            Self::Reverse(variant) => {
                let await_ = await_token();
                quote! {
                    let mut item = item.into_active_model();
                    if item.clear_parent_key_for_self_rev(Relation::#variant)? {
                        item.update(db)#await_?;
                    } else {
                        // attempt to cascade delete may lead to infinite recursion
                        return Err(sea_orm::DbErr::RecordNotUpdated);
                    }
                }
            }
        }
    }
}

pub(super) struct HasMany<'a> {
    pub(super) ident: &'a Ident,
    target: HasManyTarget<'a>,
}

impl<'a> HasMany<'a> {
    pub(super) fn related(field: &RelationField<'a>) -> Self {
        Self {
            ident: field.ident,
            target: HasManyTarget::Related(field.entity),
        }
    }

    pub(super) fn self_reverse(
        field: &RelationField<'a>,
        name: &RelationName,
    ) -> syn::Result<Self> {
        if !is_self_entity(field.entity) {
            return Err(syn::Error::new_spanned(
                field.ident,
                "self_ref has_many field type must be `HasMany<Entity>`",
            ));
        }

        Ok(Self {
            ident: field.ident,
            target: HasManyTarget::Reverse(name.generated_variant()?),
        })
    }

    pub(super) fn delete(&self) -> TokenStream {
        let await_ = await_token();
        let query = self.target.query();
        let detach = self.target.detach(Detach::Delete);

        quote! {
            for item in self.#query.all(db)#await_? {
                #detach
            }
        }
    }
}

impl ToTokens for HasMany<'_> {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        let await_ = await_token();
        let box_pin = box_pin();
        let ident = self.ident;
        let binding = clone_with_mixed_site_span(ident);
        let query = self.target.query();
        let detach = self.target.detach(Detach::Replace);
        let set_parent = match &self.target {
            HasManyTarget::Related(_) => quote!(set_parent_key(&model)),
            HasManyTarget::Reverse(variant) => {
                quote!(set_parent_key_for_self_rev(&model, Relation::#variant))
            }
        };

        tokens.extend(quote! {
            if #binding.is_replace() {
                for item in model.#query.all(db)#await_? {
                    if !#binding.find(&item) {
                        #detach
                    }
                }
            }

            model.#ident = #binding.empty_holder();
            for mut #binding in #binding.into_vec() {
                #binding.#set_parent?;
                let #binding = if #binding.is_changed() {
                    #box_pin(#binding.action(action, db))#await_?
                } else {
                    #binding
                };
                model.#ident.push(#binding);
            }
        });
    }
}
