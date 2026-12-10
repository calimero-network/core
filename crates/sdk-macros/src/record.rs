//! `#[derive(Record)]` with `#[table(key = .., unique(..), index(..), count(..), search = [..])]`.
//!
//! The derive implements `calimero_sdk::Record` and serde for the struct: field names are
//! camelCase in both CBOR (stored values) and JSON (results); `u64`/`i64` fields are integers
//! in CBOR and decimal strings in JSON. `partition` is reserved and refused: an app keeps one
//! log for all its keys. It also implements `AbiType`: the record's JSON shape, for the ABI's
//! `types`.

use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote, quote_spanned};
use syn::meta::ParseNestedMeta;
use syn::punctuated::Punctuated;
use syn::{DeriveInput, Fields, Ident, LitStr, Token};

use crate::types::{abi_type, camel, canonical, check_wire, probe_slice, probes, wire, Wire};

/// A named set of fields, as written: `by_owner = ["owner", "name_key"]`.
struct FieldSet {
    name: String,
    fields: Vec<LitStr>,
}

#[derive(Default)]
struct TableAttr {
    key: Vec<LitStr>,
    unique: Vec<FieldSet>,
    index: Vec<FieldSet>,
    count: Vec<FieldSet>,
    /// Text fields the host indexes for full-text search.
    search: Vec<LitStr>,
}

/// `"a"` or `["a", "b"]`.
fn field_list(meta: &ParseNestedMeta<'_>) -> syn::Result<Vec<LitStr>> {
    let value = meta.value()?;
    if value.peek(syn::token::Bracket) {
        let content;
        let _ = syn::bracketed!(content in value);
        let list = Punctuated::<LitStr, Token![,]>::parse_terminated(&content)?;
        return Ok(list.into_iter().collect());
    }
    Ok(vec![value.parse()?])
}

fn field_sets(meta: &ParseNestedMeta<'_>, into: &mut Vec<FieldSet>) -> syn::Result<()> {
    meta.parse_nested_meta(|inner| {
        let Some(ident) = inner.path.get_ident() else {
            return Err(inner.error("expected `name = [\"field\", ..]`"));
        };
        let fields = field_list(&inner)?;
        if fields.is_empty() {
            return Err(inner.error("a field set names at least one field"));
        }
        into.push(FieldSet {
            name: camel(&ident.to_string()),
            fields,
        });
        Ok(())
    })
}

fn parse_table(input: &DeriveInput) -> syn::Result<TableAttr> {
    let mut table = TableAttr::default();
    let mut seen = false;
    for attr in input.attrs.iter().filter(|a| a.path().is_ident("table")) {
        seen = true;
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("key") {
                table.key = field_list(&meta)?;
                Ok(())
            } else if meta.path.is_ident("unique") {
                field_sets(&meta, &mut table.unique)
            } else if meta.path.is_ident("index") {
                field_sets(&meta, &mut table.index)
            } else if meta.path.is_ident("count") {
                field_sets(&meta, &mut table.count)
            } else if meta.path.is_ident("search") {
                table.search = field_list(&meta)?;
                Ok(())
            } else if meta.path.is_ident("partition") {
                Err(meta.error("partition is reserved: an app keeps one log for all its keys"))
            } else {
                Err(meta.error("expected `key`, `unique`, `index`, `count` or `search`"))
            }
        })?;
    }
    if !seen || table.key.is_empty() {
        return Err(syn::Error::new_spanned(
            &input.ident,
            "a record needs `#[table(key = \"field\")]`",
        ));
    }
    Ok(table)
}

pub fn expand(input: &DeriveInput) -> syn::Result<TokenStream> {
    let sdk = crate::sdk::path();
    let serde_crate = crate::sdk::string("::__private::serde");
    let table = parse_table(input)?;
    if !input.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            &input.generics,
            "records take no generics",
        ));
    }
    let syn::Data::Struct(data) = &input.data else {
        return Err(syn::Error::new_spanned(
            &input.ident,
            "a record is a struct",
        ));
    };
    let Fields::Named(named) = &data.fields else {
        return Err(syn::Error::new_spanned(
            &input.ident,
            "a record has named fields",
        ));
    };
    let fields: Vec<(Ident, &syn::Type)> = named
        .named
        .iter()
        // SAFETY: guaranteed by `Fields::Named`, whose fields all have identifiers.
        .map(|f| (f.ident.clone().expect("named field"), &f.ty))
        .collect();

    for (ident, ty) in fields.iter() {
        check_wire(ty).map_err(|e| syn::Error::new(e.span(), format!("field `{ident}`: {e}")))?;
    }

    // Every listed field must exist; lists use Rust names, the trait uses camelCase.
    let resolve = |lit: &LitStr| -> syn::Result<String> {
        let wanted = lit.value();
        if fields.iter().any(|(ident, _)| *ident == wanted) {
            Ok(camel(&wanted))
        } else {
            Err(syn::Error::new(lit.span(), format!("no field `{wanted}`")))
        }
    };
    let key = table
        .key
        .iter()
        .map(resolve)
        .collect::<syn::Result<Vec<_>>>()?;
    let sets = |sets: &[FieldSet]| -> syn::Result<TokenStream> {
        let mut out = Vec::new();
        for set in sets {
            let name = &set.name;
            let list = set
                .fields
                .iter()
                .map(resolve)
                .collect::<syn::Result<Vec<_>>>()?;
            out.push(quote! { (#name, &[#(#list),*]) });
        }
        Ok(quote! { &[#(#out),*] })
    };
    let search = table
        .search
        .iter()
        .map(resolve)
        .collect::<syn::Result<Vec<_>>>()?;
    // The same list as JSON, for the state ABI's `search` (joined at compile time).
    let search_json = format!(
        "[{}]",
        search
            .iter()
            .map(|f| format!("\"{f}\""))
            .collect::<Vec<_>>()
            .join(",")
    );
    // Spelled at the attribute's span: a lint ignores code a derive expands under its own span.
    let search_warning = table.search.first().map(|field| {
        let span = field.span();
        let krate = Ident::new(&crate::sdk::name(), span);
        quote_spanned! { span => const _: () = ::#krate::search::TABLE_SEARCH; }
    });
    let unique = sets(&table.unique)?;
    let index = sets(&table.index)?;
    let count = sets(&table.count)?;

    let name = &input.ident;
    // Only the fields that are part of a key (the record key, a unique constraint, an index,
    // a count) need `ToKeyPart`; every other field is just stored, so it may be any value:
    // a list, a float, a nested struct, a `BlobRef`.
    let mut keyed: std::collections::BTreeSet<String> = key.iter().cloned().collect();
    for set in table.unique.iter().chain(&table.index).chain(&table.count) {
        for lit in &set.fields {
            let _new = keyed.insert(resolve(lit)?);
        }
    }
    let arms = fields
        .iter()
        .filter(|(ident, _)| keyed.contains(&camel(&ident.to_string())))
        .map(|(ident, _)| {
            let key = camel(&ident.to_string());
            quote! { #key => #sdk::ToKeyPart::to_key_part(&self.#ident) }
        });

    let ser_fields = fields.iter().map(|(ident, ty)| {
        let rename = camel(&ident.to_string());
        match wire(ty) {
            // Bytes are borrowed (the helpers are generic over `AsRef<[u8]>`).
            Some(w @ Wire::Bytes) => {
                let with = w.auto_module();
                quote! { #[serde(rename = #rename, with = #with)] #ident: &'__rec #ty }
            }
            Some(w @ Wire::OptBytes) => {
                let with = w.auto_module();
                quote! {
                    #[serde(rename = #rename, with = #with)]
                    #ident: ::core::option::Option<&'__rec [u8]>
                }
            }
            // 64-bit integers are copied.
            Some(w) => {
                let with = w.auto_module();
                quote! { #[serde(rename = #rename, with = #with)] #ident: #ty }
            }
            None => quote! { #[serde(rename = #rename)] #ident: &'__rec #ty },
        }
    });
    let ser_values = fields.iter().map(|(ident, ty)| match wire(ty) {
        Some(Wire::Bytes) | None => quote! { #ident: &self.#ident },
        Some(Wire::OptBytes) => quote! { #ident: self.#ident.as_deref() },
        Some(_) => quote! { #ident: self.#ident },
    });
    let de_fields = fields.iter().map(|(ident, ty)| {
        let rename = camel(&ident.to_string());
        match wire(ty) {
            Some(int) if int.is_option() => {
                let with = int.auto_module();
                quote! { #[serde(rename = #rename, default, with = #with)] #ident: #ty }
            }
            Some(int) => {
                let with = int.auto_module();
                quote! { #[serde(rename = #rename, with = #with)] #ident: #ty }
            }
            None => quote! { #[serde(rename = #rename)] #ident: #ty },
        }
    });
    let idents: Vec<&Ident> = fields.iter().map(|(ident, _)| ident).collect();
    let abi_type_impl = abi_type_impl(name, &fields);
    let ser = format_ident!("__{}Ser", name, span = Span::call_site());
    let de = format_ident!("__{}De", name, span = Span::call_site());

    Ok(quote! {
        impl #sdk::Record for #name {
            const KEY: &'static [&'static str] = &[#(#key),*];
            const UNIQUE: &'static [#sdk::table::FieldSet] = #unique;
            const INDEXES: &'static [#sdk::table::FieldSet] = #index;
            const COUNTS: &'static [#sdk::table::FieldSet] = #count;
            const SEARCH: &'static [&'static str] = &[#(#search),*];
            const SEARCH_JSON: &'static str = #search_json;

            fn key_parts(&self, fields: &[&str]) -> ::std::vec::Vec<#sdk::KeyPart> {
                fields
                    .iter()
                    .map(|f| match *f {
                        #(#arms,)*
                        // SAFETY: guaranteed by the derive: tables pass only the field lists
                        // above, each checked against the struct at compile time.
                        other => ::core::panic!("record has no field `{}`", other),
                    })
                    .collect()
            }
        }

        #abi_type_impl

        #search_warning

        const _: () = {
            use #sdk::__private::serde;

            #[derive(serde::Serialize)]
            #[serde(crate = #serde_crate)]
            struct #ser<'__rec> {
                #(#ser_fields,)*
                #[serde(skip)]
                __marker: ::core::marker::PhantomData<&'__rec ()>,
            }

            #[derive(serde::Deserialize)]
            #[serde(crate = #serde_crate)]
            struct #de {
                #(#de_fields,)*
            }

            impl serde::Serialize for #name {
                fn serialize<S: serde::Serializer>(&self, s: S) -> ::core::result::Result<S::Ok, S::Error> {
                    #ser { #(#ser_values,)* __marker: ::core::marker::PhantomData }.serialize(s)
                }
            }

            impl<'de> serde::Deserialize<'de> for #name {
                fn deserialize<D: serde::Deserializer<'de>>(d: D) -> ::core::result::Result<Self, D::Error> {
                    let #de { #(#idents),* } = #de::deserialize(d)?;
                    ::core::result::Result::Ok(Self { #(#idents),* })
                }
            }
        };
    })
}

/// `AbiType` for a record: every field, camelCase, typed as the ABI spells it (the record's
/// JSON writes `u64`/`i64` as decimal strings and bytes as base64url, as the ABI types say).
fn abi_type_impl(name: &Ident, fields: &[(Ident, &syn::Type)]) -> TokenStream {
    let sdk = crate::sdk::path();
    let list: Vec<serde_json::Value> = fields
        .iter()
        .map(|(ident, ty)| serde_json::json!([camel(&ident.to_string()), abi_type(ty)]))
        .collect();
    let shape = canonical(&serde_json::json!({ "kind": "record", "fields": list }));
    let skip = [name.clone()];
    let deps: Vec<TokenStream> = fields
        .iter()
        .flat_map(|(_, ty)| probes(ty, &skip, &[]))
        .collect();
    let deps = probe_slice(&deps);
    let key = name.to_string();
    quote! {
        impl #sdk::abi::AbiType for #name {
            const DEF: &'static #sdk::abi::TypeDef = &#sdk::abi::TypeDef {
                name: #key,
                shape: #shape,
                deps: #deps,
            };
        }
    }
}
