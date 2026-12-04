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
        plain_blobs: Vec::new(),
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
