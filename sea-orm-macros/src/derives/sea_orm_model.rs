mod attributes;

use super::relation_field::{CompoundKind, RelationField};
use attributes::{ModelAttr, ModelDerive, ModelItemAttrs};
use proc_macro2::TokenStream;
use quote::{ToTokens, format_ident, quote};
use syn::{Field, Fields, Ident, ItemStruct, Visibility};

enum ModelField<'a> {
    Column(&'a Field),
    Relation(RelationField<'a>),
}

impl<'a> TryFrom<&'a Field> for ModelField<'a> {
    type Error = syn::Error;

    fn try_from(field: &'a Field) -> syn::Result<Self> {
        Ok(match RelationField::parse(field)? {
            Some(relation) => Self::Relation(relation),
            None => Self::Column(field),
        })
    }
}

impl ToTokens for ModelField<'_> {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        match self {
            Self::Column(field) => field.to_tokens(tokens),
            Self::Relation(compound) => {
                let field = compound.original;
                let attrs = &field.attrs;
                let vis = &field.vis;
                let ident = &field.ident;
                let entity = compound.type_argument();
                let ty = match compound.kind {
                    CompoundKind::BelongsTo(_) => quote!(BelongsTo<#entity>),
                    CompoundKind::HasOne => quote!(HasOne<#entity>),
                    CompoundKind::HasMany => quote!(HasMany<#entity>),
                };
                tokens.extend(quote!(#(#attrs)* #vis #ident: #ty));
            }
        }
    }
}

struct ModelInput<'a> {
    ident: &'a Ident,
    vis: &'a Visibility,
    attrs: ModelItemAttrs<'a>,
    fields: Vec<ModelField<'a>>,
}

impl<'a> TryFrom<&'a ItemStruct> for ModelInput<'a> {
    type Error = syn::Error;

    fn try_from(input: &'a ItemStruct) -> syn::Result<Self> {
        let Fields::Named(fields) = &input.fields else {
            return Err(syn::Error::new_spanned(
                &input.ident,
                "expected a struct with named fields",
            ));
        };

        Ok(Self {
            ident: &input.ident,
            vis: &input.vis,
            attrs: ModelItemAttrs::try_from(input.attrs.as_slice())?,
            fields: fields
                .named
                .iter()
                .map(ModelField::try_from)
                .collect::<syn::Result<_>>()?,
        })
    }
}

struct Model<'a>(&'a ModelInput<'a>);

impl ToTokens for Model<'_> {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        let ModelInput {
            ident,
            vis,
            attrs,
            fields,
        } = self.0;
        for group in &attrs.groups {
            match group {
                ModelAttr::Shared(original) | ModelAttr::Derive { original, .. } => {
                    original.to_tokens(tokens);
                }
                ModelAttr::SeaOrm {
                    model_attrs,
                    shared,
                } => {
                    tokens.extend(quote!(#(#[#model_attrs])*));
                    if !shared.is_empty() {
                        tokens.extend(quote!(#[sea_orm(#(#shared),*)]));
                    }
                }
            }
        }

        if attrs.arrow_schema {
            tokens.extend(quote!(#[derive(DeriveArrowSchema)]));
        }

        let columns = fields.iter().filter_map(|field| match field {
            ModelField::Column(column) => Some(column),
            ModelField::Relation(_) => None,
        });
        tokens.extend(quote! {
            #[sea_orm(model_ex)]
            #vis struct #ident {
                #(#columns),*
            }
        });
    }
}

struct ModelEx<'a> {
    input: &'a ModelInput<'a>,
    compact: bool,
}

impl ToTokens for ModelEx<'_> {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        let ModelInput {
            ident,
            vis,
            attrs,
            fields,
        } = self.input;
        for group in &attrs.groups {
            match group {
                ModelAttr::Shared(original) => original.to_tokens(tokens),
                ModelAttr::Derive { derives, .. } => {
                    let derives = derives.iter().filter_map(|derive| match derive {
                        // Nested relations may contain non-`Eq` fields, so `Eq` cannot be forwarded safely.
                        ModelDerive::Eq => None,
                        ModelDerive::EntityModel => {
                            Some(quote!(DeriveModelEx, DeriveActiveModelEx))
                        }
                        ModelDerive::Other(path) => Some(quote!(#path)),
                    });
                    tokens.extend(quote!(#[derive(#(#derives),*)]));
                }
                ModelAttr::SeaOrm { shared, .. } => {
                    if !shared.is_empty() {
                        tokens.extend(quote!(#[sea_orm(#(#shared),*)]));
                    }
                }
            }
        }

        let ident = format_ident!("{ident}Ex");
        let model_ex_attrs = &attrs.model_ex_attrs;
        let compact_model = self.compact.then(|| quote!(#[sea_orm(compact_model)]));
        tokens.extend(quote! {
            #(#[#model_ex_attrs])*
            #compact_model
            #[allow(
                clippy::derive_partial_eq_without_eq,
                reason = "Nested relations may contain non-`Eq` fields, so `ModelEx` does not inherit `Eq`"
            )]
            #vis struct #ident {
                #(#fields),*
            }
        });
    }
}

pub(crate) fn expand_sea_orm_model(input: &ItemStruct, compact: bool) -> syn::Result<TokenStream> {
    let input = ModelInput::try_from(input)?;
    let model = Model(&input);
    let model_ex = ModelEx {
        input: &input,
        compact,
    };
    Ok(quote!(#model #model_ex))
}

#[test]
fn preserves_attribute_groups_and_appends_model_ex_attributes() {
    let input = syn::parse_quote! {
        #[derive(Eq, DeriveEntityModel, other::Eq)]
        #[sea_orm(
            table_name = "cake",
            model_attrs(derive(Clone)),
            model_ex_attrs(derive(Eq)),
            table_iden,
            model_attrs(serde(rename_all = "camelCase"))
        )]
        #[doc = "shared"]
        #[sea_orm(model_attrs(), model_ex_attrs(serde(rename_all = "snake_case")), arrow_schema)]
        #[sea_orm(another::option(nested(a, b)), model_attrs(derive(PartialEq)))]
        struct Model {}
    };
    let output: syn::File = syn::parse2(expand_sea_orm_model(&input, false).unwrap()).unwrap();
    let [syn::Item::Struct(model), syn::Item::Struct(model_ex)] = output.items.as_slice() else {
        panic!("expected Model and ModelEx");
    };

    let expected: Vec<syn::Attribute> = syn::parse_quote! {
        #[derive(Eq, DeriveEntityModel, other::Eq)]
        #[derive(Clone)]
        #[serde(rename_all = "camelCase")]
        #[sea_orm(table_name = "cake", table_iden)]
        #[doc = "shared"]
        #[derive(PartialEq)]
        #[sea_orm(another::option(nested(a, b)))]
        #[derive(DeriveArrowSchema)]
        #[sea_orm(model_ex)]
    };
    assert_eq!(model.attrs, expected);

    let expected_ex: Vec<syn::Attribute> = syn::parse_quote! {
        #[derive(DeriveModelEx, DeriveActiveModelEx, other::Eq)]
        #[sea_orm(table_name = "cake", table_iden)]
        #[doc = "shared"]
        #[sea_orm(another::option(nested(a, b)))]
        #[derive(Eq)]
        #[serde(rename_all = "snake_case")]
    };
    let (allow, forwarded) = model_ex.attrs.split_last().unwrap();
    assert!(allow.path().is_ident("allow"));
    assert_eq!(forwarded, expected_ex);
}

#[test]
fn rejects_duplicate_arrow_schema_across_attributes() {
    let input = syn::parse_quote! {
        #[sea_orm(arrow_schema)]
        #[sea_orm(arrow_schema)]
        struct Model {}
    };
    assert!(expand_sea_orm_model(&input, false).is_err());
}

#[test]
fn compact_model_normalizes_relations_only_in_model_ex() {
    let input = syn::parse_quote! {
        pub struct Model {
            pub id: i32,
            #[sea_orm(belongs_to)]
            pub parent: sea_orm::BelongsTo<std::option::Option<parent::Entity>>,
        }
    };

    let output: syn::File = syn::parse2(expand_sea_orm_model(&input, true).unwrap()).unwrap();
    let [syn::Item::Struct(model), syn::Item::Struct(model_ex)] = output.items.as_slice() else {
        panic!("expected Model and ModelEx");
    };

    let expected: ItemStruct = syn::parse_quote! {
        #[sea_orm(model_ex)]
        pub struct Model {
            pub id: i32
        }
    };
    assert_eq!(model, &expected);

    let expected_fields: syn::FieldsNamed = syn::parse_quote! {
        {
            pub id: i32,
            #[sea_orm(belongs_to)]
            pub parent: BelongsTo<Option<parent::Entity>>
        }
    };
    assert_eq!(model_ex.fields, Fields::Named(expected_fields));
    assert_eq!(
        model_ex.attrs[0],
        syn::parse_quote!(#[sea_orm(compact_model)])
    );
}
