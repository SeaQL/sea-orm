use syn::{Attribute, meta::ParseNestedMeta};

pub(super) fn parse_attrs(
    attrs: &[Attribute],
    namespace: &str,
    mut parse: impl FnMut(ParseNestedMeta<'_>) -> syn::Result<()>,
) -> syn::Result<()> {
    for attr in attrs {
        if attr.path().is_ident(namespace) {
            attr.parse_nested_meta(&mut parse)?;
        }
    }
    Ok(())
}

macro_rules! define_attrs {
    (
        #[attrs($namespace:ident)]
        struct $name:ident {
            $($field:ident: $ty:ty $(= $default:ident)?),* $(,)?
        }
    ) => {
        struct $name {
            $($field: $ty,)*
        }

        impl TryFrom<&[syn::Attribute]> for $name {
            type Error = syn::Error;

            fn try_from(attrs: &[syn::Attribute]) -> syn::Result<Self> {
                $(let mut $field = None;)*

                $crate::derives::attributes::parse_attrs(attrs, stringify!($namespace), |meta| {
                    $(
                        if meta.path.is_ident(stringify!($field)) {
                            if $field.is_some() {
                                return Err(meta.error(concat!("duplicate `", stringify!($field), "` attribute")));
                            }
                            $field = Some(meta.value()?.parse()?);
                            return Ok(());
                        }
                    )*
                    Err(meta.error("unknown attribute"))
                })?;

                Ok(Self {
                    $($field: $field$(.unwrap_or_else(|| quote::format_ident!(stringify!($default))))?,)*
                })
            }
        }
    };
}

pub(super) use define_attrs;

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
