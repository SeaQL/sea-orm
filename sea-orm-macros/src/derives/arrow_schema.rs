use super::{
    model_schema::ModelFieldAttrs,
    value_type_match::{generic_type_arg, option_inner_type, type_path},
};
use itertools::Itertools;
use proc_macro2::{Ident, TokenStream};
use quote::{ToTokens, quote};
use syn::{Data, DataStruct, DeriveInput, Fields, LitInt, LitStr, Type, visit::Visit};

pub(crate) struct DeriveArrowSchema {
    fields: Vec<ArrowField>,
}

impl TryFrom<&DeriveInput> for DeriveArrowSchema {
    type Error = syn::Error;

    fn try_from(input: &DeriveInput) -> syn::Result<Self> {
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

        let mut arrow_fields = Vec::new();
        for field in &fields.named {
            let attrs = ModelFieldAttrs::try_from(field.attrs.as_slice())?;
            if attrs.arrow_skip {
                continue;
            }

            let options = ArrowTypeOptions::try_from(&attrs)?;
            let data_type = match attrs.column_type {
                Some(column_type) => options.for_column_type(&column_type.value()),
                None => options.for_rust_type(&field.ty),
            };
            let name = attrs.arrow_field.or(attrs.column_name).unwrap_or_else(|| {
                let ident = field.ident.as_ref().expect("named fields have identifiers");
                LitStr::new(&ident.to_string(), ident.span())
            });

            arrow_fields.push(ArrowField {
                name,
                data_type,
                comment: attrs.arrow_comment,
            });
        }

        Ok(Self {
            fields: arrow_fields,
        })
    }
}

impl ToTokens for DeriveArrowSchema {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        let fields = &self.fields;
        tokens.extend(quote! {
            #[automatically_derived]
            impl sea_orm::ArrowSchema for Entity {
                fn arrow_schema() -> sea_orm::arrow::datatypes::Schema {
                    use sea_orm::arrow::datatypes::{DataType, Field, Schema, TimeUnit};

                    Schema::new(vec![#(#fields),*])
                }
            }
        });
    }
}

struct ArrowField {
    name: LitStr,
    data_type: DataType,
    comment: Option<LitStr>,
}

impl ToTokens for ArrowField {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        let Self {
            name,
            data_type,
            comment,
        } = self;

        // we use ActiveModel, where fields can be NotSet.
        tokens.extend(quote!(Field::new(#name, #data_type, true)));
        if let Some(comment) = comment {
            tokens.extend(quote! {
                .with_metadata(::std::collections::HashMap::from([(
                    ::std::string::String::from("comment"),
                    ::std::string::String::from(#comment),
                )]))
            });
        }
    }
}

struct ArrowTypeOptions {
    precision: Option<u8>,
    scale: Option<i8>,
    byte_width: Option<i32>,
    timestamp_unit: TimeUnit,
    timezone: Option<String>,
}

impl TryFrom<&ModelFieldAttrs> for ArrowTypeOptions {
    type Error = syn::Error;

    fn try_from(attrs: &ModelFieldAttrs) -> syn::Result<Self> {
        let unit = attrs.arrow_timestamp_unit.as_ref().map(LitStr::value);
        Ok(Self {
            precision: attrs
                .arrow_precision
                .as_ref()
                .map(LitInt::base10_parse)
                .transpose()?,
            scale: attrs
                .arrow_scale
                .as_ref()
                .map(LitInt::base10_parse)
                .transpose()?,
            byte_width: attrs
                .arrow_byte_width
                .as_ref()
                .map(LitInt::base10_parse)
                .transpose()?,
            timestamp_unit: match unit.as_deref() {
                Some("Second") => TimeUnit::Second,
                Some("Millisecond") => TimeUnit::Millisecond,
                Some("Nanosecond") => TimeUnit::Nanosecond,
                _ => TimeUnit::Microsecond,
            },
            timezone: attrs.arrow_timezone.as_ref().map(LitStr::value),
        })
    }
}

impl ArrowTypeOptions {
    fn for_column_type(self, column: &str) -> DataType {
        match column {
            "TinyInteger" => DataType::Int8,
            "SmallInteger" => DataType::Int16,
            "Integer" => DataType::Int32,
            "BigInteger" => DataType::Int64,
            "TinyUnsigned" => DataType::UInt8,
            "SmallUnsigned" => DataType::UInt16,
            "Unsigned" => DataType::UInt32,
            "BigUnsigned" => DataType::UInt64,
            "Float" => DataType::Float32,
            "Double" => DataType::Float64,
            "Boolean" => DataType::Boolean,
            "Text" => DataType::LargeUtf8,
            "Json" | "JsonBinary" => DataType::Utf8,
            "Date" => DataType::Date32,
            "Time" => DataType::Time64(TimeUnit::Microsecond),
            "DateTime" | "Timestamp" => self.timestamp(false),
            "TimestampWithTimeZone" => self.timestamp(true),
            _ if column.starts_with("Decimal(") => {
                let args = column
                    .strip_prefix("Decimal(Some((")
                    .and_then(|s| s.strip_suffix(")))"))
                    .and_then(|s| s.split(',').map(str::trim).collect_tuple());
                self.decimal(args)
            }
            _ if column.starts_with("Money(") => {
                let precision = self.precision.unwrap_or(19);
                let scale = self.scale.unwrap_or(4);
                if precision <= 18 {
                    DataType::Decimal64(precision, scale)
                } else {
                    DataType::Decimal128(precision, scale)
                }
            }
            _ if column.starts_with("String(") => {
                let length = column
                    .strip_prefix("String(StringLen::N(")
                    .and_then(|s| s.strip_suffix("))"))
                    .and_then(|s| s.parse::<u32>().ok());
                if matches!(length, Some(0..=32767)) {
                    DataType::Utf8
                } else {
                    DataType::LargeUtf8
                }
            }
            _ if column.starts_with("Char(") || column.starts_with("Enum {") => DataType::Utf8,
            _ if column.starts_with("Binary(") || column.starts_with("VarBinary(") => self.binary(),
            _ => DataType::Binary,
        }
    }

    fn for_rust_type(self, ty: &Type) -> DataType {
        const PRIMITIVES: [(&str, DataType); 12] = [
            ("i8", DataType::Int8),
            ("i16", DataType::Int16),
            ("i32", DataType::Int32),
            ("i64", DataType::Int64),
            ("u8", DataType::UInt8),
            ("u16", DataType::UInt16),
            ("u32", DataType::UInt32),
            ("u64", DataType::UInt64),
            ("f32", DataType::Float32),
            ("f64", DataType::Float64),
            ("bool", DataType::Boolean),
            ("String", DataType::Utf8),
        ];

        let ty = option_inner_type(ty).unwrap_or(ty);
        let path = type_path(ty);
        if let Some(ident) = path.and_then(|ty| ty.path.get_ident())
            && let Some((_, data_type)) = PRIMITIVES.into_iter().find(|(name, _)| ident == name)
        {
            return data_type;
        }

        if let Some(path) = path
            && path.path.leading_colon.is_none()
            && path.path.segments.len() == 1
            && let Some(inner) = generic_type_arg(path, "Vec").and_then(type_path)
            && inner.path.is_ident("u8")
        {
            return self.binary();
        }

        let mut hints = TypeHints::default();
        hints.visit_type(ty);
        if hints.decimal {
            self.decimal(None)
        } else if hints.timestamp {
            self.timestamp(true)
        } else if hints.date_time {
            self.timestamp(hints.timezone)
        } else if hints.date {
            DataType::Date32
        } else if hints.time {
            DataType::Time64(TimeUnit::Microsecond)
        } else {
            DataType::Binary
        }
    }

    fn decimal(&self, args: Option<(&str, &str)>) -> DataType {
        let precision = self
            .precision
            .or_else(|| args?.0.parse().ok())
            .unwrap_or(38);
        let scale = self.scale.or_else(|| args?.1.parse().ok()).unwrap_or(10);
        match precision {
            0..=18 => DataType::Decimal64(precision, scale),
            19..=38 => DataType::Decimal128(precision, scale),
            _ => DataType::Decimal256(precision, scale),
        }
    }

    fn timestamp(self, zoned: bool) -> DataType {
        let timezone = self.timezone.or_else(|| zoned.then(|| "UTC".to_owned()));
        DataType::Timestamp(self.timestamp_unit, timezone)
    }

    fn binary(&self) -> DataType {
        self.byte_width
            .map_or(DataType::Binary, DataType::FixedSizeBinary)
    }
}

#[derive(Default)]
struct TypeHints {
    decimal: bool,
    timestamp: bool,
    date_time: bool,
    timezone: bool,
    date: bool,
    time: bool,
}

impl Visit<'_> for TypeHints {
    fn visit_ident(&mut self, ident: &Ident) {
        let name = ident.to_string();
        self.decimal |= name.contains("Decimal");
        self.timestamp |= name.contains("Timestamp");
        self.date_time |= name.contains("DateTime");
        self.timezone |=
            name.contains("Offset") || name.contains("Utc") || name.contains("TimeZone");
        self.date |= name.contains("Date");
        self.time |= name.contains("Time");
    }
}

enum DataType {
    Int8,
    Int16,
    Int32,
    Int64,
    UInt8,
    UInt16,
    UInt32,
    UInt64,
    Float32,
    Float64,
    Boolean,
    Utf8,
    LargeUtf8,
    Date32,
    Time64(TimeUnit),
    Timestamp(TimeUnit, Option<String>),
    Decimal64(u8, i8),
    Decimal128(u8, i8),
    Decimal256(u8, i8),
    Binary,
    FixedSizeBinary(i32),
}

impl ToTokens for DataType {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        tokens.extend(match self {
            Self::Int8 => quote!(DataType::Int8),
            Self::Int16 => quote!(DataType::Int16),
            Self::Int32 => quote!(DataType::Int32),
            Self::Int64 => quote!(DataType::Int64),
            Self::UInt8 => quote!(DataType::UInt8),
            Self::UInt16 => quote!(DataType::UInt16),
            Self::UInt32 => quote!(DataType::UInt32),
            Self::UInt64 => quote!(DataType::UInt64),
            Self::Float32 => quote!(DataType::Float32),
            Self::Float64 => quote!(DataType::Float64),
            Self::Boolean => quote!(DataType::Boolean),
            Self::Utf8 => quote!(DataType::Utf8),
            Self::LargeUtf8 => quote!(DataType::LargeUtf8),
            Self::Date32 => quote!(DataType::Date32),
            Self::Time64(unit) => quote!(DataType::Time64(#unit)),
            Self::Timestamp(unit, Some(tz)) => quote!(DataType::Timestamp(#unit, Some(#tz.into()))),
            Self::Timestamp(unit, None) => quote!(DataType::Timestamp(#unit, None)),
            Self::Decimal64(p, s) => quote!(DataType::Decimal64(#p, #s)),
            Self::Decimal128(p, s) => quote!(DataType::Decimal128(#p, #s)),
            Self::Decimal256(p, s) => quote!(DataType::Decimal256(#p, #s)),
            Self::Binary => quote!(DataType::Binary),
            Self::FixedSizeBinary(width) => quote!(DataType::FixedSizeBinary(#width)),
        });
    }
}

enum TimeUnit {
    Second,
    Millisecond,
    Microsecond,
    Nanosecond,
}

impl ToTokens for TimeUnit {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        tokens.extend(match self {
            Self::Second => quote!(TimeUnit::Second),
            Self::Millisecond => quote!(TimeUnit::Millisecond),
            Self::Microsecond => quote!(TimeUnit::Microsecond),
            Self::Nanosecond => quote!(TimeUnit::Nanosecond),
        });
    }
}
