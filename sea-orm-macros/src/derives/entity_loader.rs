use super::model_ex::relation_load_name;
use super::util::{
    Junction, async_body, async_return_type, await_token, clone_with_mixed_site_span,
};
use proc_macro2::TokenStream;
use quote::quote;
use std::collections::{HashMap, HashSet};
use syn::{Ident, TypePath, Visibility, punctuated::Punctuated, token::Comma};

#[derive(Default)]
pub struct EntityLoaderSchema {
    pub fields: Vec<EntityLoaderField>,
}

pub enum EntityLoaderFieldKind {
    HasOne,
    HasOneSelf,
    HasMany,
    HasManySelf,
    ManyToMany {
        declared_junction: Option<Junction>,
    },
    ManyToManySelf {
        junction_module: Ident,
        reverse: bool,
    },
}

pub struct EntityLoaderField {
    pub field: Ident,
    /// super::bakery::Entity
    pub entity: TypePath,
    pub relation_enum: Option<syn::LitStr>,
    pub kind: EntityLoaderFieldKind,
}

enum Selector<'a> {
    TargetEntity,
    Role(String),
    SelfJunction { module: &'a Ident, reverse: bool },
}

impl Selector<'_> {
    fn matches(&self, target: &Ident, entity: &TypePath) -> TokenStream {
        match self {
            Self::TargetEntity => {
                quote!(#target == sea_orm::compound::LoadTarget::TableRef(#entity.table_ref()))
            }
            Self::Role(role) => quote!(matches!(
                &#target,
                sea_orm::compound::LoadTarget::Relation(name) if name == #role
            )),
            Self::SelfJunction { module, reverse } => {
                let variant = if *reverse {
                    quote!(TableRefRev)
                } else {
                    quote!(TableRef)
                };
                quote!(#target == sea_orm::compound::LoadTarget::#variant(super::#module::Entity.table_ref()))
            }
        }
    }
}

enum ReadRoute<'a> {
    Related,
    LocalRelation(Ident),
    Junction(&'a Junction),
    SelfRelation(Ident),
    SelfVia { module: &'a Ident, reverse: bool },
}

struct FieldLoad<'a> {
    field: &'a EntityLoaderField,
    selectors: Vec<Selector<'a>>,
    route: ReadRoute<'a>,
}

impl<'a> FieldLoad<'a> {
    fn resolve(field: &'a EntityLoaderField, unique_target: bool) -> Option<Self> {
        use EntityLoaderFieldKind::*;

        let name = field.relation_enum.as_ref();
        let local_relation = |name: &syn::LitStr| Ident::new(&name.value(), name.span());
        let route = match &field.kind {
            HasOne | HasMany | ManyToMany { .. } if unique_target => ReadRoute::Related,
            HasOne | HasMany => ReadRoute::LocalRelation(local_relation(name?)),
            ManyToMany { declared_junction } => ReadRoute::Junction(declared_junction.as_ref()?),
            HasOneSelf | HasManySelf => ReadRoute::SelfRelation(local_relation(name?)),
            ManyToManySelf {
                junction_module,
                reverse,
            } => ReadRoute::SelfVia {
                module: junction_module,
                reverse: *reverse,
            },
        };

        let mut selectors = Vec::new();
        match &route {
            ReadRoute::Related => selectors.push(Selector::TargetEntity),
            ReadRoute::SelfVia { module, reverse } => selectors.push(Selector::SelfJunction {
                module,
                reverse: *reverse,
            }),
            _ => {}
        }
        if name.is_some() || !matches!(&route, ReadRoute::SelfVia { .. }) {
            selectors.push(Selector::Role(relation_load_name(&field.entity, name)));
        }

        Some(Self {
            field,
            selectors,
            route,
        })
    }
}

#[derive(Default)]
struct EntityLoaderOutput {
    loader_with_fields: Punctuated<TokenStream, Comma>,
    loader_nest_fields: Punctuated<TokenStream, Comma>,
    select_tuple_fields: Punctuated<TokenStream, Comma>,
    loader_with_set_impl: TokenStream,
    loader_with_2_impl: TokenStream,
    unavailable_roles: TokenStream,
    fetch_select_impl: TokenStream,
    assemble_one: TokenStream,
    load_one: TokenStream,
    load_many: TokenStream,
    load_one_nest: TokenStream,
    load_many_nest: TokenStream,
    load_one_nest_nest: TokenStream,
    load_many_nest_nest: TokenStream,
    with_param_impls: TokenStream,
}

impl FieldLoad<'_> {
    fn expand_selection_into(&self, output: &mut EntityLoaderOutput) {
        let field = &self.field.field;
        let entity = &self.field.entity;
        let target = Ident::new("target", field.span());
        let left = Ident::new("left", field.span());
        let supports_nested = !matches!(&self.route, ReadRoute::SelfRelation(_));

        for selector in &self.selectors {
            let matches_target = selector.matches(&target, entity);
            output.loader_with_set_impl.extend(quote! {
                if #matches_target {
                    self.#field = true;
                }
            });
            if supports_nested {
                let matches_left = selector.matches(&left, entity);
                output.loader_with_2_impl.extend(quote! {
                    if #matches_left {
                        self.with.#field = true;
                        self.load_error = self.load_error.or_else(|| self.nest.#field.unavailable_relation(&right));
                        self.nest.#field.set(right);
                        return self;
                    }
                });
            }
        }
    }

    fn expand_load_into(&self, output: &mut EntityLoaderOutput) {
        let field = self.field;
        let loads_one = matches!(
            &field.kind,
            EntityLoaderFieldKind::HasOne | EntityLoaderFieldKind::HasOneSelf
        );
        match &self.route {
            ReadRoute::Related if loads_one => field.expand_load_one_into(output, None),
            ReadRoute::Related => field.expand_load_many_into(output, None),
            ReadRoute::LocalRelation(relation) if loads_one => {
                field.expand_load_one_into(output, Some(relation));
            }
            ReadRoute::LocalRelation(relation) => {
                field.expand_load_many_into(output, Some(relation))
            }
            ReadRoute::Junction(junction) => field.expand_load_many_via_into(output, junction),
            ReadRoute::SelfRelation(relation) if loads_one => {
                field.expand_load_one_self_into(output, relation);
            }
            ReadRoute::SelfRelation(relation) => field.expand_load_many_self_into(output, relation),
            ReadRoute::SelfVia { module, reverse } => {
                field.expand_load_many_to_many_self_into(output, module, *reverse);
            }
        }
    }
}

impl EntityLoaderField {
    fn expand_loader_with_field_into(&self, output: &mut EntityLoaderOutput) {
        let field = &self.field;

        output.loader_with_fields.push(quote! {
            #[doc = " Generated by sea-orm-macros"]
            pub #field: bool
        });
    }

    fn expand_loader_nest_field_into(&self, output: &mut EntityLoaderOutput) {
        let field = &self.field;
        let nest_type = match &self.kind {
            EntityLoaderFieldKind::HasOne
            | EntityLoaderFieldKind::HasMany
            | EntityLoaderFieldKind::ManyToMany { .. } => {
                let mut entity_module = self.entity.path.clone();
                entity_module.segments.pop();
                entity_module
                    .segments
                    .push(syn::parse_quote!(EntityLoaderWith));
                quote!(#entity_module)
            }
            EntityLoaderFieldKind::HasOneSelf
            | EntityLoaderFieldKind::HasManySelf
            | EntityLoaderFieldKind::ManyToManySelf { .. } => quote!(EntityLoaderWith),
        };

        output.loader_nest_fields.push(quote! {
            #[doc = " Generated by sea-orm-macros"]
            pub #field: #nest_type
        });
    }

    fn expand_relation_tuple_with_param_into(&self, output: &mut EntityLoaderOutput) {
        let mut entity_module = self.entity.path.clone();
        entity_module.segments.pop();
        let mut related_entity = entity_module.clone();
        related_entity.segments.push(syn::parse_quote!(Entity));
        let mut related_relation = entity_module;
        related_relation.segments.push(syn::parse_quote!(Relation));

        output.with_param_impls.extend(quote! {
            impl EntityLoaderWithParam for (Relation, #related_entity) {
                fn into_with_param(self) -> (sea_orm::compound::LoadTarget, Option<sea_orm::compound::LoadTarget>) {
                    (
                        sea_orm::compound::LoadTarget::Relation(sea_orm::RelationTrait::name(&self.0)),
                        Some(sea_orm::compound::LoadTarget::TableRef(self.1.table_ref())),
                    )
                }
            }

            impl EntityLoaderWithParam for (Relation, #related_relation) {
                fn into_with_param(self) -> (sea_orm::compound::LoadTarget, Option<sea_orm::compound::LoadTarget>) {
                    (
                        sea_orm::compound::LoadTarget::Relation(sea_orm::RelationTrait::name(&self.0)),
                        Some(sea_orm::compound::LoadTarget::Relation(sea_orm::RelationTrait::name(&self.1))),
                    )
                }
            }
        });
    }

    fn expand_many_to_many_self_with_param_into(
        &self,
        output: &mut EntityLoaderOutput,
        junction_module: &Ident,
        reverse: bool,
    ) {
        let target_type = if !reverse {
            Ident::new("TableRef", junction_module.span())
        } else {
            Ident::new("TableRefRev", junction_module.span())
        };

        let target_entity = if !reverse {
            quote!(super::#junction_module::Entity)
        } else {
            quote!(super::#junction_module::EntityReverse)
        };

        output.with_param_impls.extend(quote! {
            impl EntityLoaderWithParam for #target_entity {
                fn into_with_param(self) -> (sea_orm::compound::LoadTarget, Option<sea_orm::compound::LoadTarget>) {
                    (sea_orm::compound::LoadTarget::#target_type(super::#junction_module::Entity.table_ref()), None)
                }
            }

            impl<S> EntityLoaderWithParam for (#target_entity, S)
            where
                S: EntityTrait,
                Entity: Related<S>,
            {
                fn into_with_param(self) -> (sea_orm::compound::LoadTarget, Option<sea_orm::compound::LoadTarget>) {
                    (
                        sea_orm::compound::LoadTarget::#target_type(super::#junction_module::Entity.table_ref()),
                        Some(sea_orm::compound::LoadTarget::TableRef(self.1.table_ref())),
                    )
                }
            }
        });
    }

    fn expand_select_one_into(&self, output: &mut EntityLoaderOutput) {
        let field = &self.field;
        let field_binding = clone_with_mixed_site_span(field);
        let entity = &self.entity;

        output.select_tuple_fields.push(quote!(#field_binding));
        output.fetch_select_impl.extend(quote! {
            let select = if with.#field && nest.#field.is_empty() {
                with.#field = false;
                loaded.#field = true;
                select.find_also(Entity, #entity)
            } else {
                select.select_also_fake(#entity)
            };
        });
        output.assemble_one.extend(quote! {
            if loaded.#field {
                model.#field = #field_binding.map(Into::into).map(Box::new).into();
            }
        });
    }

    fn expand_load_one_into(&self, output: &mut EntityLoaderOutput, relation_enum: Option<&Ident>) {
        let field = &self.field;
        let field_binding = clone_with_mixed_site_span(field);
        let entity = &self.entity;
        let await_ = await_token();
        let load = if let Some(relation_enum) = relation_enum {
            quote! {
                models.as_slice().load_one_ex_with_rel(
                    #entity,
                    sea_orm::RelationTrait::def(&Relation::#relation_enum),
                    db,
                )
            }
        } else {
            quote!(models.as_slice().load_one_ex(#entity, db))
        };
        let mut entity_module = self.entity.path.clone();
        entity_module.segments.pop();
        entity_module.segments.push(syn::parse_quote!(EntityLoader));

        output.load_one.extend(quote! {
            if with.#field {
                let #field_binding = #load #await_?;
                let #field_binding = <#entity_module>::load_nest(#field_binding, &nest.#field, db)#await_?;

                for (model, #field_binding) in models.iter_mut().zip(#field_binding) {
                    model.#field = #field_binding.map(Into::into).map(Box::new).into();
                }
            }
        });
        output.load_one_nest.extend(quote! {
            if with.#field {
                let #field_binding = #load #await_?;

                for (model, #field_binding) in models.iter_mut().zip(#field_binding) {
                    if let Some(model) = model.as_mut() {
                        model.#field = #field_binding.map(Into::into).map(Box::new).into();
                    }
                }
            }
        });
        output.load_one_nest_nest.extend(quote! {
            if with.#field {
                let #field_binding = #load #await_?;

                for (models, #field_binding) in models.iter_mut().zip(#field_binding) {
                    for (model, #field_binding) in models.iter_mut().zip(#field_binding) {
                        model.#field = #field_binding.map(Into::into).map(Box::new).into();
                    }
                }
            }
        });
    }

    fn expand_load_many_into(
        &self,
        output: &mut EntityLoaderOutput,
        relation_enum: Option<&Ident>,
    ) {
        let field = &self.field;
        let field_binding = clone_with_mixed_site_span(field);
        let entity = &self.entity;
        let await_ = await_token();
        let load = if let Some(relation_enum) = relation_enum {
            quote! {
                models.as_slice().load_many_ex_with_rel(
                    #entity,
                    sea_orm::RelationTrait::def(&Relation::#relation_enum),
                    db,
                )
            }
        } else {
            quote!(models.as_slice().load_many_ex(#entity, db))
        };
        let mut entity_module = self.entity.path.clone();
        entity_module.segments.pop();
        entity_module.segments.push(syn::parse_quote!(EntityLoader));

        output.load_many.extend(quote! {
            if with.#field {
                let #field_binding = #load #await_?;
                let #field_binding = <#entity_module>::load_nest_nest(#field_binding, &nest.#field, db)#await_?;

                for (model, #field_binding) in models.iter_mut().zip(#field_binding) {
                    model.#field = #field_binding.into();
                }
            }
        });
        output.load_many_nest.extend(quote! {
            if with.#field {
                let #field_binding = #load #await_?;

                for (model, #field_binding) in models.iter_mut().zip(#field_binding) {
                    if let Some(model) = model.as_mut() {
                        model.#field = #field_binding.into();
                    }
                }
            }
        });
        output.load_many_nest_nest.extend(quote! {
            if with.#field {
                let #field_binding = #load #await_?;

                for (models, #field_binding) in models.iter_mut().zip(#field_binding) {
                    for (model, #field_binding) in models.iter_mut().zip(#field_binding) {
                        model.#field = #field_binding.into();
                    }
                }
            }
        });
    }

    fn expand_load_many_via_into(&self, output: &mut EntityLoaderOutput, junction: &Junction) {
        let field = &self.field;
        let field_binding = clone_with_mixed_site_span(field);
        let entity = &self.entity;
        let source = junction.source_def();
        let target = junction.target_def(entity, None);
        let await_ = await_token();
        let mut entity_module = entity.path.clone();
        entity_module.segments.pop();
        entity_module.segments.push(syn::parse_quote!(EntityLoader));

        output.load_many.extend(quote! {
            if with.#field {
                let #field_binding = sea_orm::load_many_via_ex(models.iter(), #entity, (#source, #target), db)#await_?;
                let #field_binding = <#entity_module>::load_nest_nest(#field_binding, &nest.#field, db)#await_?;

                for (model, #field_binding) in models.iter_mut().zip(#field_binding) {
                    model.#field = #field_binding.into();
                }
            }
        });
        let nested = quote! {
            if with.#field {
                let #field_binding = sea_orm::load_many_via_ex(models.iter().flatten(), #entity, (#source, #target), db)#await_?;

                for (model, #field_binding) in models.iter_mut().flatten().zip(#field_binding) {
                    model.#field = #field_binding.into();
                }
            }
        };
        output.load_many_nest.extend(nested.clone());
        output.load_many_nest_nest.extend(nested);
    }

    fn expand_load_one_self_into(&self, output: &mut EntityLoaderOutput, relation_enum: &Ident) {
        let field = &self.field;
        let field_binding = clone_with_mixed_site_span(field);
        let entity = &self.entity;
        let await_ = if cfg!(feature = "async") {
            quote!(.await)
        } else {
            quote!()
        };

        output.load_one.extend(quote! {
            if with.#field {
                let #field_binding = models.as_slice().load_self_ex(#entity, Relation::#relation_enum, db)#await_?;

                for (model, #field_binding) in models.iter_mut().zip(#field_binding) {
                    model.#field = #field_binding.map(Into::into).map(Box::new).into();
                }
            }
        });
    }

    fn expand_load_many_self_into(&self, output: &mut EntityLoaderOutput, relation_enum: &Ident) {
        let field = &self.field;
        let field_binding = clone_with_mixed_site_span(field);
        let entity = &self.entity;
        let await_ = if cfg!(feature = "async") {
            quote!(.await)
        } else {
            quote!()
        };

        output.load_many.extend(quote! {
            if with.#field {
                let #field_binding = models.as_slice().load_self_many_ex(#entity, Relation::#relation_enum, db)#await_?;

                for (model, #field_binding) in models.iter_mut().zip(#field_binding) {
                    model.#field = #field_binding.into();
                }
            }
        });
    }

    fn expand_load_many_to_many_self_into(
        &self,
        output: &mut EntityLoaderOutput,
        junction_module: &Ident,
        reverse: bool,
    ) {
        let field = &self.field;
        let field_binding = clone_with_mixed_site_span(field);
        let await_ = if cfg!(feature = "async") {
            quote!(.await)
        } else {
            quote!()
        };

        output.load_many.extend(quote! {
            if with.#field {
                let #field_binding = models.as_slice().load_self_via_ex(super::#junction_module::Entity, #reverse, db)#await_?;
                let #field_binding = EntityLoader::load_nest_nest(#field_binding, &nest.#field, db)#await_?;

                for (model, #field_binding) in models.iter_mut().zip(#field_binding) {
                    model.#field = #field_binding.into();
                }
            }
        });
        output.load_many_nest.extend(quote! {
            if with.#field {
                let #field_binding = models.as_slice().load_self_via_ex(super::#junction_module::Entity, #reverse, db)#await_?;

                for (model, #field_binding) in models.iter_mut().zip(#field_binding) {
                    if let Some(model) = model.as_mut() {
                        model.#field = #field_binding.into();
                    }
                }
            }
        });
        output.load_many_nest_nest.extend(quote! {
            if with.#field {
                let #field_binding = models.as_slice().load_self_via_ex(super::#junction_module::Entity, #reverse, db)#await_?;

                for (models, #field_binding) in models.iter_mut().zip(#field_binding) {
                    for (model, #field_binding) in models.iter_mut().zip(#field_binding) {
                        model.#field = #field_binding.into();
                    }
                }
            }
        });
    }
}

impl EntityLoaderOutput {
    fn from_schema(schema: &EntityLoaderSchema) -> Self {
        let total_count = schema.fields.iter().fold(
            HashMap::<&TypePath, usize>::new(),
            |mut total_count, field| {
                *total_count.entry(&field.entity).or_insert(0) += 1;
                total_count
            },
        );
        let mut relation_tuple_impls = HashSet::<&TypePath>::new();
        let mut handled_roles = HashSet::new();
        let mut unavailable_fields = Vec::new();
        let mut select_arity = 1;
        let mut output = Self::default();
        output.select_tuple_fields.push(quote!(model));

        for field in &schema.fields {
            field.expand_loader_with_field_into(&mut output);
            field.expand_loader_nest_field_into(&mut output);

            let unique_target = total_count[&field.entity] == 1;
            let Some(load) = FieldLoad::resolve(field, unique_target) else {
                unavailable_fields.push(field);
                continue;
            };
            handled_roles.extend(load.selectors.iter().filter_map(|selector| match selector {
                Selector::Role(role) => Some(role.clone()),
                _ => None,
            }));
            load.expand_selection_into(&mut output);

            match &load.route {
                ReadRoute::SelfVia { module, reverse } => {
                    field.expand_many_to_many_self_with_param_into(&mut output, module, *reverse);
                }
                ReadRoute::LocalRelation(_) | ReadRoute::Junction(_)
                    if relation_tuple_impls.insert(&field.entity) =>
                {
                    field.expand_relation_tuple_with_param_into(&mut output);
                }
                _ => {}
            }
            if matches!(&field.kind, EntityLoaderFieldKind::HasOne)
                && matches!(&load.route, ReadRoute::Related)
            {
                select_arity += 1;
                if select_arity <= 3 {
                    field.expand_select_one_into(&mut output);
                }
            }
            load.expand_load_into(&mut output);
        }

        for field in unavailable_fields {
            let role = relation_load_name(&field.entity, field.relation_enum.as_ref());
            if !handled_roles.insert(role.clone()) {
                continue;
            }
            let reason = match &field.kind {
                EntityLoaderFieldKind::ManyToMany { .. } => {
                    "no junction read path is declared for this field"
                }
                _ => "no local relation variant is configured for this field",
            };
            let field_name = &field.field;
            output.unavailable_roles.extend(quote! {
                #role => Some(concat!(
                    "EntityLoader cannot load `", module_path!(), "::", stringify!(#field_name),
                    "`: ", #reason
                )),
            });
        }

        output
    }
}

pub fn expand_entity_loader(vis: &Visibility, schema: EntityLoaderSchema) -> TokenStream {
    let EntityLoaderOutput {
        loader_with_fields,
        loader_nest_fields,
        select_tuple_fields,
        loader_with_set_impl,
        loader_with_2_impl,
        unavailable_roles,
        fetch_select_impl,
        assemble_one,
        load_one,
        load_many,
        load_one_nest,
        load_many_nest,
        load_one_nest_nest,
        load_many_nest_nest,
        with_param_impls,
    } = EntityLoaderOutput::from_schema(&schema);

    let await_ = await_token();

    let fetch_return =
        async_return_type(quote!(Result<R, sea_orm::DbErr>), Some(quote!('a, C, R, M)));
    let all_return = async_return_type(
        quote!(Result<Vec<ModelEx>, sea_orm::DbErr>),
        Some(quote!('a, C)),
    );
    let one_return = async_return_type(
        quote!(Result<Option<ModelEx>, sea_orm::DbErr>),
        Some(quote!('a, C)),
    );

    let fetch_query = quote! {
        let mut loaded = EntityLoaderWith::default();

        #fetch_select_impl

        let select = if let Some((page, page_size)) = pagination {
            let select = sea_orm::QuerySelect::limit(select, page_size);
            sea_orm::QuerySelect::offset(select, page_size * page)
        } else {
            select
        };
        let query = select.all(db);
    };
    let fetch_models = quote! {
        let (query, loaded) = prepared?;
        let models = query #await_?;

        let models = models.into_iter().map(|(#select_tuple_fields)| {
            let mut model = model.into_ex();
            #assemble_one
            model
        }).collect::<Vec<_>>();

        Self::load(models, &with, &nest, db)#await_.map(map)
    };
    let fetch_body = async_body(fetch_models);
    let async_trait = if cfg!(feature = "async") {
        quote!(#[async_trait::async_trait])
    } else {
        quote!()
    };

    let load_return = async_return_type(
        quote!(Result<Vec<ModelEx>, sea_orm::DbErr>),
        Some(quote!('a, 'w, 'n, C)),
    );
    let load_nest_return = async_return_type(
        quote!(Result<Vec<Option<ModelEx>>, sea_orm::DbErr>),
        Some(quote!('a, 'w, C)),
    );
    let load_nest_nest_return = async_return_type(
        quote!(Result<Vec<Vec<ModelEx>>, sea_orm::DbErr>),
        Some(quote!('a, 'w, C)),
    );
    let load_body = async_body(quote! {
        use sea_orm::LoaderTraitEx;
        #load_one
        #load_many
        Ok(models)
    });
    let load_nest_body = async_body(quote! {
        use sea_orm::LoaderTraitEx;
        #load_one_nest
        #load_many_nest
        Ok(models)
    });
    let load_nest_nest_body = async_body(quote! {
        use sea_orm::NestedLoaderTrait;
        #load_one_nest_nest
        #load_many_nest_nest
        Ok(models)
    });
    let fetch_page = quote! {
        self.fetch(
            db,
            (page_size != 0).then_some((page, page_size)),
            ::std::convert::identity,
        )
    };
    let fetch_page = if cfg!(feature = "async") {
        quote!(::std::boxed::Box::pin(#fetch_page))
    } else {
        fetch_page
    };
    let invalid_page_size = {
        let panic = quote!(panic!("page_size should not be zero"));
        if cfg!(feature = "async") {
            quote!(return ::std::boxed::Box::pin(async move { #panic }))
        } else {
            panic
        }
    };
    let num_items = quote! {
        if page_size == 0 {
            #invalid_page_size
        }
        let mut select = self.select;
        sea_orm::QueryTrait::query(&mut select).reset_limit().reset_offset();
        sea_orm::PaginatorTrait::count(select, db)
    };

    let loader_signature = |name: TokenStream, args: TokenStream, output: TokenStream| {
        let result = quote!(Result<#output, sea_orm::DbErr>);
        if cfg!(feature = "async") {
            quote! {
                fn #name<'db, 'async_trait, C>(self, db: &'db C, #args)
                    -> ::std::pin::Pin<::std::boxed::Box<
                        dyn ::std::future::Future<Output = #result>
                            + ::std::marker::Send
                            + 'async_trait,
                    >>
                where
                    'db: 'async_trait,
                    C: sea_orm::ConnectionTrait + 'async_trait,
                    Self: 'async_trait,
            }
        } else {
            quote! {
                fn #name<C: sea_orm::ConnectionTrait>(self, db: &C, #args) -> #result
            }
        }
    };
    let fetch_signature = loader_signature(
        quote!(fetch),
        quote!(page: u64, page_size: u64),
        quote!(Vec<Self::ModelEx>),
    );
    let num_items_signature =
        loader_signature(quote!(num_items), quote!(page_size: u64), quote!(u64));

    quote! {

    #[doc = " Generated by sea-orm-macros"]
    #[derive(Clone)]
    #vis struct EntityLoader {
        select: sea_orm::Select<Entity>,
        with: EntityLoaderWith,
        nest: EntityLoaderNest,
        load_error: Option<&'static str>,
    }

    #[doc = " Generated by sea-orm-macros"]
    #[derive(Debug, Default, Clone, PartialEq, Eq)]
    #vis struct EntityReverse;

    impl sea_orm::compound::EntityReverse for EntityReverse {
        type Entity = Entity;
    }

    #[doc = " Generated by sea-orm-macros"]
    #[derive(Debug, Default, Clone, PartialEq, Eq)]
    #vis struct EntityLoaderWith {
        #loader_with_fields
    }

    #[doc = " Generated by sea-orm-macros"]
    #[derive(Debug, Default, Clone, PartialEq, Eq)]
    #vis struct EntityLoaderNest {
        #loader_nest_fields
    }

    impl Entity {
        #[doc = " Generated by sea-orm-macros"]
        pub const REVERSE: EntityReverse = EntityReverse;
    }

    impl EntityLoaderWith {
        #[doc = " Generated by sea-orm-macros"]
        pub fn is_empty(&self) -> bool {
            self == &Self::default()
        }
        #[doc = " Generated by sea-orm-macros"]
        pub fn set(&mut self, target: sea_orm::compound::LoadTarget) {
            #loader_with_set_impl
        }

        #[doc(hidden)]
        pub fn unavailable_relation(&self, target: &sea_orm::compound::LoadTarget) -> Option<&'static str> {
            match target {
                sea_orm::compound::LoadTarget::Relation(role) => match role.as_str() {
                    #unavailable_roles
                    _ => None,
                },
                _ => None,
            }
        }
    }

    #[doc = " Parameters for EntityLoader"]
    #vis trait EntityLoaderWithParam {
        #[doc = " Generated by sea-orm-macros"]
        fn into_with_param(self) -> (sea_orm::compound::LoadTarget, Option<sea_orm::compound::LoadTarget>);
    }

    #[automatically_derived]
    impl<R> EntityLoaderWithParam for R
    where
        R: EntityTrait,
        Entity: Related<R>,
    {
        fn into_with_param(self) -> (sea_orm::compound::LoadTarget, Option<sea_orm::compound::LoadTarget>) {
            (sea_orm::compound::LoadTarget::TableRef(self.table_ref()), None)
        }
    }

    #[automatically_derived]
    impl<R, S> EntityLoaderWithParam for (R, S)
    where
        R: EntityTrait,
        Entity: Related<R>,
        S: EntityTrait,
        R: Related<S>,
    {
        fn into_with_param(self) -> (sea_orm::compound::LoadTarget, Option<sea_orm::compound::LoadTarget>) {
            (
                sea_orm::compound::LoadTarget::TableRef(self.0.table_ref()),
                Some(sea_orm::compound::LoadTarget::TableRef(self.1.table_ref())),
            )
        }
    }

    #[automatically_derived]
    impl<R, S> EntityLoaderWithParam for sea_orm::compound::EntityLoaderWithSelf<R, S>
    where
        R: EntityTrait,
        Entity: Related<R>,
        S: EntityTrait,
        R: RelatedSelfVia<S>,
    {
        fn into_with_param(self) -> (sea_orm::compound::LoadTarget, Option<sea_orm::compound::LoadTarget>) {
            (
                sea_orm::compound::LoadTarget::TableRef(self.0.table_ref()),
                Some(sea_orm::compound::LoadTarget::TableRef(self.1.table_ref())),
            )
        }
    }

    #[automatically_derived]
    impl<R, S, SR> EntityLoaderWithParam for sea_orm::compound::EntityLoaderWithSelfRev<R, SR>
    where
        R: EntityTrait,
        Entity: Related<R>,
        S: EntityTrait,
        R: RelatedSelfVia<S>,
        SR: sea_orm::compound::EntityReverse<Entity = S>,
    {
        fn into_with_param(self) -> (sea_orm::compound::LoadTarget, Option<sea_orm::compound::LoadTarget>) {
            (
                sea_orm::compound::LoadTarget::TableRef(self.0.table_ref()),
                Some(sea_orm::compound::LoadTarget::TableRefRev(S::default().table_ref())),
            )
        }
    }

    #[automatically_derived]
    impl EntityLoaderWithParam for Relation {
        fn into_with_param(self) -> (sea_orm::compound::LoadTarget, Option<sea_orm::compound::LoadTarget>) {
            (sea_orm::compound::LoadTarget::Relation(self.name()), None)
        }
    }

    #with_param_impls

    #[automatically_derived]
    impl std::fmt::Debug for EntityLoader {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("EntityLoader")
            .field("select", &match (Entity::default().schema_name(), Entity::default().table_name()) {
                (Some(s), t) => format!("{s}.{t}"),
                (None, t) => t.to_owned(),
            })
            .field("with", &self.with)
            .field("nest", &self.nest)
            .finish()
        }
    }

    #[automatically_derived]
    impl sea_orm::QueryFilter for EntityLoader {
        type QueryStatement = <sea_orm::Select<Entity> as sea_orm::QueryFilter>::QueryStatement;

        fn query(&mut self) -> &mut Self::QueryStatement {
            sea_orm::QueryFilter::query(&mut self.select)
        }
    }

    #[automatically_derived]
    impl sea_orm::QueryOrder for EntityLoader {
        type QueryStatement = <sea_orm::Select<Entity> as sea_orm::QueryOrder>::QueryStatement;

        fn query(&mut self) -> &mut Self::QueryStatement {
            sea_orm::QueryOrder::query(&mut self.select)
        }
    }

    #[automatically_derived]
    impl sea_orm::QueryJoin for EntityLoader {
        fn join(mut self, join: sea_orm::JoinType, rel: sea_orm::RelationDef) -> Self {
            self.select = sea_orm::QuerySelect::join(self.select, join, rel);
            self
        }

        fn join_rev(mut self, join: sea_orm::JoinType, rel: sea_orm::RelationDef) -> Self {
            self.select = sea_orm::QuerySelect::join_rev(self.select, join, rel);
            self
        }

        fn join_as<I: sea_orm::sea_query::IntoIden>(mut self, join: sea_orm::JoinType, rel: sea_orm::RelationDef, alias: I) -> Self {
            self.select = sea_orm::QuerySelect::join_as(self.select, join, rel, alias);
            self
        }

        fn join_as_rev<I: sea_orm::sea_query::IntoIden>(mut self, join: sea_orm::JoinType, rel: sea_orm::RelationDef, alias: I) -> Self {
            self.select = sea_orm::QuerySelect::join_as_rev(self.select, join, rel, alias);
            self
        }
    }

    #[automatically_derived]
    #async_trait
    impl sea_orm::compound::EntityLoaderTrait<Entity> for EntityLoader {
        type ModelEx = ModelEx;

        #fetch_signature {
            #fetch_page
        }

        #num_items_signature {
            #num_items
        }
    }

    impl Entity {
        #[doc = " Generated by sea-orm-macros"]
        pub fn load() -> EntityLoader {
            EntityLoader {
                select: Entity::find(),
                with: Default::default(),
                nest: Default::default(),
                load_error: None,
            }
        }
    }

    impl EntityLoader {
        #[doc = " Generated by sea-orm-macros"]
        pub fn one<'a, C: sea_orm::ConnectionTrait>(mut self, db: &'a C) -> #one_return {
            self.select = sea_orm::QuerySelect::limit(self.select, 1);
            self.fetch(db, None, |models| models.into_iter().next())
        }

        #[doc = " Generated by sea-orm-macros"]
        pub fn all<'a, C: sea_orm::ConnectionTrait>(self, db: &'a C) -> #all_return {
            self.fetch(db, None, ::std::convert::identity)
        }

        #[doc = " Generated by sea-orm-macros"]
        pub fn with<T: EntityLoaderWithParam>(mut self, param: T) -> Self {
            match param.into_with_param() {
                (left, None) => self.with_1(left),
                (left, Some(right)) => self.with_2(left, right),
            }
        }

        fn with_1(mut self, load_target: sea_orm::compound::LoadTarget) -> Self {
            self.load_error = self.load_error.or_else(|| self.with.unavailable_relation(&load_target));
            self.with.set(load_target);
            self
        }

        fn with_2(mut self, left: sea_orm::compound::LoadTarget, right: sea_orm::compound::LoadTarget) -> Self {
            self.load_error = self.load_error.or_else(|| self.with.unavailable_relation(&left));
            #loader_with_2_impl
            self
        }

        #[doc = " Generated by sea-orm-macros"]
        fn fetch<'a, C, R, M>(self, db: &'a C, pagination: Option<(u64, u64)>, map: M) -> #fetch_return
        where
            C: sea_orm::ConnectionTrait,
            M: ::std::ops::FnOnce(Vec<ModelEx>) -> R + ::std::marker::Send,
        {
            let Self { select, mut with, nest, load_error } = self;
            let prepared = match load_error {
                Some(error) => Err(sea_orm::DbErr::Query(sea_orm::RuntimeErr::Internal(error.to_owned()))),
                None => {
                    #fetch_query
                    Ok((query, loaded))
                }
            };
            #fetch_body
        }

        #[doc = " Generated by sea-orm-macros"]
        pub fn load<'a, 'w, 'n, C: sea_orm::ConnectionTrait>(mut models: Vec<ModelEx>, with: &'w EntityLoaderWith, nest: &'n EntityLoaderNest, db: &'a C) -> #load_return {
            #load_body
        }

        #[doc = " Generated by sea-orm-macros"]
        pub fn load_nest<'a, 'w, C: sea_orm::ConnectionTrait>(mut models: Vec<Option<ModelEx>>, with: &'w EntityLoaderWith, db: &'a C) -> #load_nest_return {
            #load_nest_body
        }

        #[doc = " Generated by sea-orm-macros"]
        pub fn load_nest_nest<'a, 'w, C: sea_orm::ConnectionTrait>(mut models: Vec<Vec<ModelEx>>, with: &'w EntityLoaderWith, db: &'a C) -> #load_nest_nest_return {
            #load_nest_nest_body
        }
    }

    }
}
