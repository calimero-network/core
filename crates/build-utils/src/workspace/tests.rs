use std::fs;
use std::path::Path;

use tempfile::TempDir;

use super::find_release_version;
use super::parse_release_version;

/// Writes `content` as `dir/Cargo.toml`, creating `dir`.
fn write_manifest(dir: &Path, content: &str) {
    fs::create_dir_all(dir).expect("dir must be creatable");
    fs::write(dir.join("Cargo.toml"), content).expect("Cargo.toml must be writable");
}

fn tempdir() -> TempDir {
    tempfile::tempdir().expect("temp dir must be creatable")
}

#[test]
fn parses_the_version_past_an_inline_comment() {
    let content = "[workspace.metadata.workspaces]\nversion = \"1.2.3\"   # or \"1.2.3-rc.4\"\n";
    assert_eq!(parse_release_version(content).as_deref(), Some("1.2.3"));
}

#[test]
fn reads_only_the_version_key() {
    let content = "[workspace.metadata.workspaces]\nversion_prefix = \"v\"\nversion = \"2.0.1\"\n";
    assert_eq!(parse_release_version(content).as_deref(), Some("2.0.1"));
}

#[test]
fn is_none_without_a_version_key_or_with_an_empty_one() {
    for content in [
        "[workspace.metadata.workspaces]\nexclude = [\"./apps/example\"]\n",
        "[workspace.metadata.workspaces]\nversion = \"  \"\n",
        "[workspace.package]\nversion = \"0.0.0\"\n",
        "not toml",
    ] {
        assert_eq!(parse_release_version(content), None, "{content}");
    }
}

#[test]
fn finds_the_version_in_an_ancestor_manifest() {
    let tmp = tempdir();
    let root = tmp.path();
    let member = root.join("crates/example");
    write_manifest(
        root,
        "[workspace.metadata.workspaces]\nversion = \"3.4.5\"\n",
    );
    write_manifest(&member, "[package]\nname = \"example\"\n");

    let (version, manifest) = find_release_version(&member).expect("version must resolve");

    assert_eq!(version, "3.4.5");
    assert_eq!(manifest, root.join("Cargo.toml"));
}

/// What a build from a published crate tarball sees: no manifest above the crate sets
/// the release version.
#[test]
fn is_none_outside_any_workspace() {
    let tmp = tempdir();
    let pkg = tmp.path().join("pkg");
    write_manifest(&pkg, "[package]\nname = \"pkg\"\n");

    assert_eq!(find_release_version(&pkg), None);
}
