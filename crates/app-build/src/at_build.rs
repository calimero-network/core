//! Running an app's `#[app::at_build]` function at build time and keeping what it left in
//! memory, so that no call pays for it.
//!
//! ```text
//! component ── module exports calimero:at-build? ──no──▶ unchanged
//!                  │ yes
//!                  ▼
//!   instantiate the module alone, every import a trap ─▶ _initialize ─▶ calimero:at-build
//!                  │
//!                  ▼
//!   the module with that memory and those globals as its initial ones, in the same place
//! ```
//!
//! The function sees no import: no state, clock, randomness, caller or configuration can reach
//! what is kept, and the same component always comes out as the same bytes.

use eyre::Result as EyreResult;
use wasmparser::{ExternalKind, Parser, Payload};

#[cfg(feature = "at-build")]
use crate::snapshot::run_at_build;
use crate::wasm::map_modules;

/// The core export `#[app::at_build]` puts its function under.
pub(crate) const AT_BUILD: &str = "calimero:at-build";

/// The component with each module that exports [`AT_BUILD`] as that function left it; the same
/// bytes when none does.
pub(crate) fn apply(component: &[u8]) -> EyreResult<Vec<u8>> {
    map_modules(component, &|module| {
        exports(module, AT_BUILD)?
            .then(|| run_at_build(module))
            .transpose()
    })
}

pub(crate) fn exports(module: &[u8], name: &str) -> EyreResult<bool> {
    for payload in Parser::new(0).parse_all(module) {
        if let Payload::ExportSection(section) = payload? {
            for export in section {
                let export = export?;
                if export.name == name && export.kind == ExternalKind::Func {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

/// Refused rather than built without running it, which would only show as a slower app.
#[cfg(not(feature = "at-build"))]
fn run_at_build(_module: &[u8]) -> EyreResult<Vec<u8>> {
    eyre::bail!(
        "the app has an `#[app::at_build]` function: build it with `meroctl app build`, or turn \
         on calimero-app-build's `at-build` feature"
    )
}
