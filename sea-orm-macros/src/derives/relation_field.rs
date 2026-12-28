use super::{
    attributes::{define_attrs, parse_attr_value, parse_attrs},
    util::{Junction, combine_error, parse_ident},
};
use heck::ToUpperCamelCase;
use proc_macro2::{Ident, Span, TokenStream};
use quote::{ToTokens, quote};
use syn::{
    Field, GenericArgument, LitStr, PathArguments, PathSegment, Type, TypePath, spanned::Spanned,
};

const INVALID_BELONGS_TO_TARGET: &str =
    "BelongsTo generic argument must be an Entity or Option<Entity>";

#[derive(Clone, Copy)]
pub(super) struct RelationField<'a> {
    pub(super) original: &'a Field,
    pub(super) ident: &'a Ident,
    pub(super) kind: CompoundKind,
    pub(super) entity: &'a TypePath,
    pub(super) configured: bool,
}

impl<'a> RelationField<'a> {
    pub(super) fn is_relation_type(ty: &Type) -> bool {
        Self::wrapper(ty).is_some()
    }

    /// Parses `BelongsTo<Entity>`, `BelongsTo<Option<Entity>>`, `HasOne<Entity>`, and `HasMany<Entity>`.
    pub(super) fn parse(field: &'a Field) -> syn::Result<Option<Self>> {
        let Some(wrapper) = Self::wrapper(&field.ty) else {
            return Ok(None);
        };

        let ident = field
            .ident
            .as_ref()
            .ok_or_else(|| syn::Error::new_spanned(field, "expected a named relation field"))?;

        let name = &wrapper.ident;
        let argument = single_type_argument(wrapper);
        let (kind, entity) = if name == "BelongsTo" {
            let target = argument.ok_or_else(|| {
                let message = match &wrapper.arguments {
                    PathArguments::AngleBracketed(args)
                        if !matches!(args.args.first(), Some(GenericArgument::Type(_))) =>
                    {
                        INVALID_BELONGS_TO_TARGET
                    }
                    _ => "BelongsTo requires an Entity or Option<Entity> generic argument",
                };
                syn::Error::new_spanned(&field.ty, message)
            })?;
            CompoundKind::parse_belongs_to_target(target)?
        } else {
            let entity = argument.and_then(entity_path).ok_or_else(|| {
                syn::Error::new_spanned(
                    &field.ty,
                    format!("{name} requires an Entity generic argument"),
                )
            })?;

            let kind = if name == "HasOne" {
                CompoundKind::HasOne
            } else {
                CompoundKind::HasMany
            };
            (kind, entity)
        };

        Ok(Some(Self {
            original: field,
            ident,
            kind,
            entity,
            configured: field.attrs.iter().any(|attr| {
                attr.path().is_ident("sea_orm")
                    && matches!(&attr.meta, syn::Meta::List(list) if !list.tokens.is_empty())
            }),
        }))
    }

    pub(super) fn relation<K>(
        &self,
        parse_key: impl FnOnce(Option<&LitStr>, Option<&LitStr>) -> syn::Result<K>,
    ) -> syn::Result<Relation<K>> {
        parse_attrs! { sea_orm, &self.original.attrs =>
            #[flatten] declared_kind: Option<DeclaredKind>,
            self_ref: bool,
            reverse: bool,
            skip_fk: bool,
            from: Option<LitStr>,
            to: Option<LitStr>,
            via: Option<LitStr>,
            via_rel: Option<LitStr>,
            relation_enum: Option<LitStr>,
            relation_reverse: Option<LitStr>,
            on_update: Option<LitStr>,
            on_delete: Option<LitStr>,
        }

        let mut error = None;
        let mut mismatch = |message: &str| {
            combine_error(
                &mut error,
                syn::Error::new_spanned(&self.original.ty, message),
            );
        };

        let declared = declared_kind.is_some();
        let direct_self_ref = self_ref && via.is_none();
        let kind = if direct_self_ref && from.is_some() && to.is_some() {
            if matches!(
                declared_kind,
                Some(DeclaredKind::HasOne | DeclaredKind::HasMany)
            ) {
                mismatch(
                    "a self reference with `from` and `to` cannot also declare `has_one` or `has_many`",
                );
            }
            Some(DeclaredKind::BelongsTo)
        } else {
            declared_kind
        };

        let has_many = matches!(kind, Some(DeclaredKind::HasMany));
        let definition = match kind {
            Some(DeclaredKind::BelongsTo) => {
                if self.kind == CompoundKind::HasMany {
                    mismatch("belongs_to must be paired with BelongsTo or HasOne");
                }

                parse_key(from.as_ref(), to.as_ref()).map(|key| {
                    Some(Definition::BelongsTo {
                        key,
                        on_update,
                        on_delete,
                        skip_fk,
                    })
                })
            }
            Some(DeclaredKind::HasOne) => {
                if self.kind != CompoundKind::HasOne {
                    mismatch("has_one must be paired with HasOne");
                }

                Ok(Some(Definition::HasOne { via_rel }))
            }
            Some(DeclaredKind::HasMany) | None => {
                if has_many && self.kind != CompoundKind::HasMany {
                    mismatch("has_many must be paired with HasMany");
                }

                if direct_self_ref
                    && self.kind == CompoundKind::HasMany
                    && let Some(name) = relation_reverse.take()
                {
                    Definition::self_reverse(name, via_rel).map(Some)
                } else {
                    Ok((has_many && via.is_none()).then_some(Definition::HasMany { via_rel }))
                }
            }
        };

        if self_ref
            && via.is_some()
            && (!is_self_entity(self.entity) || self.kind != CompoundKind::HasMany)
        {
            mismatch("self_ref + via field type must be `HasMany<Entity>`");
        }

        if direct_self_ref && relation_enum.is_none() {
            combine_error(
                &mut error,
                syn::Error::new_spanned(self.original, "self_ref must specify `relation_enum`"),
            );
        }

        let junction = via
            .as_ref()
            .map(|via| {
                if self_ref {
                    Junction::from_self_ref(via)
                } else if has_many {
                    Junction::from_many_to_many(via, from.as_ref(), to.as_ref())
                } else {
                    Junction::from_lit(via)
                }
            })
            .transpose();

        let (_, (junction, definition)) = combine_results(
            error.map_or(Ok(()), Err),
            combine_results(junction, definition),
        )?;

        let path = match junction {
            Some(junction) if self_ref => {
                RelationPath::self_via(junction.module, reverse, from.zip(to))?
            }
            Some(junction) => RelationPath::Via {
                junction,
                reverse: reverse && !has_many,
            },
            None if self_ref => RelationPath::SelfRef {
                reverse: relation_reverse,
            },
            None => RelationPath::Direct,
        };

        Ok(Relation {
            name: RelationName::new(self.entity, relation_enum.as_ref()),
            declared,
            path,
            definition,
        })
    }

    pub(super) fn type_argument(&self) -> TokenStream {
        let entity = self.entity;
        if self.kind == CompoundKind::BelongsTo(CardinalityKind::Optional) {
            quote!(Option<#entity>)
        } else {
            quote!(#entity)
        }
    }

    fn wrapper(ty: &Type) -> Option<&PathSegment> {
        let Type::Path(path) = ty else {
            return None;
        };

        path.path.segments.last().filter(|segment| {
            let name = &segment.ident;
            name == "BelongsTo" || name == "HasOne" || name == "HasMany"
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CardinalityKind {
    Required,
    Optional,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CompoundKind {
    BelongsTo(CardinalityKind),
    HasOne,
    HasMany,
}

impl CompoundKind {
    fn parse_belongs_to_target(ty: &Type) -> syn::Result<(Self, &TypePath)> {
        let Type::Path(target) = ty else {
            return Err(syn::Error::new_spanned(ty, INVALID_BELONGS_TO_TARGET));
        };

        let target_name = last_path_segment(target)?;
        if target_name.ident == "Entity" {
            Ok((Self::BelongsTo(CardinalityKind::Required), target))
        } else if target_name.ident == "Option"
            && matches!(target_name.arguments, PathArguments::AngleBracketed(_))
        {
            let entity = single_type_argument(target_name)
                .and_then(entity_path)
                .ok_or_else(|| {
                    syn::Error::new_spanned(ty, "BelongsTo optional target must be Option<Entity>")
                })?;

            Ok((Self::BelongsTo(CardinalityKind::Optional), entity))
        } else {
            Err(syn::Error::new_spanned(ty, INVALID_BELONGS_TO_TARGET))
        }
    }
}

fn single_type_argument(segment: &PathSegment) -> Option<&Type> {
    let PathArguments::AngleBracketed(args) = &segment.arguments else {
        return None;
    };

    match args.args.first() {
        Some(GenericArgument::Type(ty)) if args.args.len() == 1 => Some(ty),
        _ => None,
    }
}

fn entity_path(ty: &Type) -> Option<&TypePath> {
    let Type::Path(target) = ty else {
        return None;
    };

    last_path_segment(target)
        .is_ok_and(|segment| segment.ident == "Entity")
        .then_some(target)
}

fn last_path_segment(type_path: &TypePath) -> syn::Result<&syn::PathSegment> {
    type_path
        .path
        .segments
        .last()
        .ok_or_else(|| syn::Error::new_spanned(type_path, "expected path type"))
}

pub(super) fn is_self_entity(entity: &TypePath) -> bool {
    entity.path.segments.len() == 1
        && last_path_segment(entity).is_ok_and(|segment| segment.ident == "Entity")
}

define_attrs! {
    enum DeclaredKind {
        #[attr(belongs_to)]
        BelongsTo,
        #[attr(has_one)]
        HasOne,
        #[attr(has_many)]
        HasMany,
    }
}

pub(super) struct Relation<K> {
    pub(super) name: RelationName,
    pub(super) declared: bool,
    pub(super) path: RelationPath,
    pub(super) definition: Option<Definition<K>>,
}

pub(super) enum RelationPath {
    Direct,
    SelfRef {
        reverse: Option<LitStr>,
    },
    Via {
        junction: Junction,
        reverse: bool,
    },
    SelfVia {
        module: Ident,
        reverse: bool,
        endpoints: Option<(Ident, Ident)>,
    },
}

impl RelationPath {
    fn self_via(
        module: Ident,
        reverse: bool,
        endpoints: Option<(LitStr, LitStr)>,
    ) -> syn::Result<Self> {
        let endpoints = if !reverse && let Some((from, to)) = endpoints {
            Some((
                parse_attr_value("from", &from)?,
                parse_attr_value("to", &to)?,
            ))
        } else {
            None
        };

        Ok(Self::SelfVia {
            module,
            reverse,
            endpoints,
        })
    }
}

pub(super) enum Definition<K> {
    BelongsTo {
        key: K,
        on_update: Option<LitStr>,
        on_delete: Option<LitStr>,
        skip_fk: bool,
    },
    HasOne {
        via_rel: Option<LitStr>,
    },
    HasMany {
        via_rel: Option<LitStr>,
    },
    SelfReverse(LitStr),
}

impl<K> Definition<K> {
    fn self_reverse(name: LitStr, via_rel: Option<LitStr>) -> syn::Result<Self> {
        if let Some(via_rel) = via_rel {
            return Err(syn::Error::new_spanned(
                via_rel,
                "`via_rel` conflicts with `relation_reverse` on a self-referencing HasMany field",
            ));
        }

        Ok(Self::SelfReverse(name))
    }
}

pub(super) struct RelationName {
    pub(super) load_name: String,
    pub(super) explicit: bool,
    span: Span,
}

impl RelationName {
    fn new(entity: &TypePath, explicit: Option<&LitStr>) -> Self {
        if let Some(name) = explicit {
            Self {
                load_name: name.value(),
                span: name.span(),
                explicit: true,
            }
        } else {
            let module = entity.path.segments.iter().rev().nth(1);
            Self {
                load_name: module.map_or_else(
                    || "Entity".to_owned(),
                    |segment| segment.ident.to_string().to_upper_camel_case(),
                ),
                span: module.map_or_else(|| entity.span(), |segment| segment.ident.span()),
                explicit: false,
            }
        }
    }

    pub(super) fn generated_variant(&self) -> syn::Result<Ident> {
        if self.explicit {
            self.parse_variant(&self.load_name.to_upper_camel_case())
        } else {
            self.parse_variant(&self.load_name)
        }
    }

    pub(super) fn local_variant(&self) -> syn::Result<Option<Ident>> {
        self.explicit
            .then(|| self.parse_variant(&self.load_name))
            .transpose()
    }

    fn parse_variant(&self, name: &str) -> syn::Result<Ident> {
        parse_ident(name, self.span).map_err(|err| {
            syn::Error::new(self.span, format!("invalid `relation_enum` value: {err}"))
        })
    }
}

pub(super) struct EntityModule<'a>(pub(super) &'a TypePath);

impl ToTokens for EntityModule<'_> {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        let entity = self.0;
        if entity.qself.is_some() {
            let mut module = entity.clone();
            module.path.segments.pop();
            module.to_tokens(tokens);
            return;
        }

        let leading_colon = &entity.path.leading_colon;
        let segments = &entity.path.segments;
        let module = segments.iter().take(segments.len() - 1);
        tokens.extend(quote!(#leading_colon #(#module::)*));
    }
}

pub(super) fn combine_results<A, B>(
    first: syn::Result<A>,
    second: syn::Result<B>,
) -> syn::Result<(A, B)> {
    match (first, second) {
        (Ok(a), Ok(b)) => Ok((a, b)),
        (Err(mut error), Err(other)) => {
            error.combine(other);
            Err(error)
        }
        (Err(error), _) | (_, Err(error)) => Err(error),
    }
}

#[test]
fn relation_kind_rejects_a_value_without_setting_the_kind() {
    use super::attributes::ParseAttr;

    let attr: syn::Attribute = syn::parse_quote!(#[sea_orm(has_one = "user::Entity")]);
    let mut kind = None::<DeclaredKind>;

    let result = attr.parse_nested_meta(|meta| kind.parse_attr(meta));

    assert!(result.is_err());
    assert!(kind.is_none());
}
