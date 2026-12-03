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
mod tests {
    use super::*;

    #[test]
    fn only_a_calimero_app_import_of_another_wit_minor_is_unlinked() {
        let world = "calimero:app/app@0.6.0";
        assert!(is_unlinked_wit("calimero:app/storage@0.5.7", world));
        assert!(is_unlinked_wit("calimero:app/storage@0.7.0", world));
        assert!(!is_unlinked_wit("calimero:app/storage@0.6.0", world));
        assert!(!is_unlinked_wit("calimero:app/storage@0.6.3", world));
        assert!(!is_unlinked_wit("wasi:sockets/tcp@0.2.12", world));
        assert!(!is_unlinked_wit("calimero:app/storage", world));
    }

    #[test]
    fn a_component_that_is_not_one_is_not_skipped() {
        assert!(!skip_unlinked_release("0.1.0", b"not a component"));
    }
}
