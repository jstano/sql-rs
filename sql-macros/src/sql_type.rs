//! `#[derive(SqlType)]`: newtypes and fieldless enums as column / parameter types.

use crate::{case, crate_path, rename_rule};
use proc_macro2::TokenStream;
use quote::quote;
use syn::ext::IdentExt;
use syn::{Data, DeriveInput, Fields, LitStr};

/// The integer representations an enum can use: Rust type and the `NullKind` of its NULL.
const INTS: &[(&str, &str)] = &[
    ("i16", "I16"),
    ("i32", "I32"),
    ("i64", "I64"),
    ("u32", "I64"),
];

pub fn expand(input: &DeriveInput) -> syn::Result<TokenStream> {
    if !input.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            &input.generics,
            "`SqlType` does not support generic types",
        ));
    }
    let mut krate: TokenStream = quote!(::sql_rs);
    let mut rename_all: Option<String> = None;
    let mut repr: Option<(String, proc_macro2::Span)> = None;
    for attr in &input.attrs {
        if attr.path().is_ident("sql") {
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("crate") {
                    let path: LitStr = meta.value()?.parse()?;
                    krate = crate_path(path, &meta)?;
                } else if meta.path.is_ident("rename_all") {
                    rename_all = Some(rename_rule(&meta)?);
                } else if meta.path.is_ident("repr") {
                    let lit: LitStr = meta.value()?.parse()?;
                    repr = Some((lit.value(), lit.span()));
                } else {
                    return Err(meta.error("unknown sql attribute"));
                }
                Ok(())
            })?;
        } else if attr.path().is_ident("repr") && repr.is_none() {
            // `#[repr(i32)]`: only the integer types this derive can store.
            let _ = attr.parse_nested_meta(|meta| {
                if let Some(id) = meta.path.get_ident() {
                    let id = id.to_string();
                    if INTS.iter().any(|(t, _)| *t == id) {
                        repr = Some((id, meta.path.span_or_default()));
                    }
                }
                Ok(())
            });
        }
    }

    match &input.data {
        Data::Struct(data) => {
            if repr.is_some() || rename_all.is_some() {
                return Err(syn::Error::new_spanned(
                    input,
                    "`repr` and `rename_all` apply to enums only",
                ));
            }
            newtype(input, data, &krate)
        }
        Data::Enum(data) => enum_type(input, data, &krate, rename_all, repr),
        Data::Union(_) => Err(syn::Error::new_spanned(
            input,
            "`SqlType` supports tuple structs with one field and fieldless enums",
        )),
    }
}

trait SpanOrDefault {
    fn span_or_default(&self) -> proc_macro2::Span;
}

impl SpanOrDefault for syn::Path {
    fn span_or_default(&self) -> proc_macro2::Span {
        syn::spanned::Spanned::span(self)
    }
}

fn newtype(
    input: &DeriveInput,
    data: &syn::DataStruct,
    krate: &TokenStream,
) -> syn::Result<TokenStream> {
    let name = &input.ident;
    let label = name.unraw().to_string();
    let inner = match &data.fields {
        Fields::Unnamed(f) if f.unnamed.len() == 1 => &f.unnamed[0].ty,
        _ => {
            return Err(syn::Error::new_spanned(
                input,
                "`SqlType` on a struct needs exactly one unnamed field (`struct UserId(i64);`)",
            ));
        }
    };
    Ok(quote! {
        impl ::core::convert::From<#name> for #krate::Value {
            fn from(v: #name) -> Self {
                <#krate::Value as ::core::convert::From<#inner>>::from(v.0)
            }
        }

        impl ::core::convert::TryFrom<#krate::Value> for #name {
            type Error = #krate::Error;

            fn try_from(value: #krate::Value) -> #krate::Result<Self> {
                <#inner as ::core::convert::TryFrom<#krate::Value>>::try_from(value)
                    .map(#name)
                    .map_err(|e| e.with_target(#label))
            }
        }

        impl #krate::ValueType for #name
        where
            #inner: #krate::ValueType,
        {
            const NULL: #krate::Value = <#inner as #krate::ValueType>::NULL;
        }
    })
}

fn enum_type(
    input: &DeriveInput,
    data: &syn::DataEnum,
    krate: &TokenStream,
    rename_all: Option<String>,
    repr: Option<(String, proc_macro2::Span)>,
) -> syn::Result<TokenStream> {
    let name = &input.ident;
    let label = name.unraw().to_string();
    if data.variants.is_empty() {
        return Err(syn::Error::new_spanned(input, "the enum has no variants"));
    }
    for v in &data.variants {
        if !matches!(v.fields, Fields::Unit) {
            return Err(syn::Error::new_spanned(
                v,
                "`SqlType` supports unit variants only",
            ));
        }
    }

    if let Some((repr, span)) = repr {
        let Some((_, kind)) = INTS.iter().find(|(t, _)| *t == repr) else {
            return Err(syn::Error::new(
                span,
                "unsupported repr; use one of i16, i32, i64, u32",
            ));
        };
        if rename_all.is_some() {
            return Err(syn::Error::new_spanned(
                input,
                "`rename_all` applies to text enums, not to `repr`",
            ));
        }
        let int: syn::Type = syn::parse_str(&repr).expect("integer type");
        let kind = syn::Ident::new(kind, proc_macro2::Span::call_site());
        let idents: Vec<_> = data.variants.iter().map(|v| &v.ident).collect();
        for v in &data.variants {
            if v.attrs.iter().any(|a| a.path().is_ident("sql")) {
                return Err(syn::Error::new_spanned(
                    v,
                    "variant attributes apply to text enums, not to `repr`",
                ));
            }
        }
        return Ok(quote! {
            impl ::core::convert::From<#name> for #krate::Value {
                fn from(v: #name) -> Self {
                    <#krate::Value as ::core::convert::From<#int>>::from(v as #int)
                }
            }

            impl ::core::convert::TryFrom<#krate::Value> for #name {
                type Error = #krate::Error;

                fn try_from(value: #krate::Value) -> #krate::Result<Self> {
                    let n = <i64 as ::core::convert::TryFrom<#krate::Value>>::try_from(value)
                        .map_err(|e| e.with_target(#label))?;
                    #(
                        if n == (#name::#idents as #int) as i64 {
                            return ::core::result::Result::Ok(#name::#idents);
                        }
                    )*
                    ::core::result::Result::Err(#krate::Error::conversion(
                        &#krate::Value::I64(n),
                        #label,
                    ))
                }
            }

            impl #krate::ValueType for #name {
                const NULL: #krate::Value = #krate::Value::TypedNull(#krate::NullKind::#kind);
            }
        });
    }

    let mut idents = Vec::new();
    let mut texts: Vec<String> = Vec::new();
    for v in &data.variants {
        let mut rename: Option<String> = None;
        for attr in v.attrs.iter().filter(|a| a.path().is_ident("sql")) {
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("rename") {
                    rename = Some(meta.value()?.parse::<LitStr>()?.value());
                    Ok(())
                } else {
                    Err(meta.error("unknown sql attribute"))
                }
            })?;
        }
        let plain = v.ident.unraw().to_string();
        let text = match (rename, &rename_all) {
            (Some(r), _) => r,
            (None, Some(rule)) => case::apply(rule, &plain).expect("rule was validated"),
            (None, None) => plain,
        };
        if texts.contains(&text) {
            return Err(syn::Error::new_spanned(
                v,
                format!("two variants map to the text {text:?}"),
            ));
        }
        idents.push(&v.ident);
        texts.push(text);
    }
    Ok(quote! {
        impl ::core::convert::From<#name> for #krate::Value {
            fn from(v: #name) -> Self {
                #krate::Value::Text(match v {
                    #(#name::#idents => #texts,)*
                }.to_string())
            }
        }

        impl ::core::convert::TryFrom<#krate::Value> for #name {
            type Error = #krate::Error;

            fn try_from(value: #krate::Value) -> #krate::Result<Self> {
                match &value {
                    #krate::Value::Text(s) => match s.as_str() {
                        #(#texts => ::core::result::Result::Ok(#name::#idents),)*
                        _ => ::core::result::Result::Err(
                            #krate::Error::conversion(&value, #label),
                        ),
                    },
                    other => ::core::result::Result::Err(
                        #krate::Error::conversion(other, #label),
                    ),
                }
            }
        }

        impl #krate::ValueType for #name {
            const NULL: #krate::Value = #krate::Value::TypedNull(#krate::NullKind::Text);
        }
    })
}
