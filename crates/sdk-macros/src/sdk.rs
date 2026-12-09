//! The SDK crate generated code names: the one the app depends on.
//!
//! An app depends on `calimero-sdk`, and may rename it (`sdk = { package = "calimero-sdk", .. }`).
//! Generated paths go through the name the app's manifest lists it under.

use proc_macro2::{Span, TokenStream};
use proc_macro_crate::{crate_name, FoundCrate};
use quote::quote;

/// The SDK's package name.
const PACKAGE: &str = "calimero-sdk";

/// The SDK's crate name, as `use` and paths write it.
const CRATE: &str = "calimero_sdk";

/// The crate name as code refers to it: the app's name for its SDK dependency, or the SDK's
/// own name inside the SDK (its tests and doctests; the SDK declares
/// `extern crate self as calimero_sdk`). An app that does not list it (its manifest
/// unreadable, say) gets `calimero_sdk`, whose error then names the missing dependency.
pub fn name() -> String {
    match crate_name(PACKAGE) {
        Ok(FoundCrate::Name(name)) => name,
        Ok(FoundCrate::Itself) | Err(_) => CRATE.to_owned(),
    }
}

/// Whether `ident` names the SDK in an attribute path (`<sdk>::app::view`): its own
/// name, or the app's name for its dependency.
pub fn is_sdk(ident: &str) -> bool {
    ident == CRATE || ident == name()
}

/// `::<sdk>`, to splice before a path: `quote!(#sdk::AppError)`.
pub fn path() -> TokenStream {
    let ident = syn::Ident::new(&name(), Span::call_site());
    quote!(::#ident)
}

/// `"::<sdk><rest>"`, for paths an attribute takes as a string (`serde(crate = ..)`,
/// `serde(with = ..)`).
pub fn string(rest: &str) -> String {
    format!("::{}{rest}", name())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sdk_names_itself_by_its_new_name() {
        // These unit tests run in the macros crate, which does not list the SDK: the fallback.
        assert_eq!(name(), "calimero_sdk");
        assert_eq!(string("::json::u64_str"), "::calimero_sdk::json::u64_str");
    }
}
