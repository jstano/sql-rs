//! Derive macros for sql-rs: `#[derive(FromRow)]`, `#[derive(IntoParams)]` and
//! `#[derive(SqlType)]`.
//!
//! # `FromRow` and `IntoParams`
//!
//! Container attributes (`#[sql(...)]` on the struct):
//! * `rename_all = "rule"` - name every column / parameter from its field name by
//!   `lowercase`, `UPPERCASE`, `snake_case`, `SCREAMING_SNAKE_CASE`, `camelCase`,
//!   `PascalCase`, `kebab-case` or `SCREAMING-KEBAB-CASE` (a field's own `rename` wins);
//! * `crate = "path"` - the path of the crate that defines the traits (default
//!   `::sql_rs`).
//!
//! Field attributes:
//! * `rename = "column"` - use a different column / parameter name;
//! * `skip` - ignore the field (`FromRow` fills it with `Default::default()`);
//! * `default` - `FromRow` only: use `Default::default()` when the result has no such
//!   column. A column that is present but NULL is not "missing": it converts as usual
//!   (so `None` for an `Option`, an error otherwise);
//! * `flatten` - the field's type has its own `FromRow` / `IntoParams`, which reads (or
//!   binds) its fields from (to) the same row (parameter set) as this struct. The nested
//!   type resolves its columns through its own sub-plan of the query's column plan, so
//!   the fast path stays correct when the columns change. Two flattened types that read
//!   the same column name do not both get it (`FromRow` moves values out of the row);
//! * `try_from = "Type"` - `FromRow` only: read the column as `Type`, then convert with
//!   `TryFrom<Type>` into the field's type. A failed conversion is reported as an
//!   `Error::Conversion` naming the column (the cause is dropped, like every other
//!   conversion error, so values never end up in messages).
//!
//! `default`, `try_from` and the `FromRow`-only attributes are ignored by `IntoParams`.
//!
//! # `SqlType`
//!
//! `#[derive(SqlType)]` makes a newtype or a fieldless enum usable as a column and a
//! parameter: it implements `From<T> for Value`, `TryFrom<Value> for T` and `ValueType`
//! (so `None::<T>` binds as a typed NULL of the underlying SQL type).
//! * a one-field tuple struct delegates to the inner type;
//! * an enum is stored as text (the variant name, or its `rename`) unless it has
//!   `#[sql(repr = "i16" | "i32" | "i64" | "u32")]` or a matching `#[repr(..)]`, when it
//!   is stored as that integer (the discriminant). Any integer value that is not a
//!   variant's discriminant, and any unknown text, fails with an `Error::Conversion` that
//!   names the enum and the kind of the value, never its contents.
//!
//! Enum attributes: `rename_all`, `repr`, `crate`; variant attribute: `rename`
//! (text enums only).

mod case;
mod sql_type;

use proc_macro::TokenStream;
use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::ext::IdentExt;
use syn::{Data, DeriveInput, Fields, LitStr, Type, parse_macro_input};

enum Kind {
    Plain,
    Skip,
    Flatten,
    TryFrom(Box<Type>),
}

struct Field {
    ident: syn::Ident,
    ty: Type,
    name: String,
    kind: Kind,
    default: bool,
}

struct Parsed {
    krate: TokenStream2,
    fields: Vec<Field>,
}

pub(crate) fn crate_path(
    lit: LitStr,
    meta: &syn::meta::ParseNestedMeta,
) -> syn::Result<TokenStream2> {
    lit.value()
        .parse()
        .map_err(|_| meta.error("invalid crate path"))
}

pub(crate) fn rename_rule(meta: &syn::meta::ParseNestedMeta) -> syn::Result<String> {
    let lit: LitStr = meta.value()?.parse()?;
    let rule = lit.value();
    if case::apply(&rule, "x").is_none() {
        return Err(syn::Error::new_spanned(
            lit,
            format!("unknown rename_all rule; use one of: {}", case::RULES),
        ));
    }
    Ok(rule)
}

fn parse(input: &DeriveInput) -> syn::Result<Parsed> {
    let mut krate: TokenStream2 = quote!(::sql_rs);
    let mut rename_all: Option<String> = None;
    for attr in input.attrs.iter().filter(|a| a.path().is_ident("sql")) {
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("crate") {
                let path: LitStr = meta.value()?.parse()?;
                krate = crate_path(path, &meta)?;
                Ok(())
            } else if meta.path.is_ident("rename_all") {
                rename_all = Some(rename_rule(&meta)?);
                Ok(())
            } else {
                Err(meta.error("unknown sql attribute"))
            }
        })?;
    }

    let Data::Struct(data) = &input.data else {
        return Err(syn::Error::new_spanned(
            input,
            "only structs with named fields are supported",
        ));
    };
    let Fields::Named(named) = &data.fields else {
        return Err(syn::Error::new_spanned(
            input,
            "only structs with named fields are supported",
        ));
    };

    let mut fields = Vec::new();
    for field in &named.named {
        let ident = field.ident.clone().expect("named field");
        let plain = ident.unraw().to_string();
        let mut rename: Option<String> = None;
        let mut skip = false;
        let mut flatten = false;
        let mut default = false;
        let mut try_from: Option<Type> = None;
        for attr in field.attrs.iter().filter(|a| a.path().is_ident("sql")) {
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("rename") {
                    rename = Some(meta.value()?.parse::<LitStr>()?.value());
                } else if meta.path.is_ident("skip") {
                    skip = true;
                } else if meta.path.is_ident("flatten") {
                    flatten = true;
                } else if meta.path.is_ident("default") {
                    default = true;
                } else if meta.path.is_ident("try_from") {
                    try_from = Some(meta.value()?.parse::<LitStr>()?.parse::<Type>()?);
                } else {
                    return Err(meta.error("unknown sql attribute"));
                }
                Ok(())
            })?;
        }
        if flatten && (skip || default || rename.is_some() || try_from.is_some()) {
            return Err(syn::Error::new_spanned(
                field,
                "`flatten` cannot be combined with skip, default, rename or try_from",
            ));
        }
        if skip && (default || try_from.is_some()) {
            return Err(syn::Error::new_spanned(
                field,
                "`skip` cannot be combined with default or try_from",
            ));
        }
        let name = match (rename, &rename_all) {
            (Some(r), _) => r,
            (None, Some(rule)) => case::apply(rule, &plain).expect("rule was validated"),
            (None, None) => plain,
        };
        let kind = if skip {
            Kind::Skip
        } else if flatten {
            Kind::Flatten
        } else if let Some(t) = try_from {
            Kind::TryFrom(Box::new(t))
        } else {
            Kind::Plain
        };
        fields.push(Field {
            ident,
            ty: field.ty.clone(),
            name,
            kind,
            default,
        });
    }
    Ok(Parsed { krate, fields })
}

/// The type as written, for error messages (`Vec<u8>`, not `Vec < u8 >`).
fn type_text(ty: &Type) -> String {
    quote!(#ty)
        .to_string()
        .replace(" :: ", "::")
        .replace(" < ", "<")
        .replace("< ", "<")
        .replace(" >", ">")
        .replace(" ,", ",")
}

#[proc_macro_derive(FromRow, attributes(sql))]
pub fn derive_from_row(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    match parse(&input) {
        Ok(parsed) => from_row(&input, parsed).into(),
        Err(e) => e.to_compile_error().into(),
    }
}

fn from_row(input: &DeriveInput, Parsed { krate, fields }: Parsed) -> TokenStream2 {
    let name = &input.ident;
    let (impl_generics, ty_generics, where_clause) = input.generics.split_for_impl();
    let mut flat = 0usize;
    let mut slot = 0usize;
    let mut inits = Vec::new();
    let mut planned = Vec::new();
    for f in &fields {
        let ident = &f.ident;
        let column = &f.name;
        let ty = &f.ty;
        let (raw_ty, post) = match &f.kind {
            Kind::TryFrom(from) => {
                let source = type_text(from);
                let target = type_text(ty);
                (
                    quote!(#from),
                    quote! {
                        .and_then(|raw| {
                            <#ty as ::core::convert::TryFrom<#from>>::try_from(raw).map_err(|_| {
                                #krate::Error::Conversion {
                                    column: ::core::option::Option::Some(#column.to_string()),
                                    from: #source.to_string(),
                                    to: #target,
                                }
                            })
                        })
                    },
                )
            }
            _ => (quote!(#ty), quote!()),
        };
        let wrap = |read: TokenStream2| -> TokenStream2 {
            let result = quote!(#read #post);
            if f.default {
                quote! {
                    match #result {
                        ::core::result::Result::Err(#krate::Error::NoSuchColumn(_)) => {
                            ::core::default::Default::default()
                        }
                        other => other?,
                    }
                }
            } else {
                quote!(#result?)
            }
        };
        match f.kind {
            Kind::Skip => {
                let d = quote!(#ident: ::core::default::Default::default());
                inits.push(d.clone());
                planned.push(d);
            }
            Kind::Flatten => {
                inits.push(quote!(#ident: <#ty as #krate::FromRow>::from_row(row)?));
                let n = flat;
                flat += 1;
                planned.push(quote! {
                    #ident: <#ty as #krate::FromRow>::from_row_planned(row, plan.child(#n))?
                });
            }
            _ => {
                let value = wrap(quote!(row.take::<#raw_ty>(#column)));
                inits.push(quote!(#ident: #value));
                let i = slot;
                slot += 1;
                let value = wrap(quote!(row.take_planned::<#raw_ty>(plan, #i, #column)));
                planned.push(quote!(#ident: #value));
            }
        }
    }
    let names = fields
        .iter()
        .filter(|f| matches!(f.kind, Kind::Plain | Kind::TryFrom(_)))
        .map(|f| &f.name);
    quote! {
        impl #impl_generics #krate::FromRow for #name #ty_generics #where_clause {
            fn from_row(row: &mut #krate::Row) -> #krate::Result<Self> {
                ::core::result::Result::Ok(Self { #(#inits),* })
            }

            fn from_row_planned(
                row: &mut #krate::Row,
                plan: &mut #krate::ColumnPlan,
            ) -> #krate::Result<Self> {
                plan.prepare(row, &[#(#names),*]);
                ::core::result::Result::Ok(Self { #(#planned),* })
            }
        }
    }
}

#[proc_macro_derive(IntoParams, attributes(sql))]
pub fn derive_into_params(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    match parse(&input) {
        Ok(parsed) => into_params(&input, parsed).into(),
        Err(e) => e.to_compile_error().into(),
    }
}

fn into_params(input: &DeriveInput, Parsed { krate, fields }: Parsed) -> TokenStream2 {
    let name = &input.ident;
    let (impl_generics, ty_generics, where_clause) = input.generics.split_for_impl();
    let inserts = fields.iter().filter_map(|f| {
        let ident = &f.ident;
        let column = &f.name;
        match f.kind {
            Kind::Skip => None,
            Kind::Flatten => {
                Some(quote!(params.extend(#krate::IntoParams::into_params(self.#ident));))
            }
            _ => Some(quote!(params.insert(#column, self.#ident);)),
        }
    });
    quote! {
        impl #impl_generics #krate::IntoParams for #name #ty_generics #where_clause {
            fn into_params(self) -> #krate::Params {
                let mut params = #krate::Params::new();
                #(#inserts)*
                params
            }
        }
    }
}

#[proc_macro_derive(SqlType, attributes(sql))]
pub fn derive_sql_type(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    match sql_type::expand(&input) {
        Ok(t) => t.into(),
        Err(e) => e.to_compile_error().into(),
    }
}
