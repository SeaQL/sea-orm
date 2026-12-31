use super::{attributes::ParseAttr, model_schema::ModelField};
use proc_macro2::{Ident, TokenStream};
use quote::{ToTokens, quote};
use syn::{
    Expr, ExprLit, Lit, LitStr,
    ext::IdentExt,
    meta::ParseNestedMeta,
    parse::{Parse, ParseStream, Parser},
    punctuated::Punctuated,
    token::Comma,
};

/// A table-level `#[sea_orm(index("name", on(..), unique, where = ..))]` attribute.
pub(super) struct TableIndexAttr {
    name: String,
    columns: Punctuated<TableIndexColumn, Comma>,
    unique: bool,
    condition: Option<IndexCondition>,
}

impl TableIndexAttr {
    pub(super) fn parse(indexes: &mut Vec<Self>, meta: ParseNestedMeta<'_>) -> syn::Result<()> {
        let content;
        syn::parenthesized!(content in meta.input);
        let literal = content.parse::<LitStr>()?;
        let name = literal.value();
        if indexes.iter().any(|other| other.name == name) {
            return Err(syn::Error::new(
                literal.span(),
                format!("duplicate index name `{name}`"),
            ));
        }

        content.parse::<Comma>()?;
        let mut columns = None;
        let mut unique = false;
        let mut condition: Option<IndexCondition> = None;
        syn::meta::parser(|meta| {
            if meta.path.is_ident("on") {
                if columns.is_some() {
                    return Err(meta.error("duplicate `on`"));
                }
                let fields;
                syn::parenthesized!(fields in meta.input);
                let parsed = fields.parse_terminated(TableIndexColumn::parse, Comma)?;
                if parsed.is_empty() {
                    return Err(meta.error("`on(..)` requires at least one column"));
                }
                columns = Some(parsed);
            } else if meta.path.is_ident("unique") {
                unique.parse_attr(meta)?;
            } else if meta.path.is_ident("where") {
                condition.parse_attr(meta)?;
            } else {
                return Err(meta.error("expected `on(..)`, `unique` or `where = ..`"));
            }
            Ok(())
        })
        .parse2(content.parse()?)?;
        let columns = columns.ok_or_else(|| meta.error("`index(..)` requires `on(..)`"))?;

        indexes.push(Self {
            name,
            columns,
            unique,
            condition,
        });
        Ok(())
    }

    pub(super) fn resolve<'a>(
        &'a self,
        fields: &'a [ModelField<'_>],
    ) -> syn::Result<TableIndex<'a>> {
        let columns = self
            .columns
            .iter()
            .map(|column| {
                let field = column.field.unraw();
                let variant = fields
                    .iter()
                    .find(|f| f.ident.unraw() == field)
                    .and_then(|f| f.column.as_ref())
                    .ok_or_else(|| {
                        syn::Error::new(
                            column.field.span(),
                            format!("index column `{field}` is not a column of this entity"),
                        )
                    })?;
                Ok((variant, column.order))
            })
            .collect::<syn::Result<_>>()?;

        Ok(TableIndex {
            attr: self,
            columns,
        })
    }
}

struct TableIndexColumn {
    field: Ident,
    order: Option<IndexOrder>,
}

impl Parse for TableIndexColumn {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let field = input.parse()?;
        let order = if input.peek(syn::token::Paren) {
            let options;
            syn::parenthesized!(options in input);
            Some(options.parse()?)
        } else {
            None
        };
        Ok(Self { field, order })
    }
}

#[derive(Clone, Copy)]
enum IndexOrder {
    Asc,
    Desc,
}

impl Parse for IndexOrder {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let order: Ident = input.parse()?;
        if order == "asc" {
            Ok(Self::Asc)
        } else if order == "desc" {
            Ok(Self::Desc)
        } else {
            Err(syn::Error::new(order.span(), "expected `asc` or `desc`"))
        }
    }
}

enum IndexCondition {
    Sql(LitStr),
    Expr(Expr),
}

impl Parse for IndexCondition {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        Ok(match input.parse()? {
            Expr::Lit(ExprLit {
                lit: Lit::Str(sql), ..
            }) => Self::Sql(sql),
            expr => Self::Expr(expr),
        })
    }
}

impl ToTokens for IndexCondition {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        match self {
            Self::Sql(sql) => tokens.extend(quote!(sea_orm::sea_query::Expr::cust(#sql))),
            Self::Expr(expr) => expr.to_tokens(tokens),
        }
    }
}

pub(super) struct TableIndex<'a> {
    attr: &'a TableIndexAttr,
    columns: Vec<(&'a Ident, Option<IndexOrder>)>,
}

impl ToTokens for TableIndex<'_> {
    /// Expands into a named `IndexCreateStatement`; `Schema` sets the table.
    fn to_tokens(&self, tokens: &mut TokenStream) {
        let cols = self.columns.iter().map(|(variant, order)| match order {
            None => quote!(Column::#variant),
            Some(IndexOrder::Asc) => {
                quote!((Column::#variant, sea_orm::sea_query::IndexOrder::Asc))
            }
            Some(IndexOrder::Desc) => {
                quote!((Column::#variant, sea_orm::sea_query::IndexOrder::Desc))
            }
        });
        let name = &self.attr.name;
        let unique = self.attr.unique.then(|| quote!(stmt.unique();));
        let condition = self.attr.condition.as_ref().map(|condition| {
            quote! {
                sea_orm::sea_query::ConditionalStatement::cond_where(&mut stmt, #condition);
            }
        });
        tokens.extend(quote! {{
            let mut stmt = sea_orm::sea_query::Index::create();
            stmt.name(#name);
            #( stmt.col(#cols); )*
            #unique
            #condition
            stmt
        }});
    }
}

#[cfg(test)]
mod tests {
    use quote::quote;

    #[test]
    fn rejects_invalid_table_indexes() {
        for index in [
            quote!(index(on(id))),
            quote!(index("idx")),
            quote!(index("idx", unique)),
            quote!(index("idx", on())),
            quote!(index("idx", on(missing))),
            quote!(index("idx", on(ignored))),
            quote!(index("idx", on(id(nulls_last)))),
            quote!(index("idx", on(id(desc, nulls_last)))),
            quote!(index("idx", on(id), on(id))),
            quote!(index("idx", on(id), unique, unique)),
            quote!(index("idx", on(id), where = "a", where = "b")),
            quote!(index("idx", on(id)), index(r"idx", on(id), unique)),
        ] {
            let input = syn::parse_quote! {
                #[sea_orm(table_name = "post", #index)]
                struct Model {
                    #[sea_orm(primary_key)]
                    id: i32,
                    #[sea_orm(ignore)]
                    ignored: String,
                }
            };
            assert!(crate::expand_entity_model(&input).is_err(), "{index}");
        }
    }

    #[test]
    fn table_indexes_require_a_generated_entity_name() {
        let mut input = syn::parse_quote! {
            struct Model {
                #[sea_orm(primary_key)]
                id: i32,
            }
        };
        assert!(crate::expand_entity_model(&input).is_ok());
        input
            .attrs
            .push(syn::parse_quote!(#[sea_orm(index("idx", on(id)))]));
        assert!(crate::expand_entity_model(&input).is_err());
    }
}
