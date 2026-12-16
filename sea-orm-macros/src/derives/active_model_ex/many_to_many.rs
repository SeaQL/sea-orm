use super::super::{
    relation_field::{Relation, RelationField, RelationName, RelationPath},
    util::{Junction, RelationColumns, await_token, box_pin, clone_with_mixed_site_span},
};
use proc_macro2::{Ident, TokenStream};
use quote::{ToTokens, quote};
use syn::TypePath;

enum LinkPath<'a> {
    Related(Ident),
    Defined {
        junction: Junction,
        target: &'a TypePath,
    },
    SelfRef {
        module: Ident,
        reverse: bool,
    },
}

impl<'a> LinkPath<'a> {
    fn resolve(
        entity: &'a TypePath,
        mut junction: Junction,
        name: &RelationName,
        unique_target: bool,
    ) -> syn::Result<Self> {
        if unique_target
            && junction.target_relation.is_none()
            && (name.explicit || junction.source_relation.is_some())
        {
            junction.target_relation = Some(name.generated_variant()?);
        }

        if junction.source_relation.is_none() && junction.target_relation.is_none() {
            Ok(Self::Related(junction.module))
        } else {
            Ok(Self::Defined {
                junction,
                target: entity,
            })
        }
    }

    fn module(&self) -> &Ident {
        match self {
            Self::Related(module) | Self::SelfRef { module, .. } => module,
            Self::Defined { junction, .. } => &junction.module,
        }
    }
}

pub(super) struct ManyToMany<'a> {
    pub(super) ident: &'a Ident,
    path: LinkPath<'a>,
}

impl<'a> ManyToMany<'a> {
    pub(super) fn parse(
        field: &RelationField<'a>,
        relation: Relation<RelationColumns>,
        unique: bool,
    ) -> syn::Result<Option<Self>> {
        let path = match relation.path {
            RelationPath::SelfVia {
                module, reverse, ..
            } => LinkPath::SelfRef { module, reverse },
            RelationPath::Via { junction, .. } if relation.declared => {
                LinkPath::resolve(field.entity, junction, &relation.name, unique)?
            }
            _ => return Ok(None),
        };
        Ok(Some(Self {
            ident: field.ident,
            path,
        }))
    }

    pub(super) fn delete(&self) -> TokenStream {
        let await_ = await_token();
        let module = self.path.module();
        let entity = quote!(super::#module::Entity);
        let delete_links = match &self.path {
            LinkPath::Related(_) => quote!(self.delete_links(#entity, db)),
            LinkPath::Defined { junction, .. } => {
                let source = junction.source_def();
                quote!(self.delete_links_with_def(#entity, #source, db))
            }
            LinkPath::SelfRef { .. } => quote!(self.delete_links_self(#entity, db)),
        };

        quote!(deleted.merge(#delete_links #await_?);)
    }
}

impl ToTokens for ManyToMany<'_> {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        let await_ = await_token();
        let box_pin = box_pin();
        let ident = self.ident;
        let binding = clone_with_mixed_site_span(ident);
        let module = self.path.module();
        let entity = quote!(super::#module::Entity);
        let args = quote!(model.#ident.as_slice(), model.#ident.is_replace(), db);

        let save_links = match &self.path {
            LinkPath::Related(_) => quote!(model.establish_links(#entity, #args)),
            LinkPath::Defined { junction, target } => {
                let source = junction.source_def();
                let target = junction.target_def(target, None);
                quote!(model.establish_links_with_defs(#entity, (#source, #target), #args))
            }
            LinkPath::SelfRef { reverse, .. } => {
                if *reverse {
                    quote!(model.establish_links_self_rev(#entity, #args))
                } else {
                    quote!(model.establish_links_self(#entity, #args))
                }
            }
        };

        tokens.extend(quote! {
            model.#ident = #binding.empty_holder();
            // TODO: Batch save?
            for item in #binding.into_vec() {
                let item = if item.is_update() && !item.is_changed() {
                    item
                } else {
                    #box_pin(item.action(action, db))#await_?
                };
                model.#ident.push(item);
            }

            #save_links #await_?;
        });
    }
}
