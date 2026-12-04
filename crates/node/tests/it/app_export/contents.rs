//! What an export holds: the state, the files, the manifest and how a cut or partial one ends.

use super::*;

/// The owner takes the whole app out and a member one ref at a time, with no egress declaration
/// and the switch off: the files equal what was stored and no app code runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_owner_exports_the_whole_app_and_a_member_one_ref_without_running_app_code() {
    let mut w = open(false).await;
    let big = put(&w.alice, &w.app, BIG_LEN, 7).await;
    let small = put(&w.alice, &w.app, 70_000, 9).await;
    let held = [
        (w.file.clone(), file_bytes()),
        (big.clone(), stream(BIG_LEN, 7)),
        (small.clone(), stream(70_000, 9)),
    ];
    let before = calls_run(&w.c, &w.app).await;

    let dir = tempfile::tempdir().unwrap();
    let manifest = export_whole(&w.alice, &w.app, dir.path(), Some(&mut w.alice_pk))
        .await
        .unwrap();
    assert_eq!(manifest.app, w.app);
    assert!(manifest.index > 0 && manifest.at_ms > 0);
    assert_eq!(manifest.refs.len(), held.len(), "{manifest:?}");
    for (id, bytes) in &held {
        let got = std::fs::read(dir.path().join(calimero_client::REFS_DIR).join(id)).unwrap();
        assert!(got == *bytes, "file {id} equals what was stored");
        let listed = manifest.refs.iter().find(|r| r.id == *id).unwrap();
        assert_eq!(listed.size, bytes.len() as u64);
    }
    let state = std::fs::read(dir.path().join(calimero_client::STATE_FILE)).unwrap();
    assert_eq!(state.len() as u64, manifest.state.size);
    let raw: Vec<u8> = hex::decode(&big).unwrap();
    assert!(
        state.windows(32).any(|w| w == raw.as_slice()),
        "the state holds the record of a file"
    );
    assert!(dir.path().join(calimero_client::MANIFEST_FILE).exists());

    for (id, bytes) in &held {
        assert!(
            export_ref(&w.bob, &w.app, id).await.unwrap() == *bytes,
            "ref {id}"
        );
    }
    assert!(
        export_ref(&w.alice, &w.app, &small).await.is_ok(),
        "the owner"
    );
    assert_eq!(calls_run(&w.c, &w.app).await, before, "no app code ran");
}

/// A file of no bytes exports as an empty file, per ref and inside the whole app.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_empty_file_exports_as_an_empty_file() {
    let mut w = open(false).await;
    let empty = put(&w.alice, &w.app, 0, 1).await;
    assert_eq!(export_ref(&w.bob, &w.app, &empty).await.unwrap(), b"");
    assert_eq!(
        export_ref(&w.alice, &w.app, &w.file).await.unwrap(),
        file_bytes()
    );

    let dir = tempfile::tempdir().unwrap();
    let manifest = export_whole(&w.alice, &w.app, dir.path(), Some(&mut w.alice_pk))
        .await
        .unwrap();
    assert!(manifest.complete, "{manifest:?}");
    let listed = manifest.refs.iter().find(|r| r.id == empty).unwrap();
    assert_eq!(listed.size, 0);
    let got = std::fs::read(dir.path().join(calimero_client::REFS_DIR).join(&empty)).unwrap();
    assert!(got.is_empty());
    let other = std::fs::read(dir.path().join(calimero_client::REFS_DIR).join(&w.file)).unwrap();
    assert_eq!(other, file_bytes(), "the files beside it are whole");
}

/// A segment missing on the serving node is fetched from a peer; a file no replica holds is
/// listed as `missing` and left out, every other file still exports and verifies, and the export
/// says it is not complete.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_missing_segment_is_fetched_and_an_unfetchable_file_is_listed_as_missing() {
    let mut w = open(false).await;
    let big = put(&w.alice, &w.app, BIG_LEN, 7).await;
    let dir = tempfile::tempdir().unwrap();
    let manifest = export_whole(&w.alice, &w.app, dir.path(), Some(&mut w.alice_pk))
        .await
        .unwrap();
    assert!(
        manifest.complete && manifest.missing.is_empty(),
        "{manifest:?}"
    );
    let segment = manifest.refs.iter().find(|r| r.id == big).unwrap().segments[1].clone();
    let node = w.c.nodes[1].as_ref().unwrap().node.clone();
    node.engine.delete_segment(&segment).unwrap();
    assert!(export_ref(&w.bob, &w.app, &big).await.unwrap() == stream(BIG_LEN, 7));

    for i in 0..3 {
        w.c.nodes[i]
            .as_ref()
            .unwrap()
            .node
            .engine
            .delete_segment(&segment)
            .unwrap();
    }
    let again = tempfile::tempdir().unwrap();
    let cut = export_whole(&w.alice, &w.app, again.path(), Some(&mut w.alice_pk))
        .await
        .unwrap();
    assert_eq!(cut.missing, std::slice::from_ref(&big));
    assert!(!cut.complete);
    assert!(cut.refs.iter().all(|r| r.id != big), "{cut:?}");
    assert!(
        cut.refs.iter().any(|r| r.id == w.file),
        "the other files export"
    );
    assert!(!again
        .path()
        .join(calimero_client::REFS_DIR)
        .join(&big)
        .exists());
    assert!(again.path().join(calimero_client::MANIFEST_FILE).exists());
    assert!(export_ref(&w.bob, &w.app, &big).await.is_err());
}

/// A plain blob has its record in the state and its bytes nowhere in the export: the manifest
/// names it and says the export is not complete.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_plain_blob_is_named_in_the_manifest_and_the_export_is_not_complete() {
    let mut w = open(false).await;
    let blob = s(&w
        .alice
        .apps()
        .blob_upload(&w.app, b"plain bytes".to_vec(), None)
        .await
        .map(wire)
        .unwrap()["id"]);
    let dir = tempfile::tempdir().unwrap();
    let manifest = export_whole(&w.alice, &w.app, dir.path(), Some(&mut w.alice_pk))
        .await
        .unwrap();
    assert_eq!(manifest.plain_blobs, [blob], "{manifest:?}");
    assert!(!manifest.complete);
    assert!(manifest.missing.is_empty());
}

/// An export goes only into an empty directory, so a stale `manifest.json` never vouches for a
/// cut export; a cut export leaves no manifest.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_non_empty_directory_is_refused_and_a_cut_export_leaves_no_manifest() {
    let mut w = open(false).await;
    let stale = tempfile::tempdir().unwrap();
    let old = stale.path().join(calimero_client::MANIFEST_FILE);
    std::fs::write(&old, b"stale").unwrap();
    let e = export_whole(&w.alice, &w.app, stale.path(), Some(&mut w.alice_pk))
        .await
        .unwrap_err();
    let calimero_client::Error::Transport(report) = &e else {
        panic!("{e:?}")
    };
    assert!(
        report
            .downcast_ref::<calimero_client::DirNotEmpty>()
            .is_some(),
        "{e}"
    );
    assert_eq!(
        std::fs::read(&old).unwrap(),
        b"stale",
        "nothing was written"
    );

    for config in &w.c.configs {
        calimero_node::testing::view_stream_limits(
            &config.data_dir,
            std::time::Duration::from_secs(30),
            std::time::Duration::from_millis(1),
        );
    }
    put(&w.alice, &w.app, BIG_LEN, 5).await;
    let cut = tempfile::tempdir().unwrap();
    let got = export_whole(&w.alice, &w.app, cut.path(), Some(&mut w.alice_pk)).await;
    assert!(got.is_err(), "the stream was cut");
    assert!(!cut.path().join(calimero_client::MANIFEST_FILE).exists());
}

/// Plaintext export segments a crash left under the data directory are gone once the node starts.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn leftover_export_segments_are_removed_when_the_node_starts() {
    let mut w = open(false).await;
    let left = w.c.configs[0]
        .data_dir
        .join("exports")
        .join("export-crashed");
    std::fs::create_dir_all(&left).unwrap();
    std::fs::write(left.join("ab"), b"plaintext state").unwrap();
    w.c.restart(0, |_| {}).await;
    assert!(!left.exists(), "the leftover is gone");
}

/// A replica too slow to answer cannot hold a whole export: files not confirmed within the
/// probe deadline are listed as missing, the export still completes, and the app can be
/// exported again at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_slow_replica_cannot_hold_a_whole_export_past_the_probe_deadline() {
    let mut w = open(false).await;
    let small = put(&w.alice, &w.app, 70_000, 9).await;
    let dir = tempfile::tempdir().unwrap();
    let whole = export_whole(&w.alice, &w.app, dir.path(), Some(&mut w.alice_pk))
        .await
        .unwrap();
    let segment = whole.refs.iter().find(|r| r.id == small).unwrap().segments[0].clone();
    w.c.nodes[0]
        .as_ref()
        .unwrap()
        .node
        .engine
        .delete_segment(&segment)
        .unwrap();
    for i in 1..3 {
        let url = &w.c.nodes[i].as_ref().unwrap().node.config.public_url;
        calimero_node::testing::slow_segment_reads(url, std::time::Duration::from_secs(4));
    }
    calimero_node::testing::export_probe_deadline(
        &w.c.configs[0].data_dir,
        std::time::Duration::from_millis(300),
    );
    for round in 0..2 {
        let started = std::time::Instant::now();
        let fresh = tempfile::tempdir().unwrap();
        let cut = export_whole(&w.alice, &w.app, fresh.path(), Some(&mut w.alice_pk))
            .await
            .unwrap_or_else(|e| panic!("round {round}: {e}"));
        assert!(
            started.elapsed() < std::time::Duration::from_secs(4),
            "round {round}"
        );
        assert_eq!(cut.missing, std::slice::from_ref(&small), "round {round}");
        assert!(!cut.complete);
        assert!(
            cut.refs.iter().any(|r| r.id == w.file),
            "the other files export: {cut:?}"
        );
    }
}
