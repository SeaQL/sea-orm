use syn::{Ident, LitStr, Meta, Token, meta::ParseNestedMeta, parse::Parse};

pub(super) trait ParseAttr {
    fn parse_attr(&mut self, meta: ParseNestedMeta<'_>) -> syn::Result<()>;
}

pub(super) fn parse_meta(meta: ParseNestedMeta<'_>) -> syn::Result<Meta> {
    let path = meta.path;
    let input = meta.input;
    if input.peek(Token![=]) {
        return Ok(Meta::NameValue(syn::MetaNameValue {
            path,
            eq_token: input.parse()?,
            value: input.parse()?,
        }));
    }

    let content;
    let delimiter = if input.peek(syn::token::Paren) {
        syn::MacroDelimiter::Paren(syn::parenthesized!(content in input))
    } else if input.peek(syn::token::Bracket) {
        syn::MacroDelimiter::Bracket(syn::bracketed!(content in input))
    } else if input.peek(syn::token::Brace) {
        syn::MacroDelimiter::Brace(syn::braced!(content in input))
    } else {
        return Ok(Meta::Path(path));
    };

    Ok(Meta::List(syn::MetaList {
        path,
        delimiter,
        tokens: content.parse()?,
    }))
}

pub(super) fn require_lit_str(meta: &Meta) -> syn::Result<&LitStr> {
    let value = &meta.require_name_value()?.value;
    let syn::Expr::Lit(syn::ExprLit {
        lit: syn::Lit::Str(lit),
        ..
    }) = value
    else {
        return Err(syn::Error::new_spanned(value, "expected a string literal"));
    };
    Ok(lit)
}

pub(super) fn parse_attr_value<T: Parse>(
    key: impl std::fmt::Display,
    value: &LitStr,
) -> syn::Result<T> {
    value
        .parse()
        .map_err(|err| syn::Error::new(value.span(), format!("invalid `{key}` value: {err}")))
}

pub(super) fn parse_optional_attr<T: Parse>(
    key: &str,
    value: Option<&LitStr>,
) -> syn::Result<Option<T>> {
    value.map(|lit| parse_attr_value(key, lit)).transpose()
}

pub(super) enum AttrError {
    Unknown,
    Duplicate,
    Conflict { previous: &'static str },
}

pub(super) fn attr_error(key: &Ident, error: AttrError) -> syn::Error {
    let message = match error {
        AttrError::Unknown => format!("unknown attribute `{key}`"),
        AttrError::Duplicate => format!("duplicate `{key}` attribute"),
        AttrError::Conflict { previous } => format!("`{key}` conflicts with `{previous}`"),
    };
    syn::Error::new(key.span(), message)
}

fn check_duplicate(meta: &ParseNestedMeta<'_>, seen: bool) -> syn::Result<()> {
    if seen {
        let key = meta.path.require_ident()?;
        return Err(attr_error(key, AttrError::Duplicate));
    }
    Ok(())
}

pub(super) fn parse_flag(meta: ParseNestedMeta<'_>) -> syn::Result<()> {
    if !meta.input.is_empty() && !meta.input.peek(Token![,]) {
        let key = meta.path.require_ident()?;
        return Err(meta
            .input
            .error(format!("use `{key}` without a value or arguments")));
    }
    Ok(())
}

impl ParseAttr for bool {
    fn parse_attr(&mut self, meta: ParseNestedMeta<'_>) -> syn::Result<()> {
        check_duplicate(&meta, *self)?;
        parse_flag(meta)?;
        *self = true;
        Ok(())
    }
}

impl<T: Parse> ParseAttr for Option<T> {
    fn parse_attr(&mut self, meta: ParseNestedMeta<'_>) -> syn::Result<()> {
        check_duplicate(&meta, self.is_some())?;
        *self = Some(meta.value()?.parse()?);
        Ok(())
    }
}

impl<T: Parse> ParseAttr for Vec<T> {
    fn parse_attr(&mut self, meta: ParseNestedMeta<'_>) -> syn::Result<()> {
        self.push(meta.value()?.parse()?);
        Ok(())
    }
}

pub(super) fn parse_one_of(value: &mut Option<Meta>, meta: ParseNestedMeta<'_>) -> syn::Result<()> {
    if let Some(previous) = value {
        let key = meta.path.require_ident()?;
        let previous = previous.path().require_ident()?;
        if key == previous {
            return Err(attr_error(key, AttrError::Duplicate));
        }
        return Err(meta.error(format!("`{key}` conflicts with `{previous}`")));
    }

    *value = Some(parse_meta(meta)?);
    Ok(())
}

macro_rules! parse_attr {
    ($attr:ident =>
        $($field:ident $(<- $parse:path)?,)*
        $(.. $($rest:ident)? $(,)?)?
    ) => {
        $crate::derives::attributes::parse_attr!(@parse $attr =>
            $($(#[attr(parse = $parse)])? $field,)*
            $(.. $($rest)?)?
        )
    };
    (@parse $attr:ident => #[flatten] $flatten:ident, $($fields:tt)*) => {
        $crate::derives::attributes::parse_attr!(@parse $attr => $($fields)* .. @$flatten)
    };
    (@parse $attr:ident =>
        $($(#[attr $options:tt])? $field:ident,)*
        $(.. $($rest:tt)*)?
    ) => {
        $attr.parse_nested_meta(|meta| {
            $(
                $crate::derives::attributes::parse_attr!(@field meta, $field $($options)?);
            )*
            $crate::derives::attributes::parse_attr!(@rest meta $(.. $($rest)*)?)
        })
    };
    (@field $meta:ident, $field:ident $((parse = $parse:path))?) => {
        $crate::derives::attributes::parse_attr!(
            @field $meta, $field (rename = $field $(, parse = $parse)?)
        );
    };
    (@field $meta:ident, $field:ident (rename = $key:ident $(, parse = $parse:path)?)) => {
        if $meta.path.is_ident(stringify!($key)) {
            return $crate::derives::attributes::parse_attr!(@parser $($parse)?)(&mut $field, $meta);
        }
    };
    (@field $meta:ident, $field:ident (one_of($($key:ident),+))) => {
        if $($meta.path.is_ident(stringify!($key)))||+ {
            return $crate::derives::attributes::parse_one_of(&mut $field, $meta);
        }
    };
    (@parser) => { $crate::derives::attributes::ParseAttr::parse_attr };
    (@parser $parse:path) => { $parse };
    (@rest $meta:ident) => { Err($meta.error("unknown attribute")) };
    (@rest $meta:ident .. @$flatten:ident) => {
        $crate::derives::attributes::ParseAttr::parse_attr(&mut $flatten, $meta)
    };
    (@rest $meta:ident .. $(,)?) => {
        $crate::derives::attributes::parse_meta($meta).map(drop)
    };
    (@rest $meta:ident .. $rest:ident $(,)?) => {{
        $rest.push($crate::derives::attributes::parse_meta($meta)?);
        Ok(())
    }};
}

pub(super) use parse_attr;

macro_rules! parse_attrs {
    ($namespace:ident, $attrs:expr =>
        $($(# $options:tt)? $field:ident: $ty:ty $(= $default:ident)?,)*
        $(.. $($rest:ident)? $(,)?)?
    ) => {
        $(let mut $field = $crate::derives::attributes::parse_attrs!(@init $ty $(= $default)?);)*

        for attr in $attrs {
            if attr.path().is_ident(stringify!($namespace)) {
                $crate::derives::attributes::parse_attr!(@parse attr =>
                    $($(# $options)? $field,)*
                    $(.. $($rest)?)?
                )?;
            }
        }
    };
    (@init $ty:ty = $default:ident) => { None::<$ty> };
    (@init $ty:ty) => { <$ty>::default() };
}

pub(super) use parse_attrs;

macro_rules! define_attrs {
    (
        $namespace:ident =>
        $(#[$attr:meta])*
        $vis:vis struct $name:ident {
            $($(# $options:tt)? $field:ident: $ty:ty $(= $default:ident)?),* $(,)?
        }
    ) => {
        $(#[$attr])*
        $vis struct $name {
            $($vis $field: $ty,)*
        }

        impl TryFrom<&[syn::Attribute]> for $name {
            type Error = syn::Error;

            fn try_from(attrs: &[syn::Attribute]) -> syn::Result<Self> {
                $crate::derives::attributes::parse_attrs! { $namespace, attrs =>
                    $($(# $options)? $field: $ty $(= $default)?,)*
                }

                Ok(Self {
                    $($field: $field$(.unwrap_or_else(|| quote::format_ident!(stringify!($default))))?,)*
                })
            }
        }
    };
    (
        $(#[error($error:path)])?
        $vis:vis enum $name:ident {
            $(
                #[attr($key:ident $(, parse = $parse:path)?)]
                $variant:ident $(($($tuple:tt)*))? $({$($named:tt)*})?,
            )+
            $($other:ident $other_fields:tt,)*
        }
    ) => {
        $vis enum $name {
            $($variant $(($($tuple)*))? $({$($named)*})?,)+
            $($other $other_fields,)*
        }

        impl $crate::derives::attributes::ParseAttr for Option<$name> {
            fn parse_attr(&mut self, meta: syn::meta::ParseNestedMeta<'_>) -> syn::Result<()> {
                use $crate::derives::attributes::AttrError;

                let error = define_attrs!(@error $($error)?);
                let key = meta.path.require_ident()?;
                let parse: fn(syn::meta::ParseNestedMeta<'_>) -> syn::Result<$name> =
                    $(if key == stringify!($key) {
                        define_attrs!(@parse $name::$variant $(, $parse)?;
                            $(($($tuple)*))? $({$($named)*})?
                        )
                    } else)+ {
                        return Err(error(key, AttrError::Unknown));
                    };

                if let Some(value) = self {
                    let previous = match value {
                        $($name::$variant { .. } => stringify!($key),)+
                        $($name::$other { .. } => unreachable!("not parsed from an attribute"),)*
                    };
                    let kind = if key == previous {
                        AttrError::Duplicate
                    } else {
                        AttrError::Conflict { previous }
                    };
                    return Err(error(key, kind));
                }

                *self = Some(parse(meta)?);
                Ok(())
            }
        }
    };
    (@error) => { $crate::derives::attributes::attr_error };
    (@error $error:path) => { $error };
    (@parse $variant:path;) => {
        |meta| {
            $crate::derives::attributes::parse_flag(meta)?;
            Ok($variant)
        }
    };
    (@parse $variant:path; $fields:tt) => { |meta| meta.value()?.parse().map($variant) };
    (@parse $variant:path, $parse:path; $fields:tt) => {
        |meta| $parse(meta.path.require_ident()?, meta.value()?)
    };
}

pub(super) use define_attrs;

#[test]
fn flattened_enum_without_custom_error_rejects_conflicting_attributes() {
    define_attrs! {
        enum Value {
            #[attr(text)]
            Text(syn::LitStr),
            #[attr(number)]
            Number(syn::LitInt),
        }
    }
    define_attrs! { sea_orm =>
        struct Attrs {
            #[flatten]
            value: Option<Value>,
        }
    }

    let attrs: [syn::Attribute; 2] = [
        syn::parse_quote!(#[sea_orm(text = "a")]),
        syn::parse_quote!(#[sea_orm(number = 1)]),
    ];
    let first = Attrs::try_from(&attrs[..1]).unwrap();
    assert!(matches!(first.value, Some(Value::Text(s)) if s.value() == "a"));
    let second = Attrs::try_from(&attrs[1..]).unwrap();
    assert!(matches!(second.value, Some(Value::Number(n)) if n.base10_digits() == "1"));
    assert!(Attrs::try_from(&attrs[..]).is_err());
}

pub mod derive_attr {
    use bae::FromAttributes;

    /// Attributes for Models and ActiveModels
    #[derive(Default, FromAttributes)]
    #[allow(dead_code)]
    pub struct SeaOrm {
        pub column: Option<syn::Ident>,
        pub entity: Option<syn::Ident>,
        pub model: Option<syn::Ident>,
        pub model_ex: Option<syn::Ident>,
        pub active_model: Option<syn::Ident>,
        pub active_model_ex: Option<syn::Ident>,
        pub primary_key: Option<syn::Ident>,
        pub relation: Option<syn::Ident>,
        pub schema_name: Option<syn::LitStr>,
        pub table_name: Option<syn::LitStr>,
        pub comment: Option<syn::LitStr>,
        pub table_iden: Option<()>,
        pub rename_all: Option<syn::LitStr>,
    }
}

pub mod relation_attr {
    use bae::FromAttributes;

    /// Attributes for Relation enum
    #[derive(Default, FromAttributes)]
    pub struct SeaOrm {
        pub belongs_to: Option<syn::Lit>,
        pub has_one: Option<syn::Lit>,
        pub has_many: Option<syn::Lit>,
        pub via_rel: Option<syn::Lit>,
        pub on_update: Option<syn::Lit>,
        pub on_delete: Option<syn::Lit>,
        pub on_condition: Option<syn::Lit>,
        pub from: Option<syn::Lit>,
        pub to: Option<syn::Lit>,
        pub fk_name: Option<syn::Lit>,
        pub skip_fk: Option<()>,
        pub condition_type: Option<syn::Lit>,
    }
}

pub mod compound_attr {
    use bae::FromAttributes;

    /// Attributes for compound model fields
    #[derive(Default, FromAttributes)]
    pub struct SeaOrm {
        pub has_one: Option<()>,
        pub has_many: Option<()>,
        pub belongs_to: Option<()>,
        pub self_ref: Option<()>,
        pub skip_fk: Option<()>,
        pub via: Option<syn::LitStr>,
        pub via_rel: Option<syn::LitStr>,
        pub from: Option<syn::LitStr>,
        pub to: Option<syn::LitStr>,
        pub relation_enum: Option<syn::LitStr>,
        pub relation_reverse: Option<syn::LitStr>,
        pub reverse: Option<()>,
        pub on_update: Option<syn::LitStr>,
        pub on_delete: Option<syn::LitStr>,
    }
}

pub mod value_type_attr {
    use bae::FromAttributes;

    /// Attributes for compound model fields
    #[derive(Default, FromAttributes)]
    pub struct SeaOrm {
        pub column_type: Option<syn::LitStr>,
        pub array_type: Option<syn::LitStr>,
        pub value_type: Option<syn::LitStr>,
        pub from_str: Option<syn::LitStr>,
        pub to_str: Option<syn::LitStr>,
        pub try_from_u64: Option<()>,
        pub try_getable_array: Option<()>,
    }
}

#[cfg(feature = "seaography")]
pub mod related_attr {
    use bae::FromAttributes;

    /// Attributes for RelatedEntity enum
    #[derive(Default, FromAttributes)]
    pub struct SeaOrm {
        ///
        /// Allows to modify target entity
        ///
        /// Required on enumeration variants
        ///
        /// If used on enumeration attributes
        /// it allows to specify different
        /// Entity ident
        pub entity: Option<syn::Lit>,
        ///
        /// Allows to specify RelationDef
        ///
        /// Optional
        ///
        /// If not supplied the generated code
        /// will utilize `impl Related` trait
        pub def: Option<syn::Lit>,
    }
}
