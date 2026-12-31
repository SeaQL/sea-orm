use crate::derives::attributes::{define_attrs, parse_attr_value, parse_optional_attr};
use crate::derives::case_style::CaseStyle;
use proc_macro2::{Span, TokenStream};
use quote::{ToTokens, quote};
use syn::{
    Expr, LitStr, Type,
    parse::{Parse, ParseStream},
};

enum DbType {
    Enum,
    Other(Expr),
}

impl Parse for DbType {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        if !input.peek(syn::Ident) {
            return Err(input.error(
                r#"start with a column type name, as in `db_type = "Integer"` or `db_type = "String(StringLen::None)"`"#,
            ));
        }
        match input.parse()? {
            Expr::Path(path) if path.path.is_ident("Enum") => Ok(Self::Enum),
            expr => Ok(Self::Other(expr)),
        }
    }
}

pub(super) enum Storage {
    Enum,
    StringEnum(Type),
    Column { db_type: Expr, rs_type: Type },
}

impl Storage {
    pub(super) fn is_native_enum(&self) -> bool {
        matches!(self, Self::Enum | Self::StringEnum(_))
    }
}

impl ToTokens for Storage {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        match self {
            Self::Enum | Self::StringEnum(_) => tokens.extend(quote! {
                Enum {
                    name: <Self as sea_orm::ActiveEnum>::name(),
                    variants: Self::iden_values(),
                }
            }),
            Self::Column { db_type, .. } => db_type.to_tokens(tokens),
        }
    }
}

define_attrs! { sea_orm =>
    pub(super) struct ActiveEnumAttrs {
        rs_type: Option<LitStr>,
        db_type: Option<LitStr>,
        enum_name: Option<LitStr>,
        rename_all: Option<CaseStyle>,
    }
}

impl ActiveEnumAttrs {
    pub(super) fn resolve_storage(&self, enum_span: Span) -> syn::Result<Storage> {
        let db_type = self
            .db_type
            .as_ref()
            .ok_or_else(|| syn::Error::new(enum_span, "missing macro attribute `db_type`"))?;
        let db_type = parse_attr_value("db_type", db_type)?;
        let rs_type = parse_optional_attr("rs_type", self.rs_type.as_ref())?;
        let rs_type_is_enum =
            matches!(&rs_type, Some(Type::Path(path)) if path.path.is_ident("Enum"));

        if let DbType::Other(db_type) = db_type {
            let rs_type = rs_type
                .ok_or_else(|| syn::Error::new(enum_span, "missing macro attribute `rs_type`"))?;
            if rs_type_is_enum {
                return Err(syn::Error::new_spanned(
                    rs_type,
                    "`rs_type = \"Enum\"` requires `db_type = \"Enum\"`",
                ));
            }
            return Ok(Storage::Column { db_type, rs_type });
        }

        match rs_type {
            None => Ok(Storage::Enum),
            Some(_) if rs_type_is_enum => Ok(Storage::Enum),
            Some(Type::Path(path)) if path.path.is_ident("String") => {
                Ok(Storage::StringEnum(Type::Path(path)))
            }
            Some(ty) => Err(syn::Error::new_spanned(
                ty,
                "`db_type = \"Enum\"` only supports `rs_type = \"String\"` or `rs_type = \"Enum\"` (or omit `rs_type`)",
            )),
        }
    }
}
