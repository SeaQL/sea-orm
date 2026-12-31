use proc_macro2::{Span, TokenStream};
use quote::quote_spanned;
use syn::{Expr, GenericArgument, Ident, PathArguments, Type, TypePath};

pub fn column_type_expr(column_type: Option<&Expr>, ty: &Type, field_span: Span) -> TokenStream {
    match column_type {
        Some(column_type) => {
            quote_spanned! { field_span => sea_orm::prelude::ColumnType::#column_type }
        }
        None => {
            quote_spanned! { field_span => <#ty as sea_orm::sea_query::ValueType>::column_type() }
        }
    }
}

fn column_type_variant(expr: &Expr) -> Option<&Ident> {
    let constructor = match expr {
        Expr::Call(call) => call.func.as_ref(),
        other => other,
    };
    let Expr::Path(path) = constructor else {
        return None;
    };
    path.path.get_ident()
}

pub(super) fn column_type_wrapper(
    column_type: Option<&Expr>,
    field_type: &Type,
    field_span: Span,
) -> Option<Ident> {
    let inner = type_path(field_type).and_then(|path| generic_type_arg(path, "Option"));
    let nullable = inner.is_some();
    let field_type = inner.unwrap_or(field_type);

    if let Some(variant) = column_type.and_then(column_type_variant) {
        let value_type = match variant.to_string().as_str() {
            "String" | "Text" => {
                if nullable {
                    Some("StringColumnNullable")
                } else {
                    Some("StringColumn")
                }
            }
            "Blob" | "Binary" | "VarBinary" => Some("BytesColumn"),
            "TinyInteger" | "SmallInteger" | "Integer" | "BigInteger" | "TinyUnsigned"
            | "SmallUnsigned" | "Unsigned" | "BigUnsigned" | "Float" | "Double" | "Decimal"
            | "Money" => {
                if nullable {
                    Some("NumericColumnNullable")
                } else {
                    Some("NumericColumn")
                }
            }
            "DateTime" | "Timestamp" | "TimestampWithTimeZone" => Some("DateTimeLikeColumn"),
            "Time" => Some("TimeLikeColumn"),
            "Date" => Some("DateLikeColumn"),
            "Boolean" => Some("BoolColumn"),
            "Json" | "JsonBinary" => Some("JsonColumn"),
            "Uuid" => Some("UuidColumn"),
            "Array" => Some("GenericArrayColumn"),
            _ => None,
        }
        .map(|ty| Ident::new(ty, field_span));

        if value_type.is_some() {
            return value_type;
        }
    }

    let field_type = type_path(field_type)?;

    let value_type = if is_type(field_type, "bool") {
        Some("BoolColumn")
    } else if is_type(field_type, "String") {
        if nullable {
            Some("StringColumnNullable")
        } else {
            Some("StringColumn")
        }
    } else if let Some(inner) = generic_type_arg(field_type, "Vec") {
        if let Type::Path(inner) = inner {
            if is_type(inner, "u8") {
                Some("BytesColumn")
            } else if is_numeric_type(inner) {
                Some("NumericArrayColumn")
            } else {
                Some("GenericArrayColumn")
            }
        } else {
            Some("GenericArrayColumn")
        }
    } else if is_type(field_type, "Uuid") {
        Some("UuidColumn")
    } else if is_type(field_type, "IpNetwork") {
        Some("IpNetworkColumn")
    } else if is_type(field_type, "Json") || is_serde_json_value(field_type) {
        Some("JsonColumn")
    } else if is_type(field_type, "TextUuid") {
        Some("TextUuidColumn")
    } else if is_numeric_type(field_type) || type_ident_contains(field_type, "UnixTimestamp") {
        if nullable {
            Some("NumericColumnNullable")
        } else {
            Some("NumericColumn")
        }
    } else if type_ident_contains(field_type, "DateTime")
        || type_ident_contains(field_type, "Timestamp")
    {
        Some("DateTimeLikeColumn")
    } else if type_ident_contains(field_type, "Date") {
        Some("DateLikeColumn")
    } else if type_ident_contains(field_type, "Time") {
        Some("TimeLikeColumn")
    } else {
        None
    };

    value_type.map(|ty| Ident::new(ty, field_span))
}

pub(super) fn type_path(mut ty: &Type) -> Option<&TypePath> {
    while let Type::Group(group) = ty {
        ty = &group.elem;
    }
    match ty {
        Type::Path(path) => Some(path),
        _ => None,
    }
}

pub(super) fn option_inner_type(ty: &Type) -> Option<&Type> {
    let path = type_path(ty)?;
    if path.qself.is_some() || path.path.leading_colon.is_some() || path.path.segments.len() != 1 {
        return None;
    }
    generic_type_arg(path, "Option")
}

pub(super) fn has_non_incrementing_suffix(ty: &Type) -> bool {
    let Some(segment) = type_path(ty).and_then(|path| path.path.segments.last()) else {
        return false;
    };
    if !segment.arguments.is_none() {
        return false;
    }
    let name = segment.ident.to_string();
    name.ends_with("String") || name.ends_with("Uuid")
}

pub(super) fn generic_type_arg<'a>(type_path: &'a TypePath, ident: &str) -> Option<&'a Type> {
    let segment = type_path.path.segments.last()?;
    if segment.ident != ident {
        return None;
    }
    let PathArguments::AngleBracketed(args) = &segment.arguments else {
        return None;
    };
    let Some(GenericArgument::Type(inner)) = args.args.first() else {
        return None;
    };
    Some(inner)
}

fn is_type(type_path: &TypePath, ident: &str) -> bool {
    type_path.path.segments.len() == 1
        && type_path
            .path
            .segments
            .last()
            .is_some_and(|segment| segment.ident == ident)
}

fn type_ident_contains(type_path: &TypePath, pattern: &str) -> bool {
    type_path
        .path
        .segments
        .last()
        .is_some_and(|segment| segment.ident.to_string().contains(pattern))
}

fn is_serde_json_value(type_path: &TypePath) -> bool {
    let mut segments = type_path.path.segments.iter();
    matches!(
        (segments.next(), segments.next(), segments.next()),
        (Some(first), Some(second), None)
            if first.ident == "serde_json" && second.ident == "Value"
    )
}

fn is_numeric_type(type_path: &TypePath) -> bool {
    if type_path.path.segments.len() != 1 {
        return false;
    }

    type_path.path.segments.last().is_some_and(|segment| {
        is_integer(&segment.ident)
            || segment.ident == "f32"
            || segment.ident == "f64"
            || segment.ident == "Decimal"
            || segment.ident == "BigDecimal"
    })
}

pub fn array_type_expr(array_type: Option<&Expr>, ty: &Type, field_span: Span) -> TokenStream {
    match array_type {
        Some(array_type) => {
            quote_spanned! { field_span => sea_orm::sea_query::ArrayType::#array_type }
        }
        None => {
            quote_spanned! { field_span => <#ty as sea_orm::sea_query::ValueType>::array_type() }
        }
    }
}

pub fn can_try_from_u64(ty: &Type) -> bool {
    type_path(ty)
        .and_then(|path| path.path.get_ident())
        .is_some_and(is_integer)
}

fn is_integer(ident: &Ident) -> bool {
    ["i8", "i16", "i32", "i64", "u8", "u16", "u32", "u64"]
        .into_iter()
        .any(|name| ident == name)
}
