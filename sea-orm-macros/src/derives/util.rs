use heck::ToUpperCamelCase;
use proc_macro2::{Ident, Span, TokenStream};
use quote::quote;
use syn::{LitStr, PathArguments, TypePath, punctuated::Punctuated, token::Comma};

pub(crate) fn await_token() -> TokenStream {
    if cfg!(feature = "async") {
        quote!(.await)
    } else {
        quote!()
    }
}

pub(super) fn box_pin() -> Option<TokenStream> {
    cfg!(feature = "async").then(|| quote!(Box::pin))
}

pub(crate) fn async_body(body: TokenStream) -> TokenStream {
    if cfg!(feature = "async") {
        quote!(async move { #body })
    } else {
        body
    }
}

pub(crate) fn async_return_type(result: TokenStream, captures: Option<TokenStream>) -> TokenStream {
    if cfg!(feature = "async") {
        let captures = captures.map(|captures| quote!(+ use<#captures>));
        quote!(impl ::std::future::Future<Output = #result> #captures)
    } else {
        result
    }
}

pub(crate) fn clone_with_mixed_site_span(ident: &Ident) -> Ident {
    let mut ident = ident.clone();
    ident.set_span(Span::mixed_site());
    ident
}

pub(crate) struct RelationColumns {
    pub(crate) columns: Vec<Ident>,
    pub(crate) span: Span,
}

impl RelationColumns {
    /// Parse relation columns in a `from` or `to` attribute.
    /// For example:
    /// `cake_id` or `Column::CakeId` -> `CakeId`;
    /// `(user_id, post_id)` -> `UserId`, `PostId`.
    pub(crate) fn from_lit(lit: &LitStr) -> syn::Result<Self> {
        let paths = if lit.value().starts_with('(') {
            lit.parse_with(|input: syn::parse::ParseStream<'_>| {
                let content;
                syn::parenthesized!(content in input);
                content.parse_terminated(syn::Path::parse_mod_style, Comma)
            })?
        } else {
            let mut paths = Punctuated::new();
            paths.push(lit.parse()?);
            paths
        };
        if paths.is_empty() {
            return Err(syn::Error::new(lit.span(), "expected at least one column"));
        }

        let columns = paths
            .into_iter()
            .map(|path| {
                let Some(segment) = path.segments.last() else {
                    return Err(syn::Error::new_spanned(path, "expected column path"));
                };
                let name = segment.ident.to_string().to_upper_camel_case();
                parse_ident(&escape_rust_keyword(name), segment.ident.span())
            })
            .collect::<syn::Result<Vec<_>>>()?;

        Ok(Self {
            columns,
            span: lit.span(),
        })
    }
}

#[derive(Clone)]
pub(crate) struct Junction {
    pub(crate) module: Ident,
    pub(crate) source_relation: Option<Ident>,
    pub(crate) target_relation: Option<Ident>,
}

impl Junction {
    /// Parse the junction module and optional relation variant in a `via` attribute.
    /// For example: `post_tag` -> module `post_tag`;
    /// `cakes_bakers::Baker` -> module `cakes_bakers`, relation `Baker`.
    pub(crate) fn from_lit(lit: &LitStr) -> syn::Result<Self> {
        let path = lit.parse::<syn::Path>()?;
        if path.leading_colon.is_some()
            || path.segments.len() > 2
            || path
                .segments
                .iter()
                .any(|segment| !matches!(segment.arguments, PathArguments::None))
        {
            return Err(syn::Error::new(
                lit.span(),
                "`via` must be `junction` or `junction::Relation`",
            ));
        }

        let mut segments = path.segments.into_iter();
        let module = segments
            .next()
            .ok_or_else(|| syn::Error::new(lit.span(), "expected a junction module"))?
            .ident;
        let source_relation = segments.next().map(|segment| segment.ident);

        Ok(Self {
            module,
            source_relation,
            target_relation: None,
        })
    }

    pub(super) fn from_self_ref(via: &LitStr) -> syn::Result<Self> {
        let junction = Self::from_lit(via)?;
        if junction.source_relation.is_some() {
            return Err(syn::Error::new(
                via.span(),
                "`self_ref` via must name a junction entity",
            ));
        }

        Ok(junction)
    }

    pub(crate) fn from_many_to_many(
        via: &LitStr,
        from: Option<&LitStr>,
        to: Option<&LitStr>,
    ) -> syn::Result<Self> {
        let mut junction = Self::from_lit(via)?;
        if let Some(from) = from {
            if junction.source_relation.is_some() {
                return Err(syn::Error::new_spanned(
                    from,
                    "source relation already specified by `via`; use either `via = \"junction::Relation\"` or `from`",
                ));
            }
            junction.source_relation = Some(from.parse()?);
        }
        junction.target_relation = to.map(LitStr::parse).transpose()?;
        Ok(junction)
    }

    pub(crate) fn source_def(&self) -> TokenStream {
        if let Some(relation) = &self.source_relation {
            self.relation_def(relation)
        } else {
            let module = &self.module;
            quote!(<super::#module::Entity as sea_orm::Related<Entity>>::to())
        }
    }

    pub(crate) fn target_def(&self, entity: &TypePath, fallback: Option<&Ident>) -> TokenStream {
        if let Some(relation) = self.target_relation.as_ref().or(fallback) {
            self.relation_def(relation)
        } else {
            let module = &self.module;
            quote!(<super::#module::Entity as sea_orm::Related<#entity>>::to())
        }
    }

    fn relation_def(&self, relation: &Ident) -> TokenStream {
        let module = &self.module;
        quote!(sea_orm::RelationTrait::def(&super::#module::Relation::#relation))
    }
}

pub(super) fn parse_ident(name: &str, span: Span) -> syn::Result<Ident> {
    let mut ident = syn::parse_str::<Ident>(name).map_err(|err| syn::Error::new(span, err))?;
    ident.set_span(span);
    Ok(ident)
}

pub(crate) fn trim_starting_raw_identifier<T>(string: T) -> String
where
    T: ToString,
{
    string
        .to_string()
        .trim_start_matches(RAW_IDENTIFIER)
        .to_string()
}

pub(crate) fn escape_rust_keyword<T>(string: T) -> String
where
    T: ToString,
{
    let string = string.to_string();
    if RUST_KEYWORDS.iter().any(|s| s.eq(&string)) {
        format!("r#{string}")
    } else if RUST_SPECIAL_KEYWORDS.iter().any(|s| s.eq(&string)) {
        format!("{string}_")
    } else {
        string
    }
}

pub(crate) const RAW_IDENTIFIER: &str = "r#";

pub(crate) const RUST_KEYWORDS: [&str; 49] = [
    "as", "async", "await", "break", "const", "continue", "dyn", "else", "enum", "extern", "false",
    "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref",
    "return", "static", "struct", "super", "trait", "true", "type", "union", "unsafe", "use",
    "where", "while", "abstract", "become", "box", "do", "final", "macro", "override", "priv",
    "try", "typeof", "unsized", "virtual", "yield",
];

pub(crate) const RUST_SPECIAL_KEYWORDS: [&str; 3] = ["crate", "Self", "self"];

pub(crate) fn combine_error(acc: &mut Option<syn::Error>, error: syn::Error) {
    if let Some(acc) = acc {
        acc.combine(error);
    } else {
        *acc = Some(error)
    }
}
