use proc_macro2::{Span, TokenStream};
use quote::{ToTokens, quote};
use syn::{
    Ident, LitStr, Token,
    parse::{Parse, ParseStream},
};

pub(crate) struct RawSql {
    backend: Ident,
    builder: Ident,
    sql_string: LitStr,
}

impl Parse for RawSql {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let backend: Ident = input.parse()?;
        input.parse::<Token![,]>()?;
        let sql_string = input.parse()?;

        let builder = if backend == "MySql" {
            "MysqlQueryBuilder"
        } else if backend == "Postgres" {
            "PostgresQueryBuilder"
        } else if backend == "Sqlite" {
            "SqliteQueryBuilder"
        } else {
            return Err(syn::Error::new(
                backend.span(),
                format!("unsupported backend `{backend}`. Use `MySql`, `Postgres`, or `Sqlite`"),
            ));
        };

        Ok(Self {
            backend,
            builder: Ident::new(builder, Span::call_site()),
            sql_string,
        })
    }
}

impl ToTokens for RawSql {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        let Self {
            backend,
            builder,
            sql_string,
        } = self;
        tokens.extend(quote! {{
            use sea_orm::sea_query;

            let query = sea_query::raw_query!(#builder, #sql_string);
            sea_orm::Statement {
                sql: query.sql,
                values: Some(query.values),
                db_backend: sea_orm::DbBackend::#backend,
            }
        }});
    }
}
