use super::util::trim_starting_raw_identifier;
use proc_macro2::{Ident, TokenStream};
use quote::quote;
use syn::{Lit, LitStr, punctuated::Punctuated, token::Comma};

/// A table-level `#[sea_orm(index("name", on(..), unique, where = ..))]` attribute.
pub(super) struct TableIndexAttr {
    name: LitStr,
    columns: Punctuated<TableIndexColumn, Comma>,
    unique: bool,
    condition: Option<syn::Expr>,
}

struct TableIndexColumn {
    field: Ident,
    order: Option<Ident>,
}

impl syn::parse::Parse for TableIndexColumn {
    fn parse(input: syn::parse::ParseStream) -> syn::Result<Self> {
        let field = input.parse()?;
        let order = if input.peek(syn::token::Paren) {
            let options;
            syn::parenthesized!(options in input);
            let order: Ident = options.parse()?;
            if order != "asc" && order != "desc" {
                return Err(syn::Error::new(order.span(), "expected `asc` or `desc`"));
            }
            Some(order)
        } else {
            None
        };
        Ok(Self { field, order })
    }
}

impl TableIndexAttr {
    pub(super) fn parse(meta: &syn::meta::ParseNestedMeta) -> syn::Result<Self> {
        let content;
        syn::parenthesized!(content in meta.input);
        let name = content.parse::<LitStr>()?;
        content.parse::<Comma>()?;
        let mut columns = None;
        let mut unique = false;
        let mut condition = None;
        syn::parse::Parser::parse2(
            syn::meta::parser(|meta| {
                if meta.path.is_ident("on") {
                    if columns.is_some() {
                        return Err(meta.error("duplicate `on`"));
                    }
                    let fields;
                    syn::parenthesized!(fields in meta.input);
                    let parsed = fields
                        .parse_terminated(<TableIndexColumn as syn::parse::Parse>::parse, Comma)?;
                    if parsed.is_empty() {
                        return Err(meta.error("`on(..)` requires at least one column"));
                    }
                    columns = Some(parsed);
                } else if meta.path.is_ident("unique") {
                    if unique {
                        return Err(meta.error("duplicate `unique`"));
                    }
                    unique = true;
                } else if meta.path.is_ident("where") {
                    if condition.is_some() {
                        return Err(meta.error("duplicate `where`"));
                    }
                    condition = Some(meta.value()?.parse()?);
                } else {
                    return Err(meta.error("expected `on(..)`, `unique` or `where = ..`"));
                }
                Ok(())
            }),
            content.parse()?,
        )?;
        let columns = columns.ok_or_else(|| meta.error("`index(..)` requires `on(..)`"))?;
        Ok(Self {
            name,
            columns,
            unique,
            condition,
        })
    }

    pub(super) fn check_unique_name(&self, others: &[Self]) -> syn::Result<()> {
        if others.iter().any(|other| other.name == self.name) {
            return Err(syn::Error::new(
                self.name.span(),
                format!("duplicate index name `{}`", self.name.value()),
            ));
        }
        Ok(())
    }

    /// Expands into a named `IndexCreateStatement`; `Schema` sets the table.
    pub(super) fn expand(&self, field_columns: &[(String, Ident)]) -> syn::Result<TokenStream> {
        let mut cols = Vec::new();
        for column in &self.columns {
            let field = trim_starting_raw_identifier(column.field.to_string());
            let Some((_, variant)) = field_columns.iter().find(|(name, _)| *name == field) else {
                return Err(syn::Error::new(
                    column.field.span(),
                    format!("index column `{field}` is not a column of this entity"),
                ));
            };
            let col = match column.order.as_ref() {
                None => quote!(Column::#variant),
                Some(order) if order == "asc" => {
                    quote!((Column::#variant, sea_orm::sea_query::IndexOrder::Asc))
                }
                Some(_) => quote!((Column::#variant, sea_orm::sea_query::IndexOrder::Desc)),
            };
            cols.push(col);
        }
        let name = &self.name;
        let unique = self.unique.then(|| quote!(stmt.unique();));
        let condition = self.condition.as_ref().map(|condition| {
            let condition = match condition {
                syn::Expr::Lit(syn::ExprLit {
                    lit: Lit::Str(sql), ..
                }) => {
                    quote!(sea_orm::sea_query::Expr::cust(#sql))
                }
                expr => quote!(#expr),
            };
            quote! {
                sea_orm::sea_query::ConditionalStatement::cond_where(&mut stmt, #condition);
            }
        });
        Ok(quote! {{
            let mut stmt = sea_orm::sea_query::Index::create();
            stmt.name(#name);
            #( stmt.col(#cols); )*
            #unique
            #condition
            stmt
        }})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use syn::Attribute;

    // Invalid declarations must fail at the attribute, rather than generating a
    // different index or leaving schema sync without a stable index name.
    #[test]
    fn rejects_invalid_table_indexes() {
        for (attribute, expected) in [
            (quote!(#[sea_orm(index(on(id)))]), "expected string literal"),
            (quote!(#[sea_orm(index("idx"))]), "expected `,`"),
            (
                quote!(#[sea_orm(index("idx", unique))]),
                "requires `on(..)`",
            ),
            (
                quote!(#[sea_orm(index("idx", on()))]),
                "requires at least one column",
            ),
            (
                quote!(#[sea_orm(index("idx", on(missing)))]),
                "not a column of this entity",
            ),
            (
                quote!(#[sea_orm(index("idx", on(id(nulls_last))))]),
                "expected `asc` or `desc`",
            ),
            (
                quote!(#[sea_orm(index("idx", on(id(desc, nulls_last))))]),
                "unexpected token",
            ),
            (
                quote!(#[sea_orm(index("idx", on(id), on(id)))]),
                "duplicate `on`",
            ),
            (
                quote!(#[sea_orm(index("idx", on(id), unique, unique))]),
                "duplicate `unique`",
            ),
            (
                quote!(#[sea_orm(index("idx", on(id), where = "a", where = "b"))]),
                "duplicate `where`",
            ),
            (
                quote!(#[sea_orm(index("idx", on(id)), index("idx", on(id), unique))]),
                "duplicate index name `idx`",
            ),
        ] {
            let attribute: Attribute = syn::parse_quote!(#attribute);
            let mut indexes = Vec::new();
            let result = attribute.parse_nested_meta(|meta| {
                let index = TableIndexAttr::parse(&meta)?;
                index.check_unique_name(&indexes)?;
                index.expand(&[("id".into(), syn::parse_quote!(Id))])?;
                indexes.push(index);
                Ok(())
            });
            let error = result.unwrap_err().to_string();
            assert!(error.contains(expected), "{attribute:?}: {error}");
        }
    }
}
