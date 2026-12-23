//! `#[app::at_build]`: the exports `meroctl app build` looks for
//! ([Setup at build time](https://calimero-network.github.io/core/build/packaging-signing/#setup-at-build-time)).

use proc_macro2::TokenStream;
use quote::quote;
use syn::{ItemFn, ReturnType};

/// The function as written, under the core export the build runs. The component's constructors
/// go first and are marked as run there, or the first call would run them over what it kept.
pub fn expand(args: &TokenStream, item: &ItemFn) -> syn::Result<TokenStream> {
    let sig = &item.sig;
    let plain = args.is_empty()
        && sig.inputs.is_empty()
        && sig.generics.params.is_empty()
        && sig.asyncness.is_none()
        && matches!(sig.output, ReturnType::Default);
    if !plain {
        return Err(syn::Error::new_spanned(
            sig,
            "`#[app::at_build]` goes on a plain `fn warm() { .. }`: no arguments, no answer",
        ));
    }
    let name = &sig.ident;
    let sdk = crate::sdk::path();
    Ok(quote! {
        #item

        #[cfg(target_arch = "wasm32")]
        const _: () = {
            #[export_name = "calimero:at-build"]
            extern "C" fn at_build() {
                #sdk::__private::run_ctors_once();
                #name()
            }
        };
    })
}
