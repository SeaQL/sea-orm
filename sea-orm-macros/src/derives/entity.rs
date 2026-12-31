use super::{attributes::define_attrs, derive_iden::UnitStructIden};
use proc_macro2::{Ident, TokenStream};
use quote::{ToTokens, quote};
use syn::{Data, DataStruct, DeriveInput, Fields, LitStr};

define_attrs! { sea_orm =>
    struct EntityAttrs {
        model: Ident = Model,
        model_ex: Ident = Model,
        active_model: Ident = ActiveModel,
        active_model_ex: Ident = ActiveModel,
        column: Ident = Column,
        primary_key: Ident = PrimaryKey,
        relation: Ident = Relation,
        schema_name: Option<LitStr>,
        table_name: Option<LitStr>,
    }
}

pub(crate) struct DeriveEntity<'a> {
    ident: &'a Ident,
    attrs: EntityAttrs,
    /// Non-unit entities (e.g. dynamic table name) can't be registered statically.
    is_unit: bool,
}

impl<'a> TryFrom<&'a DeriveInput> for DeriveEntity<'a> {
    type Error = syn::Error;

    fn try_from(input: &'a DeriveInput) -> syn::Result<Self> {
        Ok(Self {
            ident: &input.ident,
            attrs: EntityAttrs::try_from(input.attrs.as_slice())?,
            is_unit: matches!(
                input.data,
                Data::Struct(DataStruct {
                    fields: Fields::Unit,
                    ..
                })
            ),
        })
    }
}

impl ToTokens for DeriveEntity<'_> {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        let ident = self.ident;
        let EntityAttrs {
            model,
            model_ex,
            active_model,
            active_model_ex,
            column,
            primary_key,
            relation,
            schema_name,
            table_name,
        } = &self.attrs;

        if let Some(table_name) = table_name {
            let schema_name = schema_name.as_ref().map(|schema| {
                quote! {
                    fn schema_name(&self) -> Option<&str> {
                        Some(#schema)
                    }
                }
            });
            tokens.extend(quote! {
                #[automatically_derived]
                impl sea_orm::entity::EntityName for #ident {
                    #schema_name

                    fn table_name(&self) -> &'static str {
                        #table_name
                    }
                }
            });
            UnitStructIden {
                ident,
                name: table_name.value(),
            }
            .to_tokens(tokens);
        } else {
            tokens.extend(quote! {
                #[automatically_derived]
                impl sea_orm::Iden for #ident {
                    fn unquoted(&self) -> &str {
                        <Self as sea_orm::IdenStatic>::as_str(self)
                    }
                }
            });
        }

        tokens.extend(quote! {
            #[automatically_derived]
            impl sea_orm::entity::EntityTrait for #ident {
                type Model = #model;

                type ModelEx = #model_ex;

                type ActiveModel = #active_model;

                type ActiveModelEx = #active_model_ex;

                type Column = #column;

                type PrimaryKey = #primary_key;

                type Relation = #relation;
            }

            #[automatically_derived]
            impl sea_orm::IdenStatic for #ident {
                fn as_str(&self) -> &'static str {
                    <Self as sea_orm::EntityName>::table_name(self)
                }
            }
        });

        if cfg!(feature = "entity-registry") && self.is_unit {
            tokens.extend(quote! {
                sea_orm::register_entity! {
                    sea_orm::EntityRegistry {
                        module_path: module_path!(),
                        schema_info: |schema| sea_orm::EntitySchemaInfo::new(Entity, schema),
                    }
                }
            });
        }
    }
}

#[cfg(test)]
mod test {
    use super::EntityAttrs;
    use syn::{Attribute, parse_quote};

    #[test]
    fn entity_options_can_be_split_across_attributes() {
        let attrs: [Attribute; 2] = [
            parse_quote!(#[sea_orm(table_name = "cake", model = Cake)]),
            parse_quote!(#[sea_orm(schema_name = "bakery", model_ex = CakeEx)]),
        ];
        let entity = EntityAttrs::try_from(attrs.as_slice()).unwrap();
        assert_eq!(entity.table_name.unwrap().value(), "cake");
        assert_eq!(entity.schema_name.unwrap().value(), "bakery");
        assert_eq!(entity.model, "Cake");
        assert_eq!(entity.model_ex, "CakeEx");
    }

    #[test]
    fn repeating_an_entity_option_is_rejected() {
        let same: [Attribute; 1] = [parse_quote!(#[sea_orm(model = Cake, model = Fruit)])];
        let separate: [Attribute; 2] = [
            parse_quote!(#[sea_orm(table_name = "cake")]),
            parse_quote!(#[sea_orm(table_name = "fruit")]),
        ];
        assert!(EntityAttrs::try_from(same.as_slice()).is_err());
        assert!(EntityAttrs::try_from(separate.as_slice()).is_err());
    }
}
