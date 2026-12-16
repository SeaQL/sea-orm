use super::{
    attributes::define_attrs,
    case_style::CaseStyle,
    table_index::TableIndexAttr,
    util::{CompoundType, escape_rust_keyword, parse_ident},
};
use heck::ToUpperCamelCase;
use proc_macro2::Ident;
use syn::{
    Data, DataStruct, DeriveInput, Field, Fields, Lit, LitBool, LitInt, LitStr, Type, Visibility,
    ext::IdentExt,
};

define_attrs! { sea_orm =>
    #[derive(Default)]
    pub(super) struct ModelFieldAttrs {
        ignore: bool,
        enum_name: Option<LitStr>,
        primary_key: bool,
        auto_increment: Option<LitBool>,
        nullable: bool,
        indexed: bool,
        unique: bool,
        unique_key: Option<LitStr>,
        column_name: Option<LitStr>,
        column_type: Option<LitStr>,
        default_value: Option<Lit>,
        default_expr: Option<LitStr>,
        comment: Option<Lit>,
        select_as: Option<LitStr>,
        save_as: Option<LitStr>,
        renamed_from: Option<LitStr>,
        extra: Option<LitStr>,
        arrow_skip: bool,
        arrow_precision: Option<LitInt>,
        arrow_scale: Option<LitInt>,
        arrow_byte_width: Option<LitInt>,
        arrow_field: Option<LitStr>,
        arrow_timestamp_unit: Option<LitStr>,
        arrow_timezone: Option<LitStr>,
        arrow_comment: Option<LitStr>,
    }
}

pub(super) struct ModelField<'a> {
    pub(super) original: &'a Field,
    pub(super) ident: &'a Ident,
    pub(super) column: Option<Ident>,
    pub(super) attrs: ModelFieldAttrs,
}

impl<'a> TryFrom<&'a Field> for ModelField<'a> {
    type Error = syn::Error;

    fn try_from(field: &'a Field) -> syn::Result<Self> {
        if let Type::Path(path) = &field.ty
            && CompoundType::matches_type(path)
        {
            return Ok(Self {
                original: field,
                ident: field
                    .ident
                    .as_ref()
                    .ok_or_else(|| syn::Error::new_spanned(field, "expected a named field"))?,
                column: None,
                attrs: ModelFieldAttrs::default(),
            });
        }

        Self::scalar(field)
    }
}

impl<'a> ModelField<'a> {
    fn scalar(field: &'a Field) -> syn::Result<Self> {
        let ident = field
            .ident
            .as_ref()
            .ok_or_else(|| syn::Error::new_spanned(field, "expected a named field"))?;
        let attrs = ModelFieldAttrs::try_from(field.attrs.as_slice())?;
        if attrs.ignore && (attrs.unique || attrs.unique_key.is_some()) {
            return Err(syn::Error::new_spanned(
                field,
                "`ignore` conflicts with `unique` and `unique_key` because ignored fields have no database column",
            ));
        }

        let enum_name = attrs.enum_name.as_ref().map(LitStr::parse).transpose()?;
        let column = if attrs.ignore {
            None
        } else if let Some(name) = enum_name {
            Some(name)
        } else {
            let name = ident.unraw().to_string().to_upper_camel_case();
            Some(parse_ident(&escape_rust_keyword(name), ident.span())?)
        };

        Ok(Self {
            original: field,
            ident,
            column,
            attrs,
        })
    }
}

define_attrs! { sea_orm =>
    pub(super) struct ModelAttrs {
        entity: Ident = Entity,
        table_name: Option<LitStr>,
        #[attr(rename = index, parse = TableIndexAttr::parse)]
        table_indexes: Vec<TableIndexAttr>,
        schema_name: Option<LitStr>,
        comment: Option<LitStr>,
        rename_all: Option<CaseStyle>,
        table_iden: bool,
        model_ex: bool,
        compact_model: bool,
    }
}

fn named_fields(input: &DeriveInput) -> syn::Result<&syn::FieldsNamed> {
    let Data::Struct(DataStruct {
        fields: Fields::Named(fields),
        ..
    }) = &input.data
    else {
        return Err(syn::Error::new_spanned(
            &input.ident,
            "expected a struct with named fields",
        ));
    };

    Ok(fields)
}

pub(crate) struct ModelSchema<'a> {
    pub(super) ident: &'a Ident,
    pub(super) vis: &'a Visibility,
    pub(super) attrs: ModelAttrs,
    pub(super) fields: Vec<ModelField<'a>>,
}

impl<'a> TryFrom<&'a DeriveInput> for ModelSchema<'a> {
    type Error = syn::Error;

    fn try_from(input: &'a DeriveInput) -> syn::Result<Self> {
        let fields = named_fields(input)?;

        Ok(Self {
            ident: &input.ident,
            vis: &input.vis,
            attrs: ModelAttrs::try_from(input.attrs.as_slice())?,
            fields: fields
                .named
                .iter()
                .map(ModelField::try_from)
                .collect::<syn::Result<_>>()?,
        })
    }
}

#[test]
fn a_field_cannot_repeat_primary_key_or_unique_key() {
    let primary_key: Field = syn::parse_quote! {
        #[sea_orm(primary_key, primary_key)]
        id: i32
    };
    let unique_key: Field = syn::parse_quote! {
        #[sea_orm(unique_key = "first")]
        #[sea_orm(unique_key = "second")]
        name: String
    };

    assert!(ModelField::try_from(&primary_key).is_err());
    assert!(ModelField::try_from(&unique_key).is_err());
}
