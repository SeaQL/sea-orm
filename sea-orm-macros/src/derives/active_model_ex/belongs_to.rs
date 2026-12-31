use super::super::{
    model_schema::{ExField, ModelExSchema},
    relation_field::{CardinalityKind, CompoundKind, RelationField, RelationName},
    util::{RelationColumns, await_token, box_pin, clone_with_mixed_site_span},
};
use proc_macro2::{Ident, TokenStream};
use quote::{ToTokens, quote};
use syn::{LitStr, Type, TypePath};

// Resolves the belongs-to `RelationDef` used for FK assignment via
// `Related<Entity>` or a specific `Relation` variant.
enum RelationLookup {
    ByRelatedEntity,
    ByRelationVariant(Ident),
}

enum ParentKind<'a> {
    Required,
    Optional(Vec<&'a Ident>),
    HasOne,
}

impl<'a> ParentKind<'a> {
    fn parse(
        kind: CompoundKind,
        from: &RelationColumns,
        model: &ModelExSchema<'a>,
    ) -> syn::Result<Self> {
        let CompoundKind::BelongsTo(cardinality) = kind else {
            return Ok(Self::HasOne);
        };

        let mut nullable = Vec::new();
        for column in &from.columns {
            let field = model
                .fields
                .iter()
                .find_map(|field| match field {
                    ExField::Scalar(field) if field.column.as_ref() == Some(column) => Some(field),
                    _ => None,
                })
                .ok_or_else(|| {
                    syn::Error::new(from.span, format!("unknown `from` column `{column}`"))
                })?;

            if let Type::Path(path) = &field.original.ty
                && path
                    .path
                    .segments
                    .last()
                    .is_some_and(|segment| segment.ident == "Option")
            {
                nullable.push(field.ident);
            }
        }

        match cardinality {
            CardinalityKind::Required if !nullable.is_empty() => Err(syn::Error::new(
                from.span,
                "BelongsTo<Entity> requires non-Option `from` fields",
            )),
            CardinalityKind::Optional if nullable.is_empty() => Err(syn::Error::new(
                from.span,
                "BelongsTo<Option<Entity>> requires at least one `Option<T>` `from` field",
            )),
            CardinalityKind::Required => Ok(Self::Required),
            CardinalityKind::Optional => Ok(Self::Optional(nullable)),
        }
    }
}

pub(super) struct BelongsTo<'a> {
    ident: &'a Ident,
    entity: &'a TypePath,
    kind: ParentKind<'a>,
    relation_lookup: RelationLookup,
}

impl<'a> BelongsTo<'a> {
    pub(super) fn parse_from(ident: &Ident, from: Option<&LitStr>) -> syn::Result<RelationColumns> {
        let from =
            from.ok_or_else(|| syn::Error::new_spanned(ident, "belongs_to must specify `from`"))?;
        RelationColumns::from_lit(from)
    }

    pub(super) fn parse(
        field: &RelationField<'a>,
        from: &RelationColumns,
        name: &RelationName,
        by_entity: bool,
        model: &ModelExSchema<'a>,
    ) -> syn::Result<Self> {
        let kind = ParentKind::parse(field.kind, from, model)?;
        let relation_lookup = if by_entity {
            RelationLookup::ByRelatedEntity
        } else {
            RelationLookup::ByRelationVariant(name.generated_variant()?)
        };

        Ok(Self {
            ident: field.ident,
            entity: field.entity,
            kind,
            relation_lookup,
        })
    }

    pub(super) fn nullable_fields(&self) -> &[&'a Ident] {
        match &self.kind {
            ParentKind::Optional(fields) => fields,
            ParentKind::Required | ParentKind::HasOne => &[],
        }
    }

    fn save_related_model(&self) -> TokenStream {
        let await_ = await_token();
        let box_pin = box_pin();
        let set_parent_key = match &self.relation_lookup {
            RelationLookup::ByRelatedEntity => quote!(self.set_parent_key(&model)?),
            RelationLookup::ByRelationVariant(relation) => {
                quote!(self.set_parent_key_for(&model, Relation::#relation)?)
            }
        };
        let model_action = quote!(#box_pin(model.action(action, db))#await_?);
        quote! {
            let mut model = *model;
            if model.is_update() {
                #set_parent_key;
                if model.is_changed() {
                    model = #model_action;
                }
            } else {
                model = #model_action;
                #set_parent_key;
            }
        }
    }

    pub(super) fn restore(&self) -> TokenStream {
        let ident = self.ident;
        let binding = clone_with_mixed_site_span(ident);

        if matches!(self.kind, ParentKind::HasOne) {
            quote! {
                if let Some(#binding) = #binding {
                    model.#ident = ActiveHasOne::set(Some(#binding));
                }
            }
        } else {
            quote! {
                if #binding.is_set() {
                    model.#ident = #binding;
                }
            }
        }
    }
}

impl ToTokens for BelongsTo<'_> {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        let ident = self.ident;
        let binding = clone_with_mixed_site_span(ident);
        let entity = self.entity;
        let save = self.save_related_model();

        let take_parent = match &self.kind {
            ParentKind::HasOne => quote! {
                match std::mem::take(&mut self.#ident) {
                    ActiveHasOne::Set(Some(model)) => {
                        #save
                        Some(model)
                    }
                    // `NotSet` or `Set(None)`: leave the foreign key as-is (legacy no-op).
                    ActiveHasOne::NotSet | ActiveHasOne::Set(None) => None,
                }
            },
            ParentKind::Required => quote! {
                match self.#ident.take() {
                    ActiveBelongsTo::NotSet => ActiveBelongsTo::NotSet,
                    ActiveBelongsTo::Set(model) => {
                        #save
                        ActiveBelongsTo::<#entity>::set(model)
                    }
                }
            },
            ParentKind::Optional(nullable) => quote! {
                match self.#ident.take() {
                    ActiveBelongsTo::NotSet => ActiveBelongsTo::NotSet,
                    ActiveBelongsTo::Set(Some(model)) => {
                        #save
                        ActiveBelongsTo::<Option<#entity>>::set(Some(model))
                    }
                    ActiveBelongsTo::Set(None) => {
                        #(self.#nullable = sea_orm::Set(None);)*
                        ActiveBelongsTo::Set(None)
                    }
                }
            },
        };
        tokens.extend(quote!(let #binding = #take_parent;));
    }
}
