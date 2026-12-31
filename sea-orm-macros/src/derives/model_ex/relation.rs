use super::super::{
    attributes::parse_attr_value,
    model_schema::{ExField, ModelExSchema},
    relation_field::{
        CompoundKind, Definition, EntityModule, Relation, RelationField, RelationName,
        RelationPath, combine_results, is_self_entity,
    },
    util::{Junction, RelationColumns},
};
use super::entity_loader::ReadRoute;
use proc_macro2::TokenStream;
use quote::{ToTokens, format_ident, quote};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use syn::{Field, Ident, LitStr, TypePath, Visibility, spanned::Spanned};

pub(super) fn parse_relations<'a>(
    schema: &ModelExSchema<'a>,
) -> syn::Result<Vec<CompoundField<'a>>> {
    let pending = schema
        .fields
        .iter()
        .filter_map(|field| match field {
            ExField::Relation(field) => Some(PendingRelation::parse(*field, schema)),
            ExField::Scalar(_) => None,
        })
        .collect::<syn::Result<Vec<_>>>()?;

    let mut generated = HashMap::new();
    let mut variants = HashSet::new();
    for pending_relation in &pending {
        let (Some(variant), Some(_)) = (
            &pending_relation.variant,
            &pending_relation.relation.definition,
        ) else {
            continue;
        };

        if !variants.insert(variant) {
            return Err(syn::Error::new_spanned(
                variant,
                format!("multiple fields generate the same Relation::{variant} variant"),
            ));
        }

        if is_self_entity(pending_relation.field.entity) {
            generated.insert(
                pending_relation.relation.name.load_name.clone(),
                variant.clone(),
            );
        }
    }

    let compounds = pending
        .into_iter()
        .map(|field| field.into_compound(&generated))
        .collect::<syn::Result<Vec<_>>>()?;

    let mut related_variants = HashSet::new();
    for related in compounds.iter().flat_map(CompoundField::related_variants) {
        let variant = related.ident();
        if !related_variants.insert(variant) {
            return Err(syn::Error::new_spanned(
                variant,
                format!("multiple fields generate the same RelatedEntity::{variant} variant"),
            ));
        }
    }

    Ok(compounds)
}

struct PendingRelation<'a> {
    field: RelationField<'a>,
    relation: Relation<ForeignKey>,
    route: ReadRoute,
    variant: Option<Ident>,
    implement_related: bool,
}

impl<'a> PendingRelation<'a> {
    fn parse(field: RelationField<'a>, schema: &ModelExSchema<'_>) -> syn::Result<Self> {
        let compact = schema.attrs.compact_model;
        let relation = field.relation(|from, to| ForeignKey::parse(field.original, from, to))?;
        if compact && relation.declared {
            return Err(syn::Error::new_spanned(
                field.original,
                "You cannot use #[has_one / has_many / belongs_to] on #[sea_orm::compact_model], please use #[sea_orm::model] instead.",
            ));
        }

        let generated_variant = (relation.definition.is_some() && !compact)
            .then(|| relation.name.generated_variant())
            .transpose()?;
        let route = ReadRoute::resolve(
            &field,
            &relation,
            generated_variant.as_ref(),
            schema.has_single_compound_field(field.entity),
        )?;

        let variant = if compact
            || !field.configured
            || matches!(relation.path, RelationPath::SelfVia { .. })
        {
            None
        } else {
            Some(match (generated_variant, &route) {
                (Some(variant), _) => variant,
                (None, ReadRoute::SelfRelation(variant)) => variant.clone(),
                _ => relation.name.generated_variant()?,
            })
        };

        Ok(Self {
            implement_related: relation.declared
                && schema.has_single_configured_field(field.entity),
            field,
            relation,
            route,
            variant,
        })
    }

    fn into_compound(self, generated: &HashMap<String, Ident>) -> syn::Result<CompoundField<'a>> {
        let Relation {
            name,
            path,
            definition,
            ..
        } = self.relation;
        let loads_one = self.field.kind != CompoundKind::HasMany;
        let relation = if let RelationPath::SelfVia {
            module, endpoints, ..
        } = path
        {
            endpoints.map(|(from, to)| GeneratedRelation::SelfVia(SelfVia { module, from, to }))
        } else if let Some(variant) = self.variant {
            let target = if matches!(path, RelationPath::SelfRef { .. }) {
                Target::Local
            } else {
                Target::Related(self.field.entity)
            };

            let definition = match definition {
                Some(Definition::SelfReverse(name)) => {
                    let reverse = reverse_variant(generated, &name)?;
                    Some(Definition::SelfReverse(LitStr::new(
                        &reverse.to_string(),
                        name.span(),
                    )))
                }
                definition => definition,
            };

            let related =
                RelatedEntity::parse(&variant, loads_one, path, self.implement_related, generated)?;

            Some(GeneratedRelation::Named(NamedRelation {
                variant,
                target,
                definition,
                related,
            }))
        } else {
            None
        };

        Ok(CompoundField {
            ident: self.field.ident,
            entity: self.field.entity,
            name,
            loads_one,
            route: self.route,
            relation,
        })
    }
}

fn reverse_variant(generated: &HashMap<String, Ident>, name: &LitStr) -> syn::Result<Ident> {
    match generated.get(&name.value()) {
        Some(variant) => Ok(variant.clone()),
        None => parse_attr_value("relation_reverse", name),
    }
}

pub(super) struct CompoundField<'a> {
    pub(super) ident: &'a Ident,
    /// super::bakery::Entity
    pub(super) entity: &'a TypePath,
    pub(super) loads_one: bool,
    pub(super) route: ReadRoute,
    name: RelationName,
    relation: Option<GeneratedRelation<'a>>,
}

impl CompoundField<'_> {
    pub(super) fn roles(&self) -> impl Iterator<Item = Cow<'_, str>> {
        let name = self.name.load_name.as_str();
        let has_role = self.name.explicit || !matches!(self.route, ReadRoute::SelfVia { .. });
        let role = has_role.then_some(Cow::Borrowed(name));
        let variant = self
            .named()
            .and_then(NamedRelation::generated_variant)
            .filter(|&variant| variant != name)
            .map(|variant| Cow::Owned(variant.to_string()));

        role.into_iter().chain(variant)
    }

    fn named(&self) -> Option<&NamedRelation<'_>> {
        match self.relation.as_ref()? {
            GeneratedRelation::Named(relation) => Some(relation),
            GeneratedRelation::SelfVia(_) => None,
        }
    }

    fn related_variants(&self) -> impl Iterator<Item = RelatedVariant<'_>> + Clone {
        let variants = self.named().and_then(|relation| {
            let related = relation.related.as_ref()?;
            let forward = RelatedVariant {
                relation,
                field: self,
                reverse: None,
            };
            let reverse = related.reverse.as_ref().map(|ident| RelatedVariant {
                reverse: Some(ident),
                ..forward
            });

            Some(std::iter::once(forward).chain(reverse))
        });

        variants.into_iter().flatten()
    }

    fn related_impl(&self) -> Option<TokenStream> {
        match self.relation.as_ref()? {
            GeneratedRelation::SelfVia(forward) => Some(forward.to_token_stream()),
            GeneratedRelation::Named(relation) => {
                let path = relation.related.as_ref()?.implementation.as_ref()?;
                Some(path.related_impl(self.entity, &relation.variant))
            }
        }
    }
}

enum GeneratedRelation<'a> {
    Named(NamedRelation<'a>),
    SelfVia(SelfVia),
}

struct ForeignKey {
    from: RelationColumns,
    to: RelationColumns,
}

impl ForeignKey {
    fn parse(field: &Field, from: Option<&LitStr>, to: Option<&LitStr>) -> syn::Result<Self> {
        let columns = |value: Option<&LitStr>, key: &str, description: &str| {
            let value = value.ok_or_else(|| syn::Error::new_spanned(
                field,
                format!(
                    r#"#[sea_orm(belongs_to)] must include `{key} = "..."` to name the {description} column"#
                ),
            ))?;
            RelationColumns::from_lit(value)
        };

        let (from, to) = combine_results(
            columns(from, "from", "local foreign key"),
            columns(to, "to", "related primary key"),
        )?;

        Ok(Self { from, to })
    }
}

enum Target<'a> {
    Local,
    Related(&'a TypePath),
}

impl Target<'_> {
    fn columns(&self, columns: &RelationColumns) -> LitStr {
        let module = match self {
            Self::Local => None,
            Self::Related(entity) => Some(EntityModule(entity)),
        };

        let expr = match columns.columns.as_slice() {
            [column] => quote!(#module Column::#column),
            columns => quote!((#(#module Column::#columns),*)),
        };
        LitStr::new(&expr.to_string(), columns.span)
    }
}

impl ToTokens for Target<'_> {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        match self {
            Self::Local => "Entity".to_tokens(tokens),
            Self::Related(entity) => {
                LitStr::new(&entity.to_token_stream().to_string(), entity.span()).to_tokens(tokens);
            }
        }
    }
}

struct NamedRelation<'a> {
    variant: Ident,
    target: Target<'a>,
    definition: Option<Definition<ForeignKey>>,
    related: Option<RelatedEntity>,
}

impl NamedRelation<'_> {
    fn generated_variant(&self) -> Option<&Ident> {
        self.definition.as_ref().map(|_| &self.variant)
    }
}

impl ToTokens for NamedRelation<'_> {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        let Some(definition) = &self.definition else {
            return;
        };

        let via_rel = |name: &LitStr| {
            let relation = format!("Relation::{}", name.value());
            quote!(, via_rel = #relation)
        };

        let target = &self.target;
        let definition = match definition {
            Definition::BelongsTo {
                key,
                on_update,
                on_delete,
                skip_fk,
            } => {
                let from = Target::Local.columns(&key.from);
                let to = target.columns(&key.to);
                let on_update = on_update.as_ref().map(|value| quote!(, on_update = #value));
                let on_delete = on_delete.as_ref().map(|value| quote!(, on_delete = #value));
                let skip_fk = skip_fk.then(|| quote!(, skip_fk));
                quote!(belongs_to = #target, from = #from, to = #to #on_update #on_delete #skip_fk)
            }
            Definition::HasOne { via_rel: name } => {
                let via_rel = name.as_ref().map(via_rel);
                quote!(has_one = #target #via_rel)
            }
            Definition::HasMany { via_rel: name } => {
                let via_rel = name.as_ref().map(via_rel);
                quote!(has_many = #target #via_rel)
            }
            Definition::SelfReverse(name) => {
                let via_rel = via_rel(name);
                quote!(has_many = #target #via_rel)
            }
        };

        let variant = &self.variant;
        tokens.extend(quote! {
            #[doc = " Generated by sea-orm-macros"]
            #[sea_orm(#definition)]
            #variant,
        });
    }
}

struct RelatedEntity {
    reverse: Option<Ident>,
    implementation: Option<RelatedPath>,
}

impl RelatedEntity {
    fn parse(
        variant: &Ident,
        loads_one: bool,
        path: RelationPath,
        implement_related: bool,
        generated: &HashMap<String, Ident>,
    ) -> syn::Result<Option<Self>> {
        let (reverse, path) = match path {
            RelationPath::SelfRef { reverse: name } => {
                if !loads_one {
                    return Ok(None);
                }

                let reverse = match name {
                    Some(name) => reverse_variant(generated, &name)?,
                    None => format_ident!("{variant}Reverse"),
                };
                (Some(reverse), RelatedPath::Direct)
            }
            RelationPath::Via { junction, .. } => (None, RelatedPath::Via(junction)),
            _ => (None, RelatedPath::Direct),
        };

        Ok(Some(Self {
            reverse,
            implementation: implement_related.then_some(path),
        }))
    }
}

enum RelatedPath {
    Direct,
    Via(Junction),
}

impl RelatedPath {
    fn related_impl(&self, entity: &TypePath, variant: &Ident) -> TokenStream {
        let methods = if let Self::Via(junction) = self {
            let to = junction.target_def(entity, Some(variant));
            let via = junction.source_def();
            quote! {
                fn to() -> RelationDef {
                    #to
                }

                fn via() -> Option<RelationDef> {
                    Some(#via.rev())
                }
            }
        } else {
            quote! {
                fn to() -> RelationDef {
                    Relation::#variant.def()
                }
            }
        };

        quote! {
            #[doc = " Generated by sea-orm-macros"]
            impl Related<#entity> for Entity {
                #methods
            }
        }
    }
}

struct SelfVia {
    module: Ident,
    from: Ident,
    to: Ident,
}

impl ToTokens for SelfVia {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        let Self { module, from, to } = self;
        tokens.extend(quote! {
            #[doc = " Generated by sea-orm-macros"]
            impl RelatedSelfVia<super::#module::Entity> for Entity {
                fn to() -> RelationDef {
                    super::#module::Relation::#to.def()
                }

                fn via() -> RelationDef {
                    super::#module::Relation::#from.def().rev()
                }
            }
        });
    }
}

#[derive(Clone, Copy)]
struct RelatedVariant<'a> {
    relation: &'a NamedRelation<'a>,
    field: &'a CompoundField<'a>,
    reverse: Option<&'a Ident>,
}

impl<'a> RelatedVariant<'a> {
    fn ident(&self) -> &'a Ident {
        self.reverse.unwrap_or(&self.relation.variant)
    }
}

impl ToTokens for RelatedVariant<'_> {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        let target = Target::Related(self.field.entity);
        let ident = self.ident();
        let def = self.relation.generated_variant().and_then(|forward| {
            if self.reverse.is_some() {
                Some(format!("Relation::{forward}.def().rev()"))
            } else {
                self.field
                    .name
                    .explicit
                    .then(|| format!("Relation::{forward}.def()"))
            }
        });
        let def = def.map(|def| quote!(, def = #def));

        tokens.extend(quote! {
            #[doc = " Generated by sea-orm-macros"]
            #[sea_orm(entity = #target #def)]
            #ident
        });
    }
}

pub(super) struct Relations<'a> {
    pub(super) vis: &'a Visibility,
    pub(super) compact: bool,
    pub(super) fields: &'a [CompoundField<'a>],
}

impl ToTokens for Relations<'_> {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        let impls = self.fields.iter().filter_map(CompoundField::related_impl);
        if self.compact {
            tokens.extend(quote!(#(#impls)*));
            return;
        }

        let variants = self.fields.iter().filter_map(CompoundField::named);
        let related_variants = self.fields.iter().flat_map(CompoundField::related_variants);

        let load_targets = related_variants.clone().map(|variant| {
            let ident = variant.ident();
            let name = if variant.reverse.is_some() {
                quote!(stringify!(#ident))
            } else {
                let name = &variant.field.name.load_name;
                quote!(#name)
            };

            quote!(Self::#ident => (sea_orm::compound::LoadTarget::Relation(#name.to_owned()), None))
        });

        let vis = self.vis;
        tokens.extend(quote! {
            #[doc = " Generated by sea-orm-macros"]
            #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
            #vis enum Relation {
                #(#variants)*
            }

            #(#impls)*

            #[doc = " Generated by sea-orm-macros"]
            #[derive(Copy, Clone, Debug, EnumIter, DeriveRelatedEntity)]
            #vis enum RelatedEntity {
                #(#related_variants),*
            }

            impl EntityLoaderWithParam for RelatedEntity {
                fn into_with_param(self) -> (sea_orm::compound::LoadTarget, Option<sea_orm::compound::LoadTarget>) {
                    match self { #(#load_targets),* }
                }
            }
        });
    }
}
