use crate::derives::attributes::parse_attr;
use syn::{
    Attribute, Meta, Path, Token,
    meta::ParseNestedMeta,
    parse::{Parse, ParseStream},
    punctuated::Punctuated,
    token::Comma,
};

pub(super) enum ModelDerive {
    Eq,
    EntityModel,
    Other(Path),
}

impl Parse for ModelDerive {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let path = input.parse::<Path>()?;
        if path.is_ident("Eq") {
            Ok(Self::Eq)
        } else if path.is_ident("DeriveEntityModel") {
            Ok(Self::EntityModel)
        } else {
            Ok(Self::Other(path))
        }
    }
}

pub(super) enum ModelAttr<'a> {
    Shared(&'a Attribute),
    Derive {
        original: &'a Attribute,
        derives: Punctuated<ModelDerive, Comma>,
    },
    SeaOrm {
        model_attrs: Vec<Meta>,
        shared: Vec<Meta>,
    },
}

pub(super) struct ModelItemAttrs<'a> {
    pub(super) groups: Vec<ModelAttr<'a>>,
    pub(super) model_ex_attrs: Vec<Meta>,
    pub(super) arrow_schema: bool,
}

impl<'a> TryFrom<&'a [Attribute]> for ModelItemAttrs<'a> {
    type Error = syn::Error;

    fn try_from(attrs: &'a [Attribute]) -> syn::Result<Self> {
        let mut groups = Vec::new();
        let mut model_ex_attrs = Vec::new();
        let mut arrow_schema = false;

        for attr in attrs {
            if attr.path().is_ident("derive") {
                groups.push(ModelAttr::Derive {
                    original: attr,
                    derives: attr.parse_args_with(Punctuated::parse_terminated)?,
                });
                continue;
            }

            if !attr.path().is_ident("sea_orm") {
                groups.push(ModelAttr::Shared(attr));
                continue;
            }

            let mut model_attrs = Vec::new();
            let mut shared = Vec::new();
            parse_attr! { attr =>
                model_attrs <- parse_list,
                model_ex_attrs <- parse_list,
                arrow_schema,
                ..shared
            }?;
            groups.push(ModelAttr::SeaOrm {
                model_attrs,
                shared,
            });
        }

        Ok(Self {
            groups,
            model_ex_attrs,
            arrow_schema,
        })
    }
}

fn parse_list(values: &mut Vec<Meta>, meta: ParseNestedMeta<'_>) -> syn::Result<()> {
    let content;
    syn::parenthesized!(content in meta.input);
    values.extend(content.parse_terminated(Meta::parse, Token![,])?);
    Ok(())
}
