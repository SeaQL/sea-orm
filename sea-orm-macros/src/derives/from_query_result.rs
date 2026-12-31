use std::borrow::Cow;
use std::collections::HashMap;

use super::attributes::{parse_attrs, require_lit_str};
use proc_macro2::{Ident, Span, TokenStream};
use quote::{ToTokens, quote_spanned};
use syn::{
    Attribute, Data, DataStruct, DeriveInput, Field, Fields, FieldsNamed, Generics, Meta,
    ext::IdentExt, punctuated::Punctuated, token::Comma,
};

pub(super) enum FieldKind<'a> {
    Column { alias: Option<String> },
    Skip,
    Nested { prefix: Option<Cow<'a, str>> },
}

impl TryFrom<&[Attribute]> for FieldKind<'_> {
    type Error = syn::Error;

    fn try_from(attrs: &[Attribute]) -> syn::Result<Self> {
        parse_attrs! { sea_orm, attrs =>
            #[attr(one_of(alias, from_alias, nested, skip))]
            mapping: Option<Meta>,
            ..
        }

        match mapping {
            None => Ok(Self::Column { alias: None }),
            Some(meta) if meta.path().is_ident("nested") => Ok(Self::Nested {
                prefix: parse_nested_prefix(&meta)?.map(Cow::Owned),
            }),
            Some(meta) if meta.path().is_ident("skip") => {
                meta.require_path_only()?;
                Ok(Self::Skip)
            }
            Some(meta) => Ok(Self::Column {
                alias: Some(require_lit_str(&meta)?.value()),
            }),
        }
    }
}

pub(super) struct FromQueryResultField<'a> {
    pub kind: FieldKind<'a>,
    pub ident: &'a Ident,
}

impl<'a> TryFrom<&'a Field> for FromQueryResultField<'a> {
    type Error = syn::Error;

    fn try_from(field: &'a Field) -> syn::Result<Self> {
        Ok(Self {
            ident: field.ident.as_ref().expect("named fields have identifiers"),
            kind: FieldKind::try_from(field.attrs.as_slice())?,
        })
    }
}

impl FromQueryResultField<'_> {
    /// Generates a field binding that propagates database errors immediately and defers null errors.
    ///
    /// When a nested model is optional, `Option<T>` treats `TryGetError::Null` as a missing model.
    /// Returning on the first null would hide a decoding error in a later column.
    fn binding(&self) -> TokenStream {
        let Self { ident, kind } = self;
        let span = Span::mixed_site();
        let value = match kind {
            FieldKind::Column { alias } => {
                let name = match alias {
                    Some(alias) => Cow::Borrowed(alias.as_str()),
                    None => Cow::Owned(ident.unraw().to_string()),
                };
                quote_spanned! {span=> row.try_get_nullable(pre, #name) }
            }
            FieldKind::Nested { prefix } => {
                let prefix = match prefix {
                    Some(prefix) => quote_spanned! {span=> &format!("{}{}", pre, #prefix) },
                    None => quote_spanned! {span=> pre },
                };
                quote_spanned! {span=>
                    sea_orm::FromQueryResult::from_query_result_nullable(row, #prefix)
                }
            }
            FieldKind::Skip => {
                return quote_spanned! {span=>
                    let #ident = std::default::Default::default();
                };
            }
        };

        quote_spanned! {span=>
            let #ident = match #value {
                Err(v @ sea_orm::TryGetError::DbErr(_)) => return Err(v),
                v => v,
            };
        }
    }

    /// Generates a field initializer that propagates null errors after all fields have been checked.
    fn initializer(&self) -> TokenStream {
        let Self { ident, kind } = self;
        let span = Span::mixed_site();
        match kind {
            FieldKind::Column { .. } | FieldKind::Nested { .. } => {
                quote_spanned! {span=> #ident: #ident?, }
            }
            FieldKind::Skip => quote_spanned! {span=> #ident, },
        }
    }
}

/// Parses the optional column prefix of a nested field.
///
/// If the prefix is omitted or empty, `FromQueryResult` inherits the parent prefix.
/// In that case, `DerivePartialModel` appends the field name and an underscore to the parent prefix.
pub(super) fn parse_nested_prefix(meta: &Meta) -> syn::Result<Option<String>> {
    if matches!(meta, Meta::Path(path) if path.is_ident("nested")) {
        return Ok(None);
    }

    let args = meta
        .require_list()?
        .parse_args_with(Punctuated::<Meta, Comma>::parse_terminated)?;
    let mut prefix = None;
    for arg in &args {
        let invalid_prefix = || {
            syn::Error::new_spanned(arg, "invalid nested attribute, expected `prefix = \"...\"`")
        };
        if !arg.path().is_ident("prefix") {
            return Err(invalid_prefix());
        }
        let lit = require_lit_str(arg).map_err(|_| invalid_prefix())?;
        if prefix.is_some() {
            return Err(syn::Error::new_spanned(
                arg.path(),
                "duplicate `prefix` argument",
            ));
        }
        prefix = Some(lit.value());
    }
    Ok(prefix.filter(|value| !value.is_empty()))
}

/// Rejects nested fields of the same type that share an explicit column prefix.
pub(super) fn check_nested_prefixes<'a>(
    fields: impl Iterator<Item = (&'a Field, &'a str)>,
) -> syn::Result<()> {
    let mut seen = HashMap::new();
    for (field, prefix) in fields {
        if let Some(first) = seen.insert((&field.ty, prefix), field) {
            let msg =
                format!("multiple nested fields with the same type share prefix \"{prefix}\"");
            let mut err = syn::Error::new_spanned(field, msg);
            err.combine(syn::Error::new_spanned(first, "first defined here"));
            return Err(err);
        }
    }
    Ok(())
}

pub(crate) struct DeriveFromQueryResult<'a> {
    pub(super) ident: &'a Ident,
    pub(super) generics: &'a Generics,
    pub(super) fields: Vec<FromQueryResultField<'a>>,
}

impl<'a> TryFrom<&'a DeriveInput> for DeriveFromQueryResult<'a> {
    type Error = syn::Error;

    fn try_from(input: &'a DeriveInput) -> syn::Result<Self> {
        let Data::Struct(DataStruct {
            fields: Fields::Named(FieldsNamed { named, .. }),
            ..
        }) = &input.data
        else {
            return Err(syn::Error::new(
                input.ident.span(),
                "you can only derive `FromQueryResult` on named struct",
            ));
        };

        let fields = named
            .iter()
            .map(FromQueryResultField::try_from)
            .collect::<syn::Result<Vec<_>>>()?;

        check_nested_prefixes(named.iter().zip(&fields).filter_map(|(field, parsed)| {
            match &parsed.kind {
                FieldKind::Nested {
                    prefix: Some(prefix),
                } => Some((field, prefix.as_ref())),
                _ => None,
            }
        }))?;

        Ok(Self {
            ident: &input.ident,
            generics: &input.generics,
            fields,
        })
    }
}

impl ToTokens for DeriveFromQueryResult<'_> {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        let Self {
            ident,
            generics,
            fields,
        } = self;
        let (impl_generics, ty_generics, where_clause) = generics.split_for_impl();
        let span = Span::mixed_site();
        let bindings = fields.iter().map(FromQueryResultField::binding);
        let initializers = fields.iter().map(FromQueryResultField::initializer);

        tokens.extend(quote_spanned! {span=>
            #[automatically_derived]
            impl #impl_generics sea_orm::FromQueryResult for #ident #ty_generics #where_clause {
                fn from_query_result(
                    row: &sea_orm::QueryResult,
                    pre: &str,
                ) -> std::result::Result<Self, sea_orm::DbErr> {
                    Ok(Self::from_query_result_nullable(row, pre)?)
                }

                fn from_query_result_nullable(
                    row: &sea_orm::QueryResult,
                    pre: &str,
                ) -> std::result::Result<Self, sea_orm::TryGetError> {
                    #(#bindings)*

                    Ok(Self {
                        #(#initializers)*
                    })
                }
            }
        });
    }
}

#[cfg(test)]
mod test {
    use super::{FieldKind, parse_nested_prefix};
    use syn::{Attribute, Meta, parse_quote};

    #[test]
    fn a_second_mapping_on_the_same_field_is_rejected() {
        let mappings: [Meta; 5] = [
            parse_quote!(skip),
            parse_quote!(nested),
            parse_quote!(nested(prefix = "child_")),
            parse_quote!(alias = "id"),
            parse_quote!(from_alias = "other_id"),
        ];
        for first in &mappings {
            for second in &mappings {
                let attrs: [Attribute; 2] = [
                    parse_quote!(#[sea_orm(#first)]),
                    parse_quote!(#[sea_orm(#second)]),
                ];
                assert!(
                    FieldKind::try_from(attrs.as_slice()).is_err(),
                    "accepted {first:?} followed by {second:?}"
                );
            }
        }
    }

    #[test]
    fn malformed_field_mappings_are_rejected() {
        let attrs: [Attribute; 4] = [
            parse_quote!(#[sea_orm(alias = )]),
            parse_quote!(#[sea_orm(alias)]),
            parse_quote!(#[sea_orm(from_alias = 1)]),
            parse_quote!(#[sea_orm(skip = false)]),
        ];
        for attr in &attrs {
            assert!(
                FieldKind::try_from(std::slice::from_ref(attr)).is_err(),
                "accepted {attr:?}"
            );
        }
    }

    #[test]
    fn unrelated_attributes_preserve_the_column_alias() {
        let attrs: [Attribute; 2] = [
            parse_quote!(#[sea_orm(alias = "renamed", column_type = "Integer")]),
            parse_quote!(#[sea_orm(column_type = "Integer", from_alias = "renamed")]),
        ];
        for attr in &attrs {
            assert!(matches!(
                FieldKind::try_from(std::slice::from_ref(attr)),
                Ok(FieldKind::Column { alias: Some(alias) }) if alias == "renamed"
            ));
        }
    }

    #[test]
    fn repeating_a_prefix_is_rejected_even_if_the_first_is_empty() {
        let attrs: [Meta; 2] = [
            parse_quote!(nested(prefix = "first_", prefix = "second_")),
            parse_quote!(nested(prefix = "", prefix = "second_")),
        ];
        for attr in &attrs {
            assert!(parse_nested_prefix(attr).is_err());
        }
    }
}
