use super::attributes::{AttrError, define_attrs, parse_attr_value, parse_optional_attr};
use proc_macro2::{Ident, Span, TokenStream};
use quote::{ToTokens, quote};
use syn::{Data, DeriveInput, Expr, ExprPath, LitStr, Variant, parse::ParseStream};

define_attrs! { sea_orm =>
    struct RelationAttrs {
        entity: Ident = Entity,
    }
}

enum ViaRelation {
    Module(Expr),
    Entity(Expr),
}

define_attrs! {
    #[error(relation_attr_error)]
    enum RelationKind {
        #[attr(belongs_to, parse = parse_belongs_to)]
        BelongsTo { target: Expr, span: Span },
        #[attr(has_one, parse = parse_has_one)]
        HasOne(Expr),
        #[attr(has_many, parse = parse_has_many)]
        HasMany(Expr),
        HasManyVia { target: ExprPath, via_rel: ViaRelation },
    }
}

impl RelationKind {
    fn with_via_rel(self, via_rel: &LitStr) -> syn::Result<Self> {
        let Self::HasMany(target) = self else {
            return Ok(self);
        };
        let Expr::Path(target) = target else {
            return Err(syn::Error::new_spanned(
                target,
                "with `via_rel`, set `has_many` to an entity path such as \"super::post::Entity\"",
            ));
        };
        let via_rel = parse_attr_value("via_rel", via_rel)?;
        let via_rel = if target
            .path
            .segments
            .last()
            .is_some_and(|segment| segment.ident == "Entity")
        {
            ViaRelation::Module(via_rel)
        } else {
            ViaRelation::Entity(via_rel)
        };
        Ok(Self::HasManyVia { target, via_rel })
    }
}

impl ToTokens for RelationKind {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        tokens.extend(match self {
            Self::BelongsTo { target, .. } => quote!(belongs_to(#target)),
            Self::HasOne(target) => quote!(has_one(#target)),
            Self::HasMany(target) => quote!(has_many(#target)),
            Self::HasManyVia { target, via_rel } => {
                let via = match via_rel {
                    ViaRelation::Entity(expr) => quote!(#target::#expr),
                    ViaRelation::Module(expr) if target.qself.is_some() => {
                        let mut module = target.clone();
                        module.path.segments.pop();
                        quote!(#module #expr)
                    }
                    ViaRelation::Module(expr) => {
                        let leading_colon = &target.path.leading_colon;
                        let segments = &target.path.segments;
                        let module = segments.iter().take(segments.len() - 1);
                        quote!(#leading_colon #(#module::)* #expr)
                    }
                };
                quote!(has_many_via(#target, #via))
            }
        });
    }
}

fn relation_attr_error(key: &Ident, error: AttrError) -> syn::Error {
    let message = match error {
        AttrError::Unknown => format!(
            "unknown relation attribute `{key}`. Use `belongs_to`, `has_one`, or `has_many` to specify the relation"
        ),
        AttrError::Duplicate => format!("duplicate `{key}` attribute. Specify it only once"),
        AttrError::Conflict { previous } => {
            format!("`{key}` conflicts with `{previous}`. Specify only one relation per variant")
        }
    };
    syn::Error::new(key.span(), message)
}

fn parse_target(key: &Ident, input: ParseStream<'_>) -> syn::Result<Expr> {
    let target = input
        .parse::<LitStr>()
        .map_err(|err| syn::Error::new(err.span(), format!("invalid `{key}` target: {err}")))?;
    parse_attr_value(key, &target)
}

fn parse_belongs_to(key: &Ident, input: ParseStream<'_>) -> syn::Result<RelationKind> {
    Ok(RelationKind::BelongsTo {
        target: parse_target(key, input)?,
        span: key.span(),
    })
}

fn parse_has_one(key: &Ident, input: ParseStream<'_>) -> syn::Result<RelationKind> {
    parse_target(key, input).map(RelationKind::HasOne)
}

fn parse_has_many(key: &Ident, input: ParseStream<'_>) -> syn::Result<RelationKind> {
    parse_target(key, input).map(RelationKind::HasMany)
}

define_attrs! { sea_orm =>
    struct RelationVariantAttrs {
        #[flatten]
        kind: Option<RelationKind>,
        via_rel: Option<LitStr>,
        from: Option<LitStr>,
        to: Option<LitStr>,
        on_update: Option<LitStr>,
        on_delete: Option<LitStr>,
        on_condition: Option<LitStr>,
        fk_name: Option<LitStr>,
        skip_fk: bool,
        condition_type: Option<LitStr>,
    }
}

struct RelationVariant<'a> {
    ident: &'a Ident,
    kind: RelationKind,
    from: Option<Expr>,
    to: Option<Expr>,
    on_update: Option<Ident>,
    on_delete: Option<Ident>,
    on_condition: Option<Expr>,
    fk_name: Option<LitStr>,
    skip_fk: bool,
    condition_type: Option<Ident>,
}

impl<'a> TryFrom<&'a Variant> for RelationVariant<'a> {
    type Error = syn::Error;

    fn try_from(variant: &'a Variant) -> syn::Result<Self> {
        let ident = &variant.ident;
        let attrs = RelationVariantAttrs::try_from(variant.attrs.as_slice())?;
        let Some(kind) = attrs.kind else {
            return Err(syn::Error::new(
                ident.span(),
                "specify `belongs_to`, `has_one`, or `has_many` in `#[sea_orm(...)]` on this variant",
            ));
        };

        if let RelationKind::BelongsTo { span, .. } = &kind {
            let missing = |columns: &str| {
                syn::Error::new(
                    *span,
                    format!(
                        "`belongs_to` requires {columns}. Specify the source column in `from` and the target column in `to`"
                    ),
                )
            };
            match (&attrs.from, &attrs.to) {
                (None, None) => return Err(missing("`from` and `to`")),
                (None, _) => return Err(missing("`from`")),
                (_, None) => return Err(missing("`to`")),
                _ => {}
            }
        }

        let kind = if let Some(via_rel) = &attrs.via_rel {
            kind.with_via_rel(via_rel)?
        } else {
            kind
        };

        let condition_type = if let Some(lit) = attrs.condition_type {
            let value = lit.value();
            let name = if value.eq_ignore_ascii_case("all") {
                "All"
            } else if value.eq_ignore_ascii_case("any") {
                "Any"
            } else {
                return Err(syn::Error::new_spanned(
                    lit,
                    "`condition_type` must be \"all\" or \"any\"",
                ));
            };
            Some(Ident::new(name, lit.span()))
        } else {
            None
        };

        Ok(Self {
            ident,
            kind,
            from: parse_optional_attr("from", attrs.from.as_ref())?,
            to: parse_optional_attr("to", attrs.to.as_ref())?,
            on_update: parse_optional_attr("on_update", attrs.on_update.as_ref())?,
            on_delete: parse_optional_attr("on_delete", attrs.on_delete.as_ref())?,
            on_condition: parse_optional_attr("on_condition", attrs.on_condition.as_ref())?,
            fk_name: attrs.fk_name,
            skip_fk: attrs.skip_fk,
            condition_type,
        })
    }
}

impl ToTokens for RelationVariant<'_> {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        let relation = &self.kind;
        let from = self.from.iter();
        let to = self.to.iter();
        let on_update = self.on_update.iter();
        let on_delete = self.on_delete.iter();
        let on_condition = self.on_condition.iter();
        let fk_name = self.fk_name.iter();
        let skip_fk = self.skip_fk.then(|| quote!(.skip_fk()));
        let condition_type = self.condition_type.iter();

        tokens.extend(quote! {
            #relation
                #(.from(#from))*
                #(.to(#to))*
                #(.on_update(sea_orm::prelude::ForeignKeyAction::#on_update))*
                #(.on_delete(sea_orm::prelude::ForeignKeyAction::#on_delete))*
                #(.on_condition(|_, _| sea_orm::sea_query::IntoCondition::into_condition(#on_condition)))*
                #(.fk_name(#fk_name))*
                #skip_fk
                #(.condition_type(sea_orm::sea_query::ConditionType::#condition_type))*
                .into()
        });
    }
}

pub(crate) struct DeriveRelation<'a> {
    ident: &'a Ident,
    entity: Ident,
    variants: Vec<RelationVariant<'a>>,
}

impl<'a> TryFrom<&'a DeriveInput> for DeriveRelation<'a> {
    type Error = syn::Error;

    fn try_from(input: &'a DeriveInput) -> syn::Result<Self> {
        let Data::Enum(data) = &input.data else {
            return Err(syn::Error::new(
                input.ident.span(),
                "`DeriveRelation` requires an enum with one variant per relation",
            ));
        };
        let attrs = RelationAttrs::try_from(input.attrs.as_slice())?;
        let variants = data
            .variants
            .iter()
            .map(RelationVariant::try_from)
            .collect::<syn::Result<_>>()?;
        Ok(Self {
            ident: &input.ident,
            entity: attrs.entity,
            variants,
        })
    }
}

impl ToTokens for DeriveRelation<'_> {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        let Self {
            ident,
            entity,
            variants,
        } = self;
        let no_relation_def_msg = format!("No RelationDef for {ident}");
        let arms = variants.iter().map(|variant| {
            let name = variant.ident;
            quote!(Self::#name => #entity::#variant,)
        });

        tokens.extend(quote! {
            #[automatically_derived]
            impl sea_orm::entity::RelationTrait for #ident {
                fn def(&self) -> sea_orm::entity::RelationDef {
                    match self {
                        #(#arms)*
                        _ => panic!(#no_relation_def_msg)
                    }
                }
            }
        });
    }
}

#[test]
fn via_rel_replaces_only_a_trailing_entity_ident() {
    for (target, expected) in [
        (
            "::store::post::Entity",
            quote!(has_many_via(
                ::store::post::Entity,
                ::store::post::Relation::Author
            )),
        ),
        (
            "<T as Trait>::Entity",
            quote!(has_many_via(
                <T as Trait>::Entity,
                <T as Trait>::Relation::Author
            )),
        ),
        (
            "::store::Post",
            quote!(has_many_via(::store::Post, ::store::Post::Relation::Author)),
        ),
    ] {
        let variant: Variant = syn::parse_quote! {
            #[sea_orm(has_many = #target, via_rel = "Relation::Author")]
            Post
        };
        let relation = RelationVariant::try_from(&variant).unwrap();
        let actual: Expr = syn::parse2(relation.kind.to_token_stream()).unwrap();
        assert_eq!(actual, syn::parse2::<Expr>(expected).unwrap());
    }
}
