use super::build_version;
use super::resolve;
use super::split;

#[test]
fn splits_a_candidate_and_a_final() {
    assert_eq!(split("1.0.0-rc.44"), Some(("1.0.0", Some("rc.44"))));
    assert_eq!(split("1.0.0"), Some(("1.0.0", None)));
    assert_eq!(
        split("12.3.40-beta.1.x-y"),
        Some(("12.3.40", Some("beta.1.x-y")))
    );
}

#[test]
fn splits_nothing_that_is_not_a_release_version() {
    for version in [
        "",
        "1.0",
        "1.0.0.0",
        "v1.0.0",
        "1.0.x",
        "1.0.0-",
        "1.0.0-rc..4",
        "1.0.0-rc.4+build",
        "1.0.0+rc.4",
    ] {
        assert_eq!(split(version), None, "{version}");
    }
}

#[test]
fn prints_the_pre_release_as_build_metadata() {
    assert_eq!(build_version("1.0.0-rc.44"), "1.0.0+rc.44");
    assert_eq!(build_version("1.0.0"), "1.0.0");
    assert_eq!(build_version("not a version"), "not a version");
}

#[test]
fn takes_the_workspace_version_when_no_cut_is_named() {
    assert_eq!(resolve("1.0.0-rc.44", None).as_deref(), Ok("1.0.0-rc.44"));
    assert_eq!(resolve("1.0.0", Some("  ")).as_deref(), Ok("1.0.0"));
}

#[test]
fn takes_the_name_a_cut_was_given() {
    assert_eq!(
        resolve("1.0.0", Some("1.0.0-rc.45")).as_deref(),
        Ok("1.0.0-rc.45")
    );
    // The commit may still carry an older candidate's suffix: the cut's name wins.
    assert_eq!(
        resolve("1.0.0-rc.44", Some("1.0.0-rc.47")).as_deref(),
        Ok("1.0.0-rc.47")
    );
}

#[test]
fn refuses_a_name_from_another_version_or_not_a_version() {
    let err = resolve("1.0.0-rc.44", Some("1.1.0-rc.45")).expect_err("a named cut must match");
    assert!(err.contains("not a cut of 1.0.0"), "{err}");
    let err = resolve("1.0.0", Some("rc.45")).expect_err("a named cut must match");
    assert!(err.contains("not a release version"), "{err}");
}
