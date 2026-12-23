//! The `app` attributes of `calimero-sdk`, re-exported there as `calimero_sdk::app` (and
//! `Record` from the prelude). Generated code names only SDK paths, through the name the app
//! depends on the SDK by (`calimero-sdk`, or a name it renamed it to; see `sdk`), so an app
//! depends on the SDK alone.
//!
//! Spec: [SDK macros](https://calimero-network.github.io/core/build/sdk-macros/).
//! Crate guide: [`crates/sdk-macros/AGENTS.md`](https://github.com/calimero-network/core/blob/master/crates/sdk-macros/AGENTS.md).

use proc_macro::TokenStream;
use syn::{parse_macro_input, DeriveInput, Item, ItemFn, ItemImpl, ItemStruct};

mod abi_type;
mod at_build;
mod logic;
mod payload;
mod record;
mod sdk;
mod state;
mod types;

fn emit(result: syn::Result<proc_macro2::TokenStream>) -> TokenStream {
    result.unwrap_or_else(syn::Error::into_compile_error).into()
}

/// The state root: `#[app::state(version = N)] pub struct App { tables and collections }`.
#[proc_macro_attribute]
pub fn state(args: TokenStream, input: TokenStream) -> TokenStream {
    let item = parse_macro_input!(input as ItemStruct);
    emit(state::expand(args.into(), &item))
}

/// The methods block: generates the `handle` export, argument decoding and the ABI.
#[proc_macro_attribute]
pub fn logic(args: TokenStream, input: TokenStream) -> TokenStream {
    if !args.is_empty() {
        return syn::Error::new(
            proc_macro2::Span::call_site(),
            "#[app::logic] takes no arguments",
        )
        .into_compile_error()
        .into();
    }
    let item = parse_macro_input!(input as ItemImpl);
    emit(logic::expand(item))
}

/// The app's error enum: the variant name is the error code, its fields the error's fields.
/// Every field is named: a tuple variant is a compile error.
#[proc_macro_attribute]
pub fn error(_args: TokenStream, input: TokenStream) -> TokenStream {
    let item = parse_macro_input!(input as Item);
    emit(payload::expand_item(payload::Payload::Error, &item))
}

/// The app's event enum: the variant name is the event name, its fields the event data.
/// Every field is named: a tuple variant, or a tuple struct, is a compile error.
#[proc_macro_attribute]
pub fn event(_args: TokenStream, input: TokenStream) -> TokenStream {
    let item = parse_macro_input!(input as Item);
    emit(payload::expand_item(payload::Payload::Event, &item))
}

/// A function `meroctl app build` runs once and keeps the memory of, so that no call pays for
/// it: `#[app::at_build] fn warm() { .. }`.
#[proc_macro_attribute]
pub fn at_build(args: TokenStream, input: TokenStream) -> TokenStream {
    let item = parse_macro_input!(input as ItemFn);
    emit(at_build::expand(&args.into(), &item))
}

/// A table record: `#[derive(Record)] #[table(key = "id", unique(..), index(..), count(..))]`.
#[proc_macro_derive(Record, attributes(table))]
pub fn derive_record(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    emit(record::expand(&input))
}

/// A serde struct's or enum's JSON shape for the ABI's `types`, read from its `#[serde(..)]`
/// attributes: `#[derive(Serialize, Deserialize, AbiType)]`. `#[abi(plain)]` on a field (or the
/// type) says its 64-bit integers and `Vec<u8>` travel as plain serde writes them: JSON numbers
/// (`u64_number`, `i64_number`) and arrays of numbers (`byte_list`), not the
/// decimal and base64url strings.
#[proc_macro_derive(AbiType, attributes(serde, abi))]
pub fn derive_abi_type(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    emit(abi_type::expand(&input))
}

macro_rules! method_attribute {
    ($($name:ident),*) => {$(
        /// A method attribute; read by `#[app::logic]`, an error anywhere else.
        #[proc_macro_attribute]
        pub fn $name(_args: TokenStream, input: TokenStream) -> TokenStream {
            let mut out: TokenStream = syn::Error::new(
                proc_macro2::Span::call_site(),
                concat!("`app::", stringify!($name), "` goes on a method inside `#[app::logic]`"),
            )
            .into_compile_error()
            .into();
            out.extend(input);
            out
        }
    )*};
}

method_attribute!(
    init,
    view,
    confirm,
    accepts_body,
    answers_stream,
    public,
    public_view,
    every,
    allow,
    compute,
    compute_result,
    job_delivery
);
