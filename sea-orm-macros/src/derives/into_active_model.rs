use std::collections::HashMap;

use proc_macro2::TokenStream;
use quote::{ToTokens, format_ident, quote};
use syn::{LitStr, Token, ext::IdentExt, meta::ParseNestedMeta};

use super::attributes::{
    ParseAttr, parse_attr_value, parse_attrs, parse_meta, parse_optional_attr,
};

/// An input field's mapping to an ActiveModel field and its optional fallback.
pub(super) struct IntoActiveModelField<'a> {
    pub source: &'a syn::Ident,
    pub target: Option<syn::Ident>,
    pub default: Option<syn::Expr>,
}

impl<'a> IntoActiveModelField<'a> {
    fn parse(field: &'a syn::Field) -> syn::Result<Option<Self>> {
        let mut rename = None::<LitStr>;
        let mut default = None;
        let mut ignored = false;

        for attr in field
            .attrs
            .iter()
            .filter(|attr| attr.path().is_ident("sea_orm"))
        {
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("ignore") || meta.path.is_ident("skip") {
                    if rename.is_some() || default.is_some() {
                        return Err(meta.error("cannot ignore a field with `rename` or `default`"));
                    }
                    return ignored.parse_attr(meta);
                }

                if meta.path.is_ident("rename") {
                    if ignored {
                        return Err(meta.error("cannot rename an ignored field"));
                    }
                    return rename.parse_attr(meta);
                }

                if meta.path.is_ident("default") {
                    if ignored {
                        return Err(meta.error("cannot set a default for an ignored field"));
                    }
                    if default.is_some() {
                        return Err(meta.error("duplicate `default` attribute"));
                    }

                    default = Some(if meta.input.peek(Token![=]) {
                        parse_attr_value("default", &meta.value()?.parse()?)?
                    } else {
                        syn::parse_quote!(::core::default::Default::default())
                    });
                    return Ok(());
                }

                parse_meta(meta).map(drop)
            })?;
        }

        if ignored {
            return Ok(None);
        }

        Ok(Some(Self {
            source: field.ident.as_ref().expect("named fields have identifiers"),
            target: parse_optional_attr("rename", rename.as_ref())?,
            default,
        }))
    }

    fn target(&self) -> &syn::Ident {
        self.target.as_ref().unwrap_or(self.source)
    }
}

impl ToTokens for IntoActiveModelField<'_> {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        let source = self.source;
        let target = self.target();

        // Generate field conversion code based on field type
        let value = match &self.default {
            None => quote!(
                sea_orm::IntoActiveValue::<_>::into_active_value(self.#source).into()
            ),
            Some(expr) => quote!({
                match self.#source.into() {
                    Some(v) => ::core::convert::From::from(sea_orm::ActiveValue::Set(v)),
                    None => ::core::convert::From::from(sea_orm::ActiveValue::Set(#expr)),
                }
            }),
        };
        tokens.extend(quote!(#target: #value));
    }
}

pub(super) enum ActiveModelType<'a> {
    Direct(Box<syn::Type>),
    Qualified(Box<syn::Type>),
    FromEntity(&'a syn::Type),
}

impl syn::parse::Parse for ActiveModelType<'_> {
    fn parse(input: syn::parse::ParseStream<'_>) -> syn::Result<Self> {
        let ty = input.parse::<Box<syn::Type>>()?;
        match ty.as_ref() {
            syn::Type::Path(syn::TypePath { qself: Some(_), .. }) => Ok(Self::Qualified(ty)),
            _ => Ok(Self::Direct(ty)),
        }
    }
}

impl ToTokens for ActiveModelType<'_> {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        match self {
            Self::Direct(ty) | Self::Qualified(ty) => ty.to_tokens(tokens),
            Self::FromEntity(entity) => {
                tokens.extend(quote!(<#entity as EntityTrait>::ActiveModel))
            }
        }
    }
}

/// Contains all the information extracted from the input struct and its attributes
/// needed to generate the `IntoActiveModel` trait implementation.
pub(crate) struct DeriveIntoActiveModel<'a> {
    /// The identifier of the input struct
    pub(super) ident: &'a syn::Ident,
    pub(super) active_model: Option<ActiveModelType<'a>>,
    pub(super) fields: Vec<IntoActiveModelField<'a>>,
    /// handles fields set by #[sea_orm(set(field = expr))]
    pub(super) set_fields: Vec<(syn::Ident, syn::Expr)>,
    /// require all fields specified, no `..default::Default()`
    pub(super) exhaustive: bool,
}

impl<'a> TryFrom<&'a syn::DeriveInput> for DeriveIntoActiveModel<'a> {
    type Error = syn::Error;

    fn try_from(input: &'a syn::DeriveInput) -> syn::Result<Self> {
        let syn::Data::Struct(syn::DataStruct {
            fields: syn::Fields::Named(syn::FieldsNamed { named, .. }),
            ..
        }) = &input.data
        else {
            return Err(syn::Error::new(
                input.ident.span(),
                "you can only derive IntoActiveModel on structs",
            ));
        };

        parse_attrs! { sea_orm, &input.attrs =>
            active_model: Option<LitStr>,
            exhaustive: bool,
            #[attr(rename = set, parse = parse_set)]
            set_fields: Vec<(syn::Ident, syn::Expr)>,
            ..
        }

        let fields = named
            .iter()
            .filter_map(|field| IntoActiveModelField::parse(field).transpose())
            .collect::<syn::Result<Vec<_>>>()?;

        let targets = fields
            .iter()
            .map(IntoActiveModelField::target)
            .chain(set_fields.iter().map(|(target, _)| target));
        let mut seen = HashMap::new();
        for target in targets {
            let key = target.unraw();
            if let Some(&first) = seen.get(&key) {
                let mut error = syn::Error::new(
                    target.span(),
                    format!("duplicate ActiveModel field `{target}`"),
                );
                error.combine(syn::Error::new(first, "first assigned here"));
                return Err(error);
            }
            seen.insert(key, target.span());
        }

        Ok(Self {
            ident: &input.ident,
            active_model: parse_optional_attr("active_model", active_model.as_ref())?,
            fields,
            set_fields,
            exhaustive,
        })
    }
}

impl ToTokens for DeriveIntoActiveModel<'_> {
    /// Generates the implementation of `IntoActiveModel` trait for the input struct
    fn to_tokens(&self, tokens: &mut TokenStream) {
        let Self {
            ident,
            active_model,
            fields,
            set_fields,
            exhaustive,
        } = self;

        let active_model_ident = match active_model {
            Some(ActiveModelType::Direct(ty)) => quote!(#ty),
            Some(ty) => {
                let type_alias = format_ident!("ActiveModelFor{ident}");
                tokens.extend(quote!(type #type_alias = #ty;));
                quote!(#type_alias)
            }
            None => quote!(ActiveModel),
        };

        // Add custom field assignments from #[sea_orm(set(field = expr))]
        let expanded_sets = set_fields.iter().map(|(target, expr)| {
            quote!(
                #target: sea_orm::ActiveValue::Set(#expr)
            )
        });

        // Add defaults(Unset) unless exhaustive mode is enabled
        let rest = if *exhaustive {
            quote!()
        } else {
            quote!(..::std::default::Default::default())
        };

        tokens.extend(quote! {
            #[automatically_derived]
            impl sea_orm::IntoActiveModel<#active_model_ident> for #ident {
                fn into_active_model(self) -> #active_model_ident {
                    #active_model_ident {
                        #( #fields, )*
                        #( #expanded_sets, )*
                        #rest
                    }
                }
            }
        });
    }
}

fn parse_set(
    fields: &mut Vec<(syn::Ident, syn::Expr)>,
    meta: ParseNestedMeta<'_>,
) -> syn::Result<()> {
    parse_meta(meta)?
        .require_list()?
        .parse_nested_meta(|assignment| {
            let target = assignment.path.require_ident()?;
            let value = assignment.value()?.parse::<LitStr>()?;
            fields.push((target.clone(), parse_attr_value(target, &value)?));
            Ok(())
        })
}

#[cfg(test)]
mod test {
    use super::DeriveIntoActiveModel;
    use syn::{DeriveInput, parse_quote};

    #[test]
    fn duplicate_or_conflicting_attributes_are_rejected() {
        let inputs: &[DeriveInput] = &[
            parse_quote! {
                #[sea_orm(active_model = "A")]
                #[sea_orm(active_model = "B")]
                struct Row {}
            },
            parse_quote!(
                #[sea_orm(exhaustive, exhaustive)]
                struct Row {}
            ),
            parse_quote!(
                struct Row {
                    #[sea_orm(rename = "a", rename = "b")]
                    id: i32,
                }
            ),
            parse_quote!(
                struct Row {
                    #[sea_orm(default, default = "1")]
                    id: Option<i32>,
                }
            ),
            parse_quote!(
                struct Row {
                    #[sea_orm(ignore, skip)]
                    id: i32,
                }
            ),
            parse_quote!(
                struct Row {
                    #[sea_orm(ignore, rename = "a")]
                    id: i32,
                }
            ),
            parse_quote!(
                struct Row {
                    #[sea_orm(default, skip)]
                    id: Option<i32>,
                }
            ),
        ];
        for input in inputs {
            assert!(DeriveIntoActiveModel::try_from(input).is_err(), "{input:?}");
        }
    }

    #[test]
    fn each_active_model_field_can_only_be_assigned_once() {
        let inputs: &[DeriveInput] = &[
            parse_quote!(
                #[sea_orm(set(id = "1"))]
                #[sea_orm(set(id = "2"))]
                struct Row {}
            ),
            parse_quote!(
                #[sea_orm(set(id = "1"))]
                struct Row {
                    r#id: i32,
                }
            ),
            parse_quote! {
                #[sea_orm(set(id = "1"))]
                struct Row { #[sea_orm(rename = "id")] key: i32 }
            },
            parse_quote!(
                struct Row {
                    id: i32,
                    #[sea_orm(rename = "id")]
                    key: i32,
                }
            ),
        ];
        for input in inputs {
            assert!(DeriveIntoActiveModel::try_from(input).is_err(), "{input:?}");
        }
    }

    #[test]
    fn set_can_use_names_freed_by_renaming_or_skipping_fields() {
        let input: DeriveInput = parse_quote! {
            #[sea_orm(set(id = "1"), entity = "Entity", set(count = "2"))]
            #[sea_orm(set_fields(key = "3"))]
            struct Row {
                #[sea_orm(rename = "key", from_col = "id")]
                id: i32,
                #[sea_orm(skip)]
                count: i32,
            }
        };
        assert!(crate::derives::DerivePartialModel::try_from(&input).is_ok());
        let model = DeriveIntoActiveModel::try_from(&input).unwrap();
        assert_eq!(model.fields.len(), 1);
        assert_eq!(model.fields[0].target(), "key");
        let expected: Vec<(syn::Ident, syn::Expr)> = vec![
            (parse_quote!(id), parse_quote!(1)),
            (parse_quote!(count), parse_quote!(2)),
        ];
        assert_eq!(model.set_fields, expected);
    }
}
