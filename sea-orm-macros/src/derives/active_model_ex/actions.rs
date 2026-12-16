use super::super::{
    model_schema::ModelExSchema,
    relation_field::{Definition, RelationField, RelationPath},
    util::{async_body, async_return_type, await_token, clone_with_mixed_site_span},
};
use super::{
    ActiveField, DeriveActiveModelEx,
    belongs_to::BelongsTo,
    children::{HasMany, HasOne},
    many_to_many::ManyToMany,
};
use proc_macro2::TokenStream;
use quote::quote;

pub(super) enum RelationMutation<'a> {
    BelongsTo(BelongsTo<'a>),
    HasOne(HasOne<'a>),
    HasMany(HasMany<'a>),
    ManyToMany(ManyToMany<'a>),
}

impl<'a> RelationMutation<'a> {
    pub(super) fn parse(
        field: &RelationField<'a>,
        model: &ModelExSchema<'a>,
    ) -> syn::Result<Option<Self>> {
        let relation = field.relation(|from, _| BelongsTo::parse_from(field.ident, from))?;
        let unique = model.has_single_compound_field(field.entity);
        let by_entity = unique && !relation.name.explicit;
        let direct_child = by_entity && matches!(relation.path, RelationPath::Direct);

        let mutation = match relation.definition {
            Some(Definition::BelongsTo { key, .. }) => {
                let parent = BelongsTo::parse(field, &key, &relation.name, by_entity, model)?;
                Some(Self::BelongsTo(parent))
            }
            Some(Definition::SelfReverse(_)) => {
                let children = HasMany::self_reverse(field, &relation.name)?;
                Some(Self::HasMany(children))
            }
            Some(_) if !direct_child => None,
            Some(Definition::HasOne { .. }) => Some(Self::HasOne(HasOne {
                ident: field.ident,
                entity: field.entity,
            })),
            Some(Definition::HasMany { .. }) => Some(Self::HasMany(HasMany::related(field))),
            None => ManyToMany::parse(field, relation, unique)?.map(Self::ManyToMany),
        };
        Ok(mutation)
    }
}

impl DeriveActiveModelEx<'_> {
    pub(super) fn save_and_delete_methods(&self) -> TokenStream {
        let mut belongs_to = Vec::new();
        let mut has_one = Vec::new();
        let mut has_many = Vec::new();
        let mut many_to_many = Vec::new();

        for field in &self.fields {
            let ActiveField::Relation {
                mutation: Some(mutation),
                ..
            } = field
            else {
                continue;
            };
            match mutation {
                RelationMutation::BelongsTo(parent) => belongs_to.push(parent),
                RelationMutation::HasOne(child) => has_one.push(child),
                RelationMutation::HasMany(children) => has_many.push(children),
                RelationMutation::ManyToMany(links) => many_to_many.push(links),
            }
        }

        let await_ = await_token();
        let restore_parents = belongs_to.iter().map(|parent| parent.restore());
        let take_has_one = has_one.iter().map(|child| child.take());
        let take_many = has_many
            .iter()
            .map(|children| children.ident)
            .chain(many_to_many.iter().map(|links| links.ident))
            .map(|ident| {
                let binding = clone_with_mixed_site_span(ident);
                quote!(let #binding = self.#ident.take();)
            });
        let delete_has_one = has_one.iter().map(|child| child.delete());
        let delete_has_many = has_many.iter().map(|children| children.delete());
        let delete_links = many_to_many.iter().map(|links| links.delete());

        let active_return =
            async_return_type(quote!(Result<Self, sea_orm::DbErr>), Some(quote!('a, C)));
        let model_return =
            async_return_type(quote!(Result<ModelEx, sea_orm::DbErr>), Some(quote!('a, C)));
        let delete_return = async_return_type(
            quote!(Result<sea_orm::DeleteResult, sea_orm::DbErr>),
            Some(quote!('a, C)),
        );

        let delete = async_body(quote! {
            use sea_orm::{IntoActiveModel, TransactionSession};

            let txn = db.begin()#await_?;
            let db = &txn;
            let mut deleted = sea_orm::DeleteResult::empty();

            #(#delete_has_one)*
            #(#delete_has_many)*
            #(#delete_links)*

            let model: ActiveModel = self.into();
            deleted.merge(model.delete(db)#await_?);

            txn.commit()#await_?;

            Ok(deleted)
        });
        let action_body = quote! {
            use sea_orm::{ActiveBelongsTo, ActiveHasOne, ActiveHasMany, IntoActiveModel, TransactionSession};
            let txn = db.begin()#await_?;
            let db = &txn;

            #(#belongs_to)*
            #(#take_has_one)*
            #(#take_many)*

            let model: ActiveModel = self.into();

            // A genuinely new row (no primary key set yet) must reach the database even
            // when no column was explicitly `Set` — e.g. a row with only an auto-increment
            // primary key — so the generated key is returned. An unchanged model that
            // already has a primary key (e.g. re-saving an existing parent only to attach
            // relations) is left untouched, as before, so it is not re-inserted.
            let will_insert = !model.is_update()
                && matches!(
                    action,
                    sea_orm::ActiveModelAction::Insert | sea_orm::ActiveModelAction::Save
                );

            let mut model: Self = if model.is_changed() || will_insert {
                let insert = match action {
                    sea_orm::ActiveModelAction::Insert => true,
                    sea_orm::ActiveModelAction::Update => false,
                    sea_orm::ActiveModelAction::Save => !model.is_update(),
                };
                let model = if insert {
                    model.insert(db)#await_
                } else {
                    model.update(db)#await_
                }?;
                model.into_ex().into()
            } else {
                model.into()
            };

            #(#restore_parents)*
            #(#has_one)*
            #(#has_many)*
            #(#many_to_many)*

            txn.commit()#await_?;

            model
        };

        let insert = async_body(quote! {
            let action = sea_orm::ActiveModelAction::Insert;
            let model = { #action_body };
            model.try_into()
        });
        let update = async_body(quote! {
            let action = sea_orm::ActiveModelAction::Update;
            let model = { #action_body };
            model.try_into()
        });
        let action = async_body(quote! { Ok({ #action_body }) });

        quote! {
            #[doc = " Generated by sea-orm-macros"]
            pub fn insert<'a, C>(mut self, db: &'a C) -> #model_return
            where
                C: sea_orm::TransactionTrait,
            {
                #insert
            }

            #[doc = " Generated by sea-orm-macros"]
            pub fn update<'a, C>(mut self, db: &'a C) -> #model_return
            where
                C: sea_orm::TransactionTrait,
            {
                #update
            }

            #[doc = " Generated by sea-orm-macros"]
            pub fn save<'a, C>(self, db: &'a C) -> #active_return
            where
                C: sea_orm::TransactionTrait,
            {
                self.action(sea_orm::ActiveModelAction::Save, db)
            }

            #[doc = " Generated by sea-orm-macros"]
            pub fn delete<'a, C>(self, db: &'a C) -> #delete_return
            where
                C: sea_orm::TransactionTrait,
            {
                #delete
            }

            #[doc = " Generated by sea-orm-macros"]
            pub fn action<'a, C>(mut self, action: sea_orm::ActiveModelAction, db: &'a C) -> #active_return
            where
                C: sea_orm::TransactionTrait,
            {
                #action
            }
        }
    }
}
