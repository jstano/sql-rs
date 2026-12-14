//! Derive macros for sql-rs: `#[derive(FromRow)]` and `#[derive(IntoParams)]`.
//!
//! Field attributes (`#[sql(...)]`):
//! * `rename = "column"` – use a different column / parameter name;
//! * `skip` – ignore the field (`FromRow` fills it with `Default::default()`).
//!
//! Container attribute: `#[sql(crate = "path")]` – the path of the crate that defines
//! the traits (default `::sql_rs`).

use proc_macro::TokenStream;
use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::{Data, DeriveInput, Fields, LitStr, parse_macro_input};

struct Field {
    ident: syn::Ident,
    name: String,
    skip: bool,
}

struct Parsed {
    krate: TokenStream2,
    fields: Vec<Field>,
}

fn parse(input: &DeriveInput) -> syn::Result<Parsed> {
    let mut krate: TokenStream2 = quote!(::sql_rs);
    for attr in input.attrs.iter().filter(|a| a.path().is_ident("sql")) {
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("crate") {
                let path: LitStr = meta.value()?.parse()?;
                krate = path
                    .value()
                    .parse()
                    .map_err(|_| meta.error("invalid crate path"))?;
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
        let mut name = ident.to_string();
        let mut skip = false;
        for attr in field.attrs.iter().filter(|a| a.path().is_ident("sql")) {
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("rename") {
                    name = meta.value()?.parse::<LitStr>()?.value();
                    Ok(())
                } else if meta.path.is_ident("skip") {
                    skip = true;
                    Ok(())
                } else {
                    Err(meta.error("unknown sql attribute"))
                }
            })?;
        }
        fields.push(Field { ident, name, skip });
    }
    Ok(Parsed { krate, fields })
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
    let inits = fields.iter().map(|f| {
        let ident = &f.ident;
        if f.skip {
            quote!(#ident: ::core::default::Default::default())
        } else {
            let column = &f.name;
            quote!(#ident: row.take(#column)?)
        }
    });
    let names = fields.iter().filter(|f| !f.skip).map(|f| &f.name);
    let mut slot = 0usize;
    let planned = fields.iter().map(|f| {
        let ident = &f.ident;
        if f.skip {
            quote!(#ident: ::core::default::Default::default())
        } else {
            let column = &f.name;
            let i = slot;
            slot += 1;
            quote!(#ident: row.take_planned(plan, #i, #column)?)
        }
    });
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
    let inserts = fields.iter().filter(|f| !f.skip).map(|f| {
        let ident = &f.ident;
        let column = &f.name;
        quote!(params.insert(#column, self.#ident);)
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
