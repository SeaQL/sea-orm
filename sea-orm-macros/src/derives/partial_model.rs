use std::borrow::Cow;

use heck::ToUpperCamelCase;
use proc_macro2::{Span, TokenStream};
use quote::{ToTokens, quote, quote_spanned};
use syn::{
    Attribute, DeriveInput, Expr, Field, Ident, LitStr, Meta, Token, Type, ext::IdentExt,
    meta::ParseNestedMeta, spanned::Spanned,
};

use super::attributes::{parse_attr_value, parse_attrs, parse_optional_attr, require_lit_str};
use super::from_query_result::{
    self, DeriveFromQueryResult, FromQueryResultField, check_nested_prefixes, parse_nested_prefix,
};
use super::into_active_model::{ActiveModelType, DeriveIntoActiveModel, IntoActiveModelField};
use super::util::parse_ident;

struct PartialModelAttrs {
    entity: Option<Type>,
    model_alias: Option<String>,
    from_query_result: bool,
    into_active_model: bool,
}

impl TryFrom<&[Attribute]> for PartialModelAttrs {
    type Error = syn::Error;

    fn try_from(attrs: &[Attribute]) -> syn::Result<Self> {
        parse_attrs! { sea_orm, attrs =>
            entity: Option<LitStr>,
            alias: Option<LitStr>,
            #[attr(parse = parse_from_query_result)]
            from_query_result: Option<bool>,
            into_active_model: bool,
            ..
        }

        Ok(Self {
            entity: parse_optional_attr("entity", entity.as_ref())?,
            model_alias: alias.as_ref().map(LitStr::value),
            from_query_result: from_query_result.unwrap_or(true),
            into_active_model,
        })
    }
}

fn parse_from_query_result(value: &mut Option<bool>, meta: ParseNestedMeta<'_>) -> syn::Result<()> {
    if value.is_some() {
        return Err(meta.error("duplicate `from_query_result` attribute"));
    }

    *value = Some(if meta.input.peek(Token![=]) {
        let lit = meta.value()?.parse::<LitStr>()?;
        lit.parse::<syn::LitBool>()?.value
    } else {
        true
    });
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
enum ColumnAs<'a> {
    Col(Ident),
    /// from an expr
    Expr(Expr),
    /// nesting another struct
    Nested {
        field: &'a Field,
        alias: Option<String>,
        prefix: Option<String>,
    },
    Skip,
}

struct PartialModelField<'a> {
    ident: &'a Ident,
    column_as: ColumnAs<'a>,
}

impl<'a> TryFrom<&'a Field> for PartialModelField<'a> {
    type Error = syn::Error;

    fn try_from(field: &'a Field) -> syn::Result<Self> {
        let ident = field.ident.as_ref().expect("named fields have identifiers");
        parse_attrs! { sea_orm, &field.attrs =>
            alias: Option<LitStr>,
            #[attr(one_of(from_col, from_expr, nested, skip))]
            mapping: Option<Meta>,
            ..
        }

        let column_as = match mapping {
            None => {
                let name = ident.unraw().to_string().to_upper_camel_case();
                ColumnAs::Col(parse_ident(&name, ident.span())?)
            }
            Some(meta) if meta.path().is_ident("nested") => ColumnAs::Nested {
                field,
                alias: alias.as_ref().map(LitStr::value),
                prefix: parse_nested_prefix(&meta)?,
            },
            Some(meta) if meta.path().is_ident("skip") => {
                meta.require_path_only()?;
                ColumnAs::Skip
            }
            Some(meta) => {
                let lit = require_lit_str(&meta)?;
                if meta.path().is_ident("from_col") {
                    let name = lit.value().to_upper_camel_case();
                    ColumnAs::Col(parse_ident(&name, lit.span())?)
                } else {
                    ColumnAs::Expr(parse_attr_value("from_expr", lit)?)
                }
            }
        };

        Ok(Self { ident, column_as })
    }
}

impl<'a> From<&'a PartialModelField<'_>> for FromQueryResultField<'a> {
    fn from(field: &'a PartialModelField<'_>) -> Self {
        let kind = match &field.column_as {
            ColumnAs::Nested { prefix, .. } => from_query_result::FieldKind::Nested {
                prefix: Some(nested_prefix(field.ident, prefix.as_deref())),
            },
            ColumnAs::Skip => from_query_result::FieldKind::Skip,
            ColumnAs::Col(_) | ColumnAs::Expr(_) => {
                from_query_result::FieldKind::Column { alias: None }
            }
        };
        Self {
            ident: field.ident,
            kind,
        }
    }
}

fn nested_prefix<'a>(field: &Ident, prefix: Option<&'a str>) -> Cow<'a, str> {
    match prefix {
        Some(prefix) => Cow::Borrowed(prefix),
        None => Cow::Owned(format!("{}_", field.unraw())),
    }
}

pub(crate) struct DerivePartialModel<'a> {
    ident: &'a Ident,
    attrs: PartialModelAttrs,
    fields: Vec<PartialModelField<'a>>,
}

impl DerivePartialModel<'_> {
    fn requires_entity(&self) -> bool {
        self.attrs.into_active_model
            || self
                .fields
                .iter()
                .any(|field| matches!(field.column_as, ColumnAs::Col(_) | ColumnAs::Skip))
    }

    fn select_column(&self, field: &PartialModelField<'_>) -> TokenStream {
        let span = Span::mixed_site();
        let alias_arg = |alias: Option<&str>| match alias {
            Some(alias) => quote! { Some(#alias) },
            None => quote! { None },
        };

        match &field.column_as {
            ColumnAs::Col(variant_name) => {
                let field = field.ident.unraw().to_string();
                let entity = self
                    .attrs
                    .entity
                    .as_ref()
                    .expect("column selection requires an entity");

                // variant of the entity column
                let column = quote! {
                    <#entity as sea_orm::EntityTrait>::Column::#variant_name
                };

                let model_alias = alias_arg(self.attrs.model_alias.as_deref());
                quote_spanned! {span=>
                    let select = {
                        let col_alias = pre.map_or(#field.to_string(), |pre| format!("{}{}", pre, #field));
                        if let Some(alias) = nested_alias.or(#model_alias) {
                            let alias = sea_orm::sea_query::SeaRc::new(alias);
                            let col_expr = sea_orm::sea_query::Expr::col((alias, #column));
                            // We cast enum as text in select_as if the backend is postgres
                            let casted = sea_orm::ColumnTrait::select_as(&#column, col_expr);
                            sea_orm::QuerySelect::column_as(select, casted, col_alias)
                        } else {
                            sea_orm::QuerySelect::column_as(select, #column, col_alias)
                        }
                    };
                }
            }
            ColumnAs::Expr(expr) => {
                let field = field.ident.unraw().to_string();
                quote_spanned! {span=>
                    let select = if let Some(prefix) = pre {
                        let ident = format!("{}{}", prefix, #field);
                        sea_orm::QuerySelect::column_as(select, #expr, ident)
                    } else {
                        sea_orm::QuerySelect::column_as(select, #expr, #field)
                    };
                }
            }
            ColumnAs::Nested {
                field: nested,
                alias,
                prefix,
            } => {
                let ty = &nested.ty;
                let alias = alias_arg(alias.as_deref());
                let prefix = nested_prefix(field.ident, prefix.as_deref());
                quote_spanned! {span=>
                    let prefix = format!("{}{}", pre.unwrap_or_default(), #prefix);
                    let select = <#ty as sea_orm::PartialModelTrait>::select_cols_nested(
                        select, Some(&prefix), #alias
                    );
                }
            }
            ColumnAs::Skip => TokenStream::new(),
        }
    }
}

impl<'a> TryFrom<&'a DeriveInput> for DerivePartialModel<'a> {
    type Error = syn::Error;

    fn try_from(input: &'a DeriveInput) -> syn::Result<Self> {
        if !input.generics.params.is_empty() {
            return Err(syn::Error::new(
                input.generics.params.span(),
                "you can only derive `DerivePartialModel` on concrete struct",
            ));
        }

        let syn::Data::Struct(syn::DataStruct {
            fields: syn::Fields::Named(syn::FieldsNamed { named, .. }),
            ..
        }) = &input.data
        else {
            return Err(syn::Error::new(
                input.ident.span(),
                "you can only derive `DerivePartialModel` on named struct",
            ));
        };

        let attrs = PartialModelAttrs::try_from(input.attrs.as_slice())?;
        let fields = named
            .iter()
            .map(PartialModelField::try_from)
            .collect::<syn::Result<Vec<_>>>()?;
        let model = Self {
            ident: &input.ident,
            attrs,
            fields,
        };

        if model.attrs.entity.is_none() && model.requires_entity() {
            return Err(syn::Error::new(
                input.ident.span(),
                "you need specific which entity you are using",
            ));
        }

        check_nested_prefixes(
            model
                .fields
                .iter()
                .filter_map(|parsed| match &parsed.column_as {
                    ColumnAs::Nested {
                        field,
                        prefix: Some(prefix),
                        ..
                    } => Some((*field, prefix.as_str())),
                    _ => None,
                }),
        )?;

        Ok(model)
    }
}

impl ToTokens for DerivePartialModel<'_> {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        let Self {
            ident,
            attrs,
            fields,
        } = self;
        let span = Span::mixed_site();
        let columns = fields.iter().map(|field| self.select_column(field));

        tokens.extend(quote_spanned! {span=>
            #[automatically_derived]
            impl sea_orm::PartialModelTrait for #ident {
                fn select_cols_nested<S: sea_orm::QuerySelect>(
                    select: S,
                    pre: Option<&str>,
                    nested_alias: Option<&'static str>,
                ) -> S {
                    #(#columns)*
                    select
                }
            }
        });

        if attrs.from_query_result {
            DeriveFromQueryResult {
                ident,
                generics: &Default::default(),
                fields: fields.iter().map(FromQueryResultField::from).collect(),
            }
            .to_tokens(tokens);
        }

        if attrs.into_active_model {
            let entity = attrs
                .entity
                .as_ref()
                .expect("into_active_model requires an entity");
            DeriveIntoActiveModel {
                ident,
                active_model: Some(ActiveModelType::FromEntity(entity)),
                fields: fields
                    .iter()
                    .filter_map(|field| match field.column_as {
                        ColumnAs::Col(_) | ColumnAs::Expr(_) => Some(IntoActiveModelField {
                            source: field.ident,
                            target: None,
                            default: None,
                        }),
                        ColumnAs::Nested { .. } | ColumnAs::Skip => None,
                    })
                    .collect(),
                set_fields: Vec::new(),
                exhaustive: false,
            }
            .to_tokens(tokens);
        }
    }
}

#[cfg(test)]
mod test {
    use super::{ColumnAs, DerivePartialModel, PartialModelField};
    use syn::{DeriveInput, Field, parse_quote};

    #[test]
    fn duplicate_or_conflicting_field_mappings_are_rejected() {
        let fields: &[Field] = &[
            parse_quote!(#[sea_orm(from_col = "a")] #[sea_orm(from_col = "b")] name: String),
            parse_quote!(#[sea_orm(nested, alias = "a", alias = "b")] person: Person),
            parse_quote!(#[sea_orm(skip, skip)] name: String),
            parse_quote!(#[sea_orm(skip, from_col = "first")] name: String),
            parse_quote!(#[sea_orm(from_expr = "1", skip)] count: i32),
            parse_quote!(#[sea_orm(nested)] #[sea_orm(skip)] person: Person),
        ];
        for field in fields {
            assert!(PartialModelField::try_from(field).is_err(), "{field:?}");
        }
    }

    #[test]
    fn invalid_mappings_cannot_fall_back_to_the_field_name() {
        let fields: &[Field] = &[
            parse_quote!(#[sea_orm(from_col = "")] name: String),
            parse_quote!(#[sea_orm(skip, from_col =)] name: String),
        ];
        for field in fields {
            assert!(PartialModelField::try_from(field).is_err(), "{field:?}");
        }
    }

    #[test]
    fn duplicate_model_attributes_are_rejected() {
        let inputs: &[DeriveInput] = &[
            parse_quote!(
                #[sea_orm(entity = "A", entity = "B")]
                struct Row {}
            ),
            parse_quote!(
                #[sea_orm(alias = "a")]
                #[sea_orm(alias = "b")]
                struct Row {}
            ),
            parse_quote!(
                #[sea_orm(from_query_result = "false", from_query_result)]
                struct Row {}
            ),
            parse_quote! {
                #[sea_orm(entity = "A", into_active_model, into_active_model)]
                struct Row {}
            },
        ];
        for input in inputs {
            assert!(DerivePartialModel::try_from(input).is_err(), "{input:?}");
        }
    }

    #[test]
    fn nested_alias_is_independent_of_attribute_order() {
        let before: Field = parse_quote! {
            #[sea_orm(alias = "manager", nested(prefix = ""))]
            manager: Person
        };
        let after: Field = parse_quote! {
            #[sea_orm(nested)]
            #[sea_orm(alias = "manager")]
            manager: Person
        };
        for field in [&before, &after] {
            let parsed = PartialModelField::try_from(field).unwrap();
            assert_eq!(
                parsed.column_as,
                ColumnAs::Nested {
                    field,
                    alias: Some("manager".to_string()),
                    prefix: None,
                }
            );
        }
    }

    #[test]
    fn from_query_result_can_be_disabled() {
        let input: DeriveInput = parse_quote! {
            #[sea_orm(entity = "MyEntity", from_query_result = "false")]
            struct PartialModel {
                id: i32,
            }
        };
        let model = DerivePartialModel::try_from(&input).unwrap();
        assert!(!model.attrs.from_query_result);
    }

    #[test]
    fn nested_fields_keep_their_explicit_prefixes_without_aliases() {
        let input: DeriveInput = parse_quote! {
            struct PartialModel {
                #[sea_orm(nested(prefix = "mgr_"))]
                manager: Person,
                #[sea_orm(nested(prefix = "csh_"))]
                cashier: Person,
            }
        };
        let model = DerivePartialModel::try_from(&input).unwrap();
        assert_eq!(model.fields.len(), 2);
        for (field, expected) in model.fields.iter().zip(["mgr_", "csh_"]) {
            assert!(matches!(
                &field.column_as,
                ColumnAs::Nested { alias: None, prefix: Some(prefix), .. } if prefix == expected
            ));
        }
    }

    #[test]
    fn test_duplicate_prefix_error() {
        let input: DeriveInput = parse_quote! {
            struct PartialModel {
                #[sea_orm(nested(prefix = "x_"))]
                manager: Person,
                #[sea_orm(nested(prefix = "x_"))]
                cashier: Person,
            }
        };
        assert!(DerivePartialModel::try_from(&input).is_err());
    }

    #[test]
    fn test_duplicate_nested_without_prefix_is_accepted() {
        let input: DeriveInput = parse_quote! {
            struct PartialModel {
                #[sea_orm(nested)]
                manager: Person,
                #[sea_orm(nested)]
                cashier: Person,
            }
        };
        assert!(DerivePartialModel::try_from(&input).is_ok());
    }
}
