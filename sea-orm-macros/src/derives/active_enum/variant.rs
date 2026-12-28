use crate::derives::attributes::define_attrs;
use crate::derives::case_style::CaseStyle;
use heck::ToUpperCamelCase;
use proc_macro2::{Ident, Span, TokenStream};
use quote::ToTokens;
use std::fmt::Write;
use syn::{Expr, ExprLit, Fields, Lit, LitInt, LitStr, UnOp, Variant};

define_attrs! {
    pub(in crate::derives) enum ExplicitValue {
        #[attr(string_value)]
        String(LitStr),
        #[attr(num_value)]
        Number(LitInt),
        #[attr(rename)]
        Rename(CaseStyle),
    }
}

define_attrs! { sea_orm =>
    pub(in crate::derives) struct VariantAttrs {
        #[flatten]
        value: Option<ExplicitValue>,
        display_value: Option<LitStr>,
    }
}

pub(super) enum VariantValue<'a> {
    String { value: LitStr, iden: Ident },
    Number(LitInt),
    Discriminant(&'a Expr),
}

impl<'a> VariantValue<'a> {
    pub(super) fn from_variant(
        variant: &'a Variant,
        rename_all: Option<CaseStyle>,
    ) -> syn::Result<Self> {
        if !matches!(variant.fields, Fields::Unit) {
            return Err(syn::Error::new_spanned(
                &variant.fields,
                "ActiveEnum requires unit variants",
            ));
        }

        let attrs = VariantAttrs::try_from(variant.attrs.as_slice())?;
        let ident = &variant.ident;
        let case_style = match attrs.value {
            Some(ExplicitValue::String(value)) => {
                return Ok(Self::String {
                    iden: variant_ident(&value.value(), value.span())?,
                    value,
                });
            }
            Some(ExplicitValue::Number(number)) => {
                if rename_all.is_some() {
                    return Err(syn::Error::new(
                        number.span(),
                        "`num_value` cannot be combined with `rename_all`",
                    ));
                }
                return Ok(Self::Number(number));
            }
            Some(ExplicitValue::Rename(style)) => Some(style),
            None => rename_all,
        };

        if let Some(style) = case_style {
            let label = style.apply(&ident.to_string());
            return Ok(Self::String {
                iden: variant_ident(&label, ident.span())?,
                value: LitStr::new(&label, ident.span()),
            });
        }

        let Some((_, expr)) = &variant.discriminant else {
            return Err(syn::Error::new(
                ident.span(),
                "specify `string_value`, `num_value`, `rename`, or `rename_all`, or use an integer literal such as `1` or `-1` as the discriminant",
            ));
        };

        // Rust represents a negative discriminant as a unary expression.
        let literal = match expr {
            Expr::Unary(unary) if matches!(unary.op, UnOp::Neg(_)) => unary.expr.as_ref(),
            _ => expr,
        };
        if !matches!(
            literal,
            Expr::Lit(ExprLit {
                lit: Lit::Int(_),
                ..
            })
        ) {
            return Err(syn::Error::new_spanned(
                expr,
                "expected an integer literal or a negative integer literal",
            ));
        }
        Ok(Self::Discriminant(expr))
    }

    pub(super) fn is_string(&self) -> bool {
        matches!(self, Self::String { .. })
    }
}

impl ToTokens for VariantValue<'_> {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        match self {
            Self::String { value, .. } => value.to_tokens(tokens),
            Self::Number(value) => value.to_tokens(tokens),
            Self::Discriminant(expr) => expr.to_tokens(tokens),
        }
    }
}

/// Generates a Rust identifier for a database label in the derived `{Enum}Variant` enum.
///
/// Escape underscores and characters that cannot appear at their position in a Rust
/// identifier before converting to PascalCase. This keeps `A_B`, `A B`, and `AB`
/// distinct. Labels that differ only in case can still produce the same identifier.
fn variant_ident(value: &str, span: Span) -> syn::Result<Ident> {
    if value.is_empty() {
        return Ok(Ident::new("__Empty", span));
    }

    let mut escaped: Option<String> = None;
    for (offset, ch) in value.char_indices() {
        let valid = if offset == 0 {
            unicode_ident::is_xid_start(ch)
        } else {
            unicode_ident::is_xid_continue(ch)
        };
        if ch == '_' || !valid {
            let name = escaped.get_or_insert_with(|| value[..offset].to_owned());
            write!(name, "{:#X}", ch as u32).expect("writing to a String cannot fail");
        } else if let Some(name) = &mut escaped {
            name.push(ch);
        }
    }

    let mut name = escaped.as_deref().unwrap_or(value).to_upper_camel_case();
    if name.starts_with(char::is_numeric) {
        name.insert(0, '_');
    }

    let mut ident = syn::parse_str::<Ident>(&name).map_err(|_| {
        syn::Error::new(
            span,
            format!("cannot use `{name}` as an enum variant identifier"),
        )
    })?;
    ident.set_span(span);
    Ok(ident)
}

#[test]
fn string_values_to_variant_idents() {
    for (value, expected) in [
        ("", "__Empty"),
        (" ", "_0x20"),
        ("  ", "_0x200x20"),
        ("_", "_0x5F"),
        ("foobar", "Foobar"),
        ("foo bar", "Foo0x20bar"),
        ("foo_bar", "Foo0x5Fbar"),
        ("1", "_0x31"),
        ("1 2 3", "_0x310x2020x203"),
        ("씨오알엠", "씨오알엠"),
        ("A_B", "A0x5Fb"),
        ("AB", "Ab"),
    ] {
        assert_eq!(variant_ident(value, Span::call_site()).unwrap(), expected);
    }
}
