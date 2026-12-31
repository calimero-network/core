//! What a component may import, and how many memories it may define: the checks `prepare`
//! makes before it compiles anything.
//!
//! Interfaces are pinned to WASI 0.2.12 and `calimero:app` 1.1.1. An import of an older patch
//! of the same minor, or of any 1.0 patch but `rebuild`, links through wasmtime's semver
//! matching, so an app built before a patch or the 1.1 minor keeps installing and running.
//!
//! Spec: [What the host offers a cloud run](https://calimero-network.github.io/core/protocol/execution/#what-the-host-offers-a-cloud-run).

use calimero_app_host::PrepareError;
use calimero_app_wit::{allowed_imports, compute_allowed_imports, stubbed_imports, LAST_1_0_PATCH};
use wasmparser::Parser;
use wasmparser::Payload;

use crate::errors::compile_error;
use crate::{World, MAX_MEMORIES};

/// The interface families whose older patches are accepted, and the `major.minor.` of each.
const PATCHED: [(&str, &str); 2] = [("wasi:", "0.2."), ("calimero:app/", "1.1.")];
/// The earlier minor of `calimero:app` a component may still import, up to [`LAST_1_0_PATCH`].
const EARLIER_MINOR: &str = "1.0.";
/// The interface the 1.1 minor changed, so a component of the earlier minor cannot link it.
const REBUILD: &str = "calimero:app/rebuild";

/// Refuses the first import `world` does not allow.
pub(crate) fn check(world: World, component: &[u8]) -> Result<(), PrepareError> {
    let imports = calimero_app_build::imports_of(component).map_err(compile_error)?;
    match imports.into_iter().find(|i| !allowed(world, i)) {
        Some(forbidden) => Err(PrepareError::ForbiddenImport(forbidden)),
        None => Ok(()),
    }
}

/// Refuses a component whose core modules define more than [`MAX_MEMORIES`] linear memories.
pub(crate) fn check_memories(component: &[u8]) -> Result<(), PrepareError> {
    let memories = defined_memories(component)?;
    if memories > MAX_MEMORIES {
        return Err(PrepareError::Compile(format!(
            "component defines {memories} memories; at most {MAX_MEMORIES}"
        )));
    }
    Ok(())
}

/// An import is allowed if the engine's world or the refusing WASI stubs list it, or if it is
/// a WASI or `calimero:app` interface they list, at a patch of the same minor no newer than
/// the listed one, or a `calimero:app` interface other than `rebuild` at a 1.0 patch.
fn allowed(world: World, import: &str) -> bool {
    let world_imports = match world {
        World::App => allowed_imports(),
        World::Compute => compute_allowed_imports(),
    };
    let listed = || world_imports.iter().chain(stubbed_imports());
    if listed().any(|l| *l == import) {
        return true;
    }
    let Some((interface, version)) = import.split_once('@') else {
        return false;
    };
    let earlier = (interface.starts_with("calimero:app/"))
        .then(|| version.strip_prefix(EARLIER_MINOR)?.parse::<u32>().ok())
        .flatten();
    if let Some(patch) = earlier {
        return interface != REBUILD
            && patch <= LAST_1_0_PATCH
            && listed().any(|l| l.split_once('@').is_some_and(|(li, _)| li == interface));
    }
    let Some(patch) = patch_of(interface, version) else {
        return false;
    };
    listed().any(|l| {
        l.split_once('@').is_some_and(|(li, lv)| {
            li == interface && patch_of(li, lv).is_some_and(|max| patch <= max)
        })
    })
}

/// The patch number of a `wasi:*@0.2.<patch>` or `calimero:app/*@1.1.<patch>` version.
fn patch_of(interface: &str, version: &str) -> Option<u32> {
    let (_, minor) = PATCHED
        .iter()
        .find(|(prefix, _)| interface.starts_with(prefix))?;
    version.strip_prefix(minor)?.parse().ok()
}

/// Linear memories the component's core modules define, counted before compiling.
fn defined_memories(component: &[u8]) -> Result<usize, PrepareError> {
    let mut count = 0usize;
    for payload in Parser::new(0).parse_all(component) {
        if let Payload::MemorySection(section) = payload.map_err(compile_error)? {
            count = count.saturating_add(section.count() as usize);
        }
    }
    Ok(count)
}

#[cfg(test)]
mod tests;
