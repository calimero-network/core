use std::cmp::Ordering;

use super::{compare_release_versions, normalize_release_version};

#[test]
fn a_prefixed_tag_normalises_to_its_version() {
    assert_eq!(
        normalize_release_version("mero-kms-v2.1.14", "mero-kms-v").unwrap(),
        "2.1.14"
    );
    assert_eq!(
        normalize_release_version(" 2.3.71 ", "mero-tee-v").unwrap(),
        "2.3.71"
    );
}

#[test]
fn a_version_that_could_escape_the_url_is_refused() {
    for bad in [
        "../evil", "2.3", "2.3.x", "2.3.71/", "", "2.3.71-", "1.2.3.4",
    ] {
        assert!(
            normalize_release_version(bad, "mero-tee-v").is_err(),
            "{bad}"
        );
    }
}

#[test]
fn versions_order_by_semver_not_by_string() {
    let cases = [
        ("2.3.9", "2.3.68", Some(Ordering::Less)),
        ("2.3.72-rc.1", "2.3.72", Some(Ordering::Less)),
        ("2.3.72-rc.10", "2.3.72-rc.9", Some(Ordering::Greater)),
        ("2.3.72-rc.1", "2.3.72-rc.1.1", Some(Ordering::Less)),
        ("2.3.72-1", "2.3.72-alpha", Some(Ordering::Less)),
        ("2.3.72+build.1", "2.3.72", Some(Ordering::Equal)),
        ("nope", "2.3.72", None),
    ];
    for (a, b, expected) in cases {
        assert_eq!(compare_release_versions(a, b), expected, "{a} vs {b}");
    }
}
