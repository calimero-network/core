use url::Url;

use super::url;

fn base() -> Url {
    "https://apps.calimero.network".parse().expect("valid base")
}

fn artifact(base: &Url, package: &str, version: &str) -> Option<String> {
    url(base, package, version).ok().map(String::from)
}

#[test]
fn follows_the_registry_layout() {
    assert_eq!(
        artifact(&base(), "com.calimero.migration-suite", "2.0.0").as_deref(),
        Some(
            "https://apps.calimero.network/artifacts/com.calimero.migration-suite/2.0.0/\
             com.calimero.migration-suite-2.0.0.mpk"
        )
    );
}

#[test]
fn keeps_a_base_path_prefix_with_or_without_a_trailing_slash() {
    for base in [
        "https://reg.acme.internal/mero",
        "https://reg.acme.internal/mero/",
    ] {
        let base: Url = base.parse().expect("valid");
        assert_eq!(
            artifact(&base, "com.acme.app", "1.2.3").as_deref(),
            Some("https://reg.acme.internal/mero/artifacts/com.acme.app/1.2.3/com.acme.app-1.2.3.mpk"),
            "{base}"
        );
    }
}

#[test]
fn refuses_a_base_that_cannot_be_a_base() {
    let base: Url = "mailto:someone@example.com".parse().expect("valid");
    assert_eq!(artifact(&base, "com.acme.app", "1.0.0"), None);
}

/// A coordinate that could leave the base or add a path segment yields no URL
/// at all, never a sanitized one, and the error names it.
#[test]
fn refuses_coordinates_that_could_escape_the_base() {
    for (package, version) in [
        ("..", "1.0.0"),
        (".", "1.0.0"),
        ("a/../../etc", "1.0.0"),
        ("com.acme.app", ".."),
        ("com.acme.app", "1.0.0/../../secret"),
        ("com.acme/app", "1.0.0"),
        ("", "1.0.0"),
        ("com.acme.app", ""),
        ("com.acme.app", "1.0.0?x=y"),
        ("com.acme.app", "1.0.0#frag"),
        ("com.acme.app", "v ersion"),
        ("com.acme.app", "1.0.0%2f.."),
    ] {
        let err = url(&base(), package, version)
            .expect_err("an unsafe coordinate must not produce a URL");
        assert!(
            err.to_string().contains(&format!("{package}@{version}")),
            "the error must name the coordinates, got: {err}"
        );
    }
}

#[test]
fn bounds_a_coordinate_at_128_bytes() {
    assert!(artifact(&base(), &"a".repeat(128), "1.0.0").is_some());
    assert!(artifact(&base(), &"a".repeat(129), "1.0.0").is_none());
}

#[test]
fn accepts_the_full_permitted_charset() {
    assert!(artifact(&base(), "com.acme_test-app.v2", "1.0.0-rc.1_build-9").is_some());
}
