//! configfs creates a report's attribute files when the directory is made; a
//! plain directory does not, so these tests stand in for it with a root whose
//! entries are pre-made and a `create_dir` that fails when one already exists.

use std::fs;

use super::create_in;

fn temp_root(name: &str) -> std::path::PathBuf {
    let root =
        std::env::temp_dir().join(format!("calimero-tsm-test-{name}-{}", std::process::id()));
    drop(fs::remove_dir_all(&root));
    fs::create_dir_all(&root).expect("temp root");
    root
}

#[test]
fn a_root_without_configfs_is_refused_with_a_reason() {
    let root = temp_root("missing").join("absent");
    let err = create_in(&root, &[7; 64]).expect_err("no configfs");
    assert!(err.contains("cannot create a TSM report"), "{err}");
}

#[test]
fn a_report_directory_that_never_gets_a_provider_is_refused_and_removed() {
    // A plain filesystem: the directory is created, but nothing fills it in.
    let root = temp_root("plain");
    let err = create_in(&root, &[7; 64]).expect_err("no provider file");
    assert!(err.contains("provider"), "{err}");
    assert_eq!(
        fs::read_dir(&root).expect("root").count(),
        0,
        "the report directory is removed"
    );
}
