//! Releases built on a WIT minor this build does not link: a declared hard cutover, so a
//! test of "every release upgrades" skips them instead of failing on a component that cannot load.

use calimero_app_host::PrepareError;
use calimero_app_wit::WORLD;

/// Whether `import` names a `calimero:app` interface at a WIT minor other than `world`'s.
fn is_unlinked_wit(import: &str, world: &str) -> bool {
    let minor = |version: &str| version.splitn(3, '.').take(2).collect::<Vec<_>>().join(".");
    let (Some((name, version)), Some((_, linked))) =
        (import.split_once('@'), world.rsplit_once('@'))
    else {
        return false;
    };
    name.starts_with("calimero:app/") && minor(version) != minor(linked)
}

/// Whether the release `version`, whose component is `component`, imports `calimero:app` at a
/// WIT minor this build does not link; reports the skip on stderr when it does.
#[must_use]
pub fn skip_unlinked_release(version: &str, component: &[u8]) -> bool {
    let Err(PrepareError::ForbiddenImport(import)) = super::shared_engine().abi_of(component)
    else {
        return false;
    };
    if !is_unlinked_wit(&import, WORLD) {
        return false;
    }
    eprintln!(
        "skipped release {version}: it imports {import} and this build links {WORLD}; \
         a release on another WIT minor is a hard cutover, not an upgrade path"
    );
    true
}

#[cfg(test)]
mod tests;
