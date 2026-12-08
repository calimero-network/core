//! Tests of the manifest check of a whole-app export.

use super::*;

fn empty_part() -> ExportRef {
    let empty = calimero_identity::sha256(&[]);
    ExportRef {
        id: hex::encode(file_id(&[empty])),
        size: 0,
        sha256: "00".repeat(32),
        content_type: None,
        segments: vec![hex::encode(empty)],
    }
}

fn manifest(missing: &[&str], complete: bool) -> (StreamRecord, ExportManifest) {
    let manifest = ExportManifest {
        app: "app".to_owned(),
        index: 1,
        at_ms: 1,
        state: empty_part(),
        refs: Vec::new(),
        missing: missing.iter().map(|m| (*m).to_owned()).collect(),
        complete,
    };
    let part = empty_part();
    let record = StreamRecord {
        size: 0,
        pieces: pieces_of(0, &part.segments, None).unwrap(),
        manifest: Some(manifest.clone()),
    };
    (record, manifest)
}

#[test]
fn a_manifest_that_says_complete_while_listing_what_is_missing_is_refused() {
    let (record, honest) = manifest(&["ab"], false);
    check_manifest(&record, &honest).unwrap();
    let (record, lying) = manifest(&["ab"], true);
    assert!(check_manifest(&record, &lying).is_err());
    let (record, wrong) = manifest(&[], false);
    assert!(check_manifest(&record, &wrong).is_err());
}

#[test]
fn a_manifest_of_another_app_is_refused() {
    let (_, m) = manifest(&[], true);
    check_app("app", &m).unwrap();
    let hashed = hex::encode(calimero_identity::sha256(b"app"));
    check_app(&hashed, &m).unwrap();
    check_app(&hashed.to_ascii_uppercase(), &m).unwrap();
    assert!(check_app("other", &m).is_err());
    assert!(check_app(&hex::encode(calimero_identity::sha256(b"other")), &m).is_err());
}

#[cfg(unix)]
#[tokio::test]
async fn the_manifest_replaces_its_path_and_is_never_written_into_it() {
    let (_, m) = manifest(&[], true);
    let dir = tempfile::tempdir().unwrap();
    let elsewhere = dir.path().join("elsewhere");
    std::fs::write(&elsewhere, "untouched").unwrap();
    std::os::unix::fs::symlink(&elsewhere, dir.path().join(MANIFEST_FILE)).unwrap();
    write_manifest(dir.path(), &m).await.unwrap();
    assert_eq!(std::fs::read_to_string(&elsewhere).unwrap(), "untouched");
    let written = std::fs::read(dir.path().join(MANIFEST_FILE)).unwrap();
    assert_eq!(
        serde_json::from_slice::<ExportManifest>(&written).unwrap(),
        m
    );
}

#[tokio::test]
async fn a_written_manifest_leaves_no_temporary_file_behind() {
    let (_, m) = manifest(&[], true);
    let dir = tempfile::tempdir().unwrap();
    write_manifest(dir.path(), &m).await.unwrap();
    let names: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names, [MANIFEST_FILE]);
}

#[cfg(unix)]
#[tokio::test]
async fn a_link_planted_at_the_temporary_manifest_is_not_followed() {
    let (_, m) = manifest(&[], true);
    let dir = tempfile::tempdir().unwrap();
    let elsewhere = dir.path().join("elsewhere");
    std::fs::write(&elsewhere, "untouched").unwrap();
    std::os::unix::fs::symlink(&elsewhere, dir.path().join(MANIFEST_TMP)).unwrap();
    assert!(write_manifest(dir.path(), &m).await.is_err());
    assert_eq!(std::fs::read_to_string(&elsewhere).unwrap(), "untouched");
    assert!(!dir.path().join(MANIFEST_FILE).exists());
}
