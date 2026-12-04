//! Files of a component app on a cluster, through the client and the `files` fixture
//! (`apps/fixture-files`): stored on the replicas before the entry, retained by `BlobRef` and
//! collected when nothing refers to them. A guest reads a sealed file only inside a compute run
//! (`compute_runs.rs`), so these tests read through the provider such a run uses.

// Tests corrupt or drop a node's stored bytes directly, off any runtime path.
#![allow(clippy::disallowed_methods)]

use crate::common;
use common::UploadBytes as _;

use std::time::Duration;

use std::sync::Arc;

use calimero_client::attest::HttpAttestor;
use calimero_client::types::ViewsRequestConsistency;
use calimero_client::{Client, Policy};
use calimero_identity::testing::SoftAuthenticator;
use calimero_node::component::blobs::BlobRecord;
use calimero_node::node::{CallRequest, PeerBlobs, SEGMENT_GRACE};
use calimero_node::types::Caller;
use common::{signed_up, typed, wire, Cluster};
use serde_json::{json, Value};

mod bytes_bodies;
mod streamed_views;

const MIB: usize = 1024 * 1024;
const SLOW_SERVE_MS: u64 = 2_000; // a slow replica the pass waits on
const STALLED_SERVE_MS: u64 = 5_000; // outlasts the test's 2 s peer timeout
/// Not a multiple of the 64 KiB chunk, so the last chunk is a short one.
const LEN: usize = 3 * MIB + MIB / 2 + 1000;

/// The `len` bytes `putFile(len, seed)` writes: splitmix64 words, little endian.
fn stream(len: usize, seed: u64) -> Vec<u8> {
    let mut state = seed;
    let mut out = Vec::with_capacity(len + 8);
    while out.len() < len {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        out.extend_from_slice(&(z ^ (z >> 31)).to_le_bytes());
    }
    out.truncate(len);
    out
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(calimero_identity::sha256(bytes))
}

struct Fixture {
    c: Cluster,
    /// One signed-in client per node, alice's.
    clients: Vec<Client>,
    app: String,
    /// Alice's passkey, which approves her API keys.
    passkey: tokio::sync::Mutex<SoftAuthenticator>,
    /// The segments of each file a test saw, which outlive the file's record.
    seen: std::sync::Mutex<std::collections::HashMap<String, Vec<String>>>,
}

/// Hashing megabytes in the guest costs more fuel than the default call budget.
fn more_fuel(cfg: &mut calimero_node::Config) {
    cfg.budget = Some(calimero_app_host::Budget {
        fuel: u64::MAX,
        ..calimero_app_host::Budget::call()
    });
}

/// A copy fetched from a replica inside one call can outlast the default deadline on a loaded runner.
fn more_time(cfg: &mut calimero_node::Config) {
    more_fuel(cfg);
    if let Some(b) = cfg.budget.as_mut() {
        b.wall_clock = Duration::from_secs(30);
    }
}

async fn start() -> Fixture {
    start_with(Cluster::start_with(3, more_fuel).await).await
}

async fn start_with(c: Cluster) -> Fixture {
    let (alice, pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice
        .packages()
        .bundle_put(common::component("fixture-files"))
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps()
        .create(typed(json!({ "name": "files", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    fixture(c, (alice, pk), app).await
}

/// A fixture whose release declares `bytes.egress` and whose owner turned it on, which is what
/// lets its calls and views read file bytes.
async fn start_reading() -> Fixture {
    let c = Cluster::start_with(3, more_fuel).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let key = ed25519_dalek::SigningKey::from_bytes(&common::PUBLISHER);
    let wasm = common::component("fixture-files");
    let package = "com.test.reading-files";
    let mpk = common::mpk_with_bytes_egress(package, "1.0.0", &wasm, &key);
    let _ok = alice.packages().upload(mpk, None).await.unwrap();
    let app = alice
        .apps()
        .create(typed(
            json!({ "name": "files", "package": package, "version": "1.0.0" }),
        ))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let _on = alice
        .apps()
        .bytes_egress_set(&app, true, Some(&mut pk))
        .await
        .unwrap();
    fixture(c, (alice, pk), app).await
}

async fn fixture(c: Cluster, (alice, mut pk): (Client, SoftAuthenticator), app: String) -> Fixture {
    let mut clients = vec![alice];
    for i in 1..c.nodes.len() {
        let client = c.client(i);
        // A node on a release the owner has not approved takes no sign-in.
        let _s = client.sign_in(&mut pk).await;
        clients.push(client);
    }
    let passkey = tokio::sync::Mutex::new(pk);
    Fixture {
        c,
        clients,
        app,
        passkey,
        seen: std::sync::Mutex::default(),
    }
}

impl Fixture {
    /// Writes a file through node 0; answers its id, the plaintext SHA-256 and the
    /// entry's index.
    async fn put(&self, len: usize, seed: u64) -> (String, String, u64) {
        let r = self.clients[0]
            .apps()
            .call(
                &self.app,
                "putFile",
                Some(json!({ "len": len.to_string(), "seed": seed.to_string() })),
                None,
                None,
            )
            .await
            .unwrap();
        let id = r.result["id"].as_str().unwrap().to_owned();
        let _cached = self.segments_of(&id);
        (id, r.result["sha256"].as_str().unwrap().to_owned(), r.index)
    }

    /// The hashes of file `id`'s segments, from any node's record, or as a test saw them before
    /// the file was forgotten.
    fn segments_of(&self, id: &str) -> Vec<String> {
        self.find_segments(id).expect("a file this test never saw")
    }

    fn find_segments(&self, id: &str) -> Option<Vec<String>> {
        let found = (0..self.c.nodes.len())
            .filter(|i| self.c.nodes[*i].is_some())
            .find_map(|i| self.mark(i, id))
            .and_then(|r| r.file)
            .map(|f| f.segments);
        let mut seen = self.seen.lock().unwrap();
        match found {
            Some(segments) => {
                let _prev = seen.insert(id.to_owned(), segments.clone());
                Some(segments)
            }
            None => seen.get(id).cloned(),
        }
    }

    /// The ciphertext of file `id` as node `i` stores it: its segments, joined.
    fn stored(&self, i: usize, id: &str) -> Vec<u8> {
        (self.segments_of(id).iter())
            .flat_map(|h| self.node(i).engine.get_segment(h).unwrap().unwrap())
            .collect()
    }

    /// The size and SHA-256 of file `id` as node `i` reads it once it applied entry `index`.
    async fn read_on(&self, i: usize, id: &str, index: u64) -> Result<Value, String> {
        applied_on(self, i, index).await;
        let bytes = self.node(i).read_sealed_file(&self.app, id, 1)?;
        Ok(json!({ "size": bytes.len().to_string(), "sha256": sha256_hex(&bytes) }))
    }

    fn node(&self, i: usize) -> &calimero_node::Node {
        &self.c.nodes[i].as_ref().unwrap().node
    }

    /// The app's blob record of file `id` on node `i`.
    fn mark(&self, i: usize, id: &str) -> Option<BlobRecord> {
        let raw = <[u8; 32]>::try_from(hex::decode(id).unwrap()).unwrap();
        let g = self.node(i).hosted(&self.app)?;
        g.read_local(|m, _| m.state.component.blobs.records.get(&raw).cloned())
    }

    /// The nodes that store every segment of file `id`.
    fn holders(&self, id: &str) -> Vec<usize> {
        let segments = self.segments_of(id);
        (0..self.c.nodes.len())
            .filter(|i| self.c.nodes[*i].is_some())
            .filter(|i| {
                (segments.iter()).all(|h| self.node(*i).engine.get_segment(h).unwrap().is_some())
            })
            .collect()
    }

    /// The nodes that store any segment of file `id`.
    fn holders_of_any(&self, id: &str) -> Vec<usize> {
        let segments = self.segments_of(id);
        (0..self.c.nodes.len())
            .filter(|i| self.c.nodes[*i].is_some())
            .filter(|i| {
                (segments.iter()).any(|h| self.node(*i).engine.get_segment(h).unwrap().is_some())
            })
            .collect()
    }

    fn blob_counts(&self) -> Vec<u64> {
        (0..3)
            .map(|i| self.node(i).engine.blob_count().unwrap())
            .collect()
    }

    fn leader(&self) -> usize {
        self.c.app_leader(&self.app).unwrap()
    }

    fn applied(&self) -> u64 {
        self.c.applied_on(self.leader(), &self.app)
    }

    /// Waits until `holds` is true, or fails after a few seconds.
    async fn until(&self, what: &str, holds: impl Fn() -> bool) {
        crate::harness::poll::until(crate::harness::poll::EVENTUALLY, what, holds).await;
    }

    /// Runs the segment sweep on every node now.
    fn sweep(&self) {
        for i in (0..self.c.nodes.len()).filter(|i| self.c.nodes[*i].is_some()) {
            self.node(i).sweep_segments();
        }
    }

    /// Runs the sweep on every node once now and once after the grace.
    fn sweep_past_grace(&self) {
        let now = std::time::Instant::now();
        for i in (0..self.c.nodes.len()).filter(|i| self.c.nodes[*i].is_some()) {
            self.node(i).sweep_segments_at(now);
            self.node(i)
                .sweep_segments_at(now + SEGMENT_GRACE + Duration::from_secs(1));
        }
    }

    async fn wait_gone(&self, id: &str) {
        crate::harness::poll::eventually(
            crate::harness::poll::EVENTUALLY,
            &format!("the bytes of {id} are gone from every node"),
            || {
                self.sweep_past_grace();
                let holders = self.holders_of_any(id);
                std::future::ready(if holders.is_empty() {
                    Ok(())
                } else {
                    Err(holders)
                })
            },
        )
        .await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_large_file_reads_back_identically_on_every_replica() {
    let f = start().await;
    let (id, sha, index) = f.put(LEN, 7).await;
    assert_eq!(sha, sha256_hex(&stream(LEN, 7)));

    // Before the call answered, a majority held the bytes.
    assert!(f.holders(&id).len() >= 2, "held by {:?}", f.holders(&id));

    for i in 0..3 {
        let read = f.read_on(i, &id, index).await.unwrap();
        assert_eq!(
            read,
            json!({ "size": LEN.to_string(), "sha256": sha }),
            "node {i}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forty_mib_file_is_stored_as_three_segments_and_no_whole_file_row() {
    let f = start_with(Cluster::start_with(3, more_time).await).await;
    let rows_before = f.blob_counts();
    let (id, sha, index) = f.put(40 * MIB, 61).await;
    assert_eq!(sha, sha256_hex(&stream(40 * MIB, 61)));
    let segments = f.segments_of(&id);
    assert_eq!(segments.len(), 3, "{segments:?}");

    let holders = f.holders(&id);
    assert!(holders.len() >= 2, "held by {holders:?}");
    for i in holders {
        let node = f.node(i);
        let mut index_rows = node.engine.list_segments().unwrap();
        index_rows.sort();
        let mut want = segments.clone();
        want.sort();
        assert_eq!(index_rows, want, "node {i}: one index row per segment");
        assert_eq!(
            node.engine.blob_count().unwrap(),
            rows_before[i] + 3,
            "node {i}: three segment rows and nothing else"
        );
        assert!(node.engine.get_blob(&id).unwrap().is_none(), "node {i}");
        for hash in &segments {
            let segment = node.engine.get_segment(hash).unwrap().unwrap();
            assert_eq!(&sha256_hex(&segment), hash);
            assert!(segment.len() <= calimero_node::files::SEGMENT_BYTES);
        }
    }

    // A replica that lost a segment reads the file by fetching it again.
    let lost = (f.leader() + 1) % 3;
    f.node(lost).engine.delete_segment(&segments[1]).unwrap();
    assert_eq!(f.read_on(lost, &id, index).await.unwrap()["sha256"], sha);
    assert!(f
        .node(lost)
        .engine
        .get_segment(&segments[1])
        .unwrap()
        .is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn three_writers_hold_one_segment_each_and_store_the_rest() {
    use calimero_node::files::{CHUNK_BYTES, SEGMENT_BYTES};

    let f = start().await;
    let node = f.node(f.leader());
    let stored_before = node.engine.list_segments().unwrap().len();
    node.write_test_files(&f.app, 3, 20 * MIB).unwrap();
    let (peak, bound) = (
        node.pending_file_bytes_peak(),
        3 * (SEGMENT_BYTES + 2 * CHUNK_BYTES),
    );
    assert!(
        peak <= bound,
        "writers held {peak} bytes, more than {bound}"
    );
    // Two segments per file, each stored the moment it was complete.
    let stored = node.engine.list_segments().unwrap().len();
    assert_eq!(stored - stored_before, 6);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_file_is_stored_as_its_content_addressed_segments() {
    let f = start().await;
    let (id, sha, index) = f.put(LEN, 11).await;
    let plain = stream(LEN, 11);
    f.read_on(2, &id, index).await.unwrap();

    for i in f.holders(&id) {
        let segments = f.segments_of(&id);
        let hashes: Vec<[u8; 32]> = segments
            .iter()
            .map(|h| hex::decode(h).unwrap().try_into().unwrap())
            .collect();
        assert_eq!(
            id,
            hex::encode(calimero_node::files::file_id(&hashes)),
            "the id is the hash of the segment list"
        );
        // The TD's disk is encrypted, so a segment is the file's own bytes.
        assert!(f.stored(i, &id) == plain, "node {i}");
        let record = f.mark(i, &id).unwrap();
        let mark = record.file.as_ref().unwrap();
        assert_eq!(record.size, LEN as u64);
        assert_eq!(hex::encode(&mark.sha256.0), sha);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failing_call_stores_no_bytes_and_no_mark() {
    let f = start().await;
    let before = f.blob_counts();
    let e = f.clients[0]
        .apps()
        .call(
            &f.app,
            "putAndFail",
            Some(json!({ "len": "100000" })),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("APP_ERROR"), "{e}");
    assert_eq!(f.blob_counts(), before);
    for i in 0..3 {
        let g = f.node(i).hosted(&f.app).unwrap();
        assert!(g.read_local(|m, _| m.state.component.blobs.records.is_empty()));
    }
}

/// A file is named by its content: a failed run that wrote bytes a body already stored, and no
/// entry has recorded yet, leaves the body's segment for its own call.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failing_call_keeps_a_segment_another_writer_stored_first() {
    let f = start().await;
    let node = f.node(f.leader());
    let app = node.sys(|s| s.apps[&f.app].clone());
    let before = f.blob_counts();
    // Empty, small and exactly one segment.
    for len in [0, 100_000, calimero_node::files::PART_BYTES] {
        let body = axum::body::Bytes::from(stream(len, 1));
        let (mark, _hold) = node.store_body(&app, body, "other", None).await.unwrap();
        let _failed = f.clients[0]
            .apps()
            .call(
                &f.app,
                "putAndFail",
                Some(json!({ "len": len.to_string() })),
                None,
                None,
            )
            .await
            .unwrap_err();
        for i in 0..3 {
            let held = f.node(i).engine.get_segment(&mark.segments[0]).unwrap();
            assert!(held.is_some(), "{len} bytes, node {i}");
        }
    }
    // What the failed runs left goes with the sweep, and bytes stored anew are deleted at once.
    f.until("the holds are over", || node.open_uploads() == 0)
        .await;
    f.sweep_past_grace();
    assert_eq!(f.blob_counts(), before);
    let _failed = f.clients[0]
        .apps()
        .call(
            &f.app,
            "putAndFail",
            Some(json!({ "len": "100000" })),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(f.blob_counts(), before);
}

/// One hour and a little: past the idle time of a blob nothing refers to.
const PAST_IDLE_MS: i64 = 3_700_000;

impl Fixture {
    /// Advances every clock past the idle time and logs an entry, which forgets what is due.
    async fn pass_the_idle_time(&self) -> u64 {
        // Eight bytes of their own each time (the stream is a bijection of its seed): the same
        // bytes would be the file the last pass made.
        static SEED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(99);
        let seed = SEED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.c.advance_all(PAST_IDLE_MS);
        let r = self.clients[0]
            .apps()
            .call(
                &self.app,
                "putUnkept",
                Some(json!({ "len": "8", "seed": seed.to_string() })),
                None,
                None,
            )
            .await
            .unwrap();
        r.index
    }

    fn recorded_anywhere(&self, id: &str) -> bool {
        (0..3).any(|i| self.mark(i, id).is_some())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_file_kept_by_a_blob_ref_survives_the_idle_time() {
    let f = start().await;
    let (id, sha, _index) = f.put(200_000, 3).await;
    let index = f.pass_the_idle_time().await;
    for i in 0..3 {
        assert!(
            f.mark(i, &id).is_some(),
            "node {i} forgot a referenced file"
        );
    }
    assert!(f.holders(&id).len() >= 2);
    assert_eq!(
        f.read_on(f.leader(), &id, index).await.unwrap()["sha256"],
        sha
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_file_finished_but_never_stored_is_collected_on_every_replica() {
    let f = start().await;
    let r = f.clients[0]
        .apps()
        .call(
            &f.app,
            "putUnkept",
            Some(json!({ "len": "100000", "seed": "5" })),
            None,
            None,
        )
        .await
        .unwrap();
    let id = r.result["id"].as_str().unwrap().to_owned();
    // Recorded by the entry that made it, so it cannot be collected before anything stores it.
    for i in 0..3 {
        applied_on(&f, i, r.index).await;
        assert!(f.mark(i, &id).is_some(), "node {i} has no record");
    }
    assert!(f.holders(&id).len() >= 2);
    let _index = f.pass_the_idle_time().await;
    f.until("a replica keeps the record", || !f.recorded_anywhere(&id))
        .await;
    f.wait_gone(&id).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_file_whose_last_reference_is_removed_is_collected_on_every_replica() {
    let f = start().await;
    let (id, _sha, index) = f.put(200_000, 3).await;
    f.read_on(1, &id, index).await.unwrap();
    f.read_on(2, &id, index).await.unwrap();
    let _forgot = f.clients[0]
        .apps()
        .call(&f.app, "forgetFile", Some(json!({ "id": id })), None, None)
        .await
        .unwrap();
    // Still held until its idle time passes, then forgotten in the same entry everywhere.
    assert!(f.mark(0, &id).is_some());
    let index = f.pass_the_idle_time().await;
    for i in 0..3 {
        applied_on(&f, i, index).await;
        assert!(f.mark(i, &id).is_none(), "node {i} keeps the record");
    }
    f.wait_gone(&id).await;
}

async fn applied_on(f: &Fixture, i: usize, index: u64) {
    f.until("a replica did not apply the entry", || {
        f.c.applied_on(i, &f.app) >= index
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_replica_that_misses_the_bytes_fetches_them() {
    let f = start().await;
    let (id, sha, index) = f.put(500_000, 5).await;
    f.read_on(2, &id, index).await.unwrap();
    for h in f.segments_of(&id) {
        f.node(2).engine.delete_segment(&h).unwrap();
    }
    assert!(!f.holders(&id).contains(&2));
    let read = f.read_on(2, &id, index).await.unwrap();
    assert_eq!(read["sha256"], sha);
    assert!(f.holders(&id).contains(&2));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_file_no_replica_holds_cannot_be_read() {
    let f = start().await;
    let (id, _sha, index) = f.put(100_000, 5).await;
    f.read_on(0, &id, index).await.unwrap();
    for i in 0..3 {
        for h in f.segments_of(&id) {
            f.node(i).engine.delete_segment(&h).unwrap();
        }
    }
    let e = f.read_on(1, &id, index).await.unwrap_err();
    assert!(e.contains("not available"), "{e}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_corrupt_copy_is_dropped_and_healed_from_a_replica() {
    let f = start_with(Cluster::start_with(3, more_time).await).await;
    let (id, sha, index) = f.put(LEN, 9).await;
    let leader = f.leader();
    let follower = (leader + 1) % 3;
    let segments = f.segments_of(&id);
    for i in [follower, leader] {
        let mut stored = f.node(i).engine.get_segment(&segments[0]).unwrap().unwrap();
        let at = stored.len() / 2;
        stored[at] ^= 1;
        f.node(i).engine.put_segment(&segments[0], &stored).unwrap();
    }
    // The follower and the leader each find their copy is not the file, and read it from the
    // replica that still holds it.
    for i in [follower, leader] {
        assert_eq!(f.read_on(i, &id, index).await.unwrap()["sha256"], sha);
    }
    for i in [follower, leader] {
        let healed = f.node(i).engine.get_segment(&segments[0]).unwrap().unwrap();
        assert_eq!(
            sha256_hex(&healed),
            segments[0],
            "node {i} keeps a corrupt copy"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_fails_retryably_when_a_majority_cannot_take_the_files() {
    let f = start().await;
    let leader = f.leader();
    let before = f.blob_counts();
    let applied = f.applied();
    for i in (0..3).filter(|i| *i != leader) {
        f.node(i).set_peer_blobs(PeerBlobs::StoreThenFail);
    }
    let args = json!({ "len": "100000", "seed": "1" });
    let e = f.clients[0]
        .apps()
        .call(&f.app, "putFile", Some(args.clone()), Some("k1"), None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("FILES_UNAVAILABLE"), "{e}");
    assert_eq!(f.applied(), applied, "nothing was logged");
    // The bytes the peers took are removed again: no mark names them.
    f.until("bytes of a failed call stay", || {
        f.sweep_past_grace();
        f.blob_counts() == before
    })
    .await;

    // The key was not spent: the same call goes through once the peers take blobs.
    for i in 0..3 {
        f.node(i).set_peer_blobs(PeerBlobs::Accept);
    }
    let r = f.clients[0]
        .apps()
        .call(&f.app, "putFile", Some(args), Some("k1"), None)
        .await
        .unwrap();
    assert!(r.index > applied);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forwarded_call_that_cannot_store_its_files_is_attempted_once() {
    let f = start().await;
    let leader = f.leader();
    let follower = (leader + 1) % 3;
    for i in (0..3).filter(|i| *i != leader) {
        f.node(i).set_peer_blobs(PeerBlobs::Refuse);
    }
    let account = f.clients[0].auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let req = CallRequest::new(
        f.app.clone(),
        "putFile".to_owned(),
        json!({ "len": "1000", "seed": "1" }),
        Caller::Account { account },
    );
    let pushes = f.node(leader).file_pushes();
    let e = f.node(follower).call_component(&req).await.unwrap_err();
    assert_eq!(e.code, "FILES_UNAVAILABLE", "{e}");
    assert_eq!(f.node(leader).file_pushes(), pushes + 1);
}

/// State padding just under the run's 1 MiB of writes (room left for the run's other small
/// writes): the run passes its cap, and its entry, which adds the call's fields, the outcome's
/// and any file marks to what it wrote, does not fit the log's 1 MiB.
const PAD: u32 = 1024 * 1024 - 200;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_entry_replaced_as_too_large_stores_no_files() {
    let f = start().await;
    let before = f.blob_counts();
    let pushes = f.node(f.leader()).file_pushes();
    let e = f.clients[0]
        .apps()
        .call(
            &f.app,
            "putPadded",
            Some(json!({ "len": "100000", "seed": "2", "pad": PAD })),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(e.details().unwrap()["detail"], "entry too large", "{e}");
    assert_eq!(f.blob_counts(), before);
    assert_eq!(f.node(f.leader()).file_pushes(), pushes);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dropped_reference_in_an_entry_replaced_as_too_large_keeps_the_file() {
    let f = start().await;
    let (id, sha, index) = f.put(100_000, 6).await;
    let e = f.clients[0]
        .apps()
        .call(
            &f.app,
            "forgetPadded",
            Some(json!({ "id": id, "pad": PAD })),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(e.details().unwrap()["detail"], "entry too large", "{e}");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(f.holders(&id).len() >= 2, "the bytes were collected");
    for i in 0..3 {
        assert!(f.mark(i, &id).is_some(), "node {i} lost the record");
    }
    assert_eq!(
        f.read_on(f.leader(), &id, index).await.unwrap()["sha256"],
        sha
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn open_file_bytes_are_bounded_across_runs_and_freed_with_the_reader() {
    let f = start().await;
    let (id, sha, index) = f.put(500_000, 8).await;
    let leader = f.leader();
    // Room for the file only once at a time (500_000 bytes).
    f.node(leader).limit_open_file_bytes(500_128);
    for _ in 0..2 {
        assert_eq!(f.read_on(leader, &id, index).await.unwrap()["sha256"], sha);
    }
    f.node(leader).limit_open_file_bytes(100_000);
    let e = f.read_on(leader, &id, index).await.unwrap_err();
    assert!(e.contains("not available"), "{e}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_blob_swapped_for_another_files_ciphertext_is_never_read() {
    let f = start().await;
    let (a, _sha, index) = f.put(100_000, 20).await;
    let (b, _sha, index_b) = f.put(100_000, 21).await;
    f.read_on(2, &a, index).await.unwrap();
    let other = f.stored(0, &b);
    let a_segments = f.segments_of(&a);
    for i in 0..3 {
        f.node(i)
            .engine
            .put_segment(&a_segments[0], &other)
            .unwrap();
    }
    let e = f.read_on(2, &a, index_b).await.unwrap_err();
    assert!(e.contains("not available"), "{e}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_push_of_three_segments_to_two_replicas_holds_two_segments_at_most() {
    use calimero_node::files::SEGMENT_BYTES;

    let f = start_with(Cluster::start_with(3, more_time).await).await;
    let _file = f.put(40 * MIB, 63).await;
    let peak = f.node(f.leader()).push_bytes_peak();
    assert!(peak > 0, "the push took no budget");
    assert!(peak <= 2 * SEGMENT_BYTES, "a push held {peak} bytes");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_plain_blob_with_a_segments_hash_never_takes_the_segment_with_it() {
    let f = start_with(Cluster::start_with(3, more_time).await).await;
    let (id, _sha, _index) = f.put(20 * MIB, 71).await;
    let segment = f.segments_of(&id)[0].clone();
    let bytes = (f.node(f.leader()).engine.get_segment(&segment))
        .unwrap()
        .unwrap();
    // The same bytes as a plain blob have the segment's hash as their id.
    let blob = f.clients[0]
        .apps()
        .blob_upload(&f.app, bytes, None)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(blob["id"].as_str().unwrap(), segment);
    let _deleted = f.clients[0]
        .apps()
        .blob_delete(&f.app, &segment)
        .await
        .unwrap();
    f.until("the blob is deleted everywhere", || {
        (0..3).all(|i| f.node(i).engine.get_blob(&segment).unwrap().is_none())
    })
    .await;
    for i in f.holders(&id) {
        assert!(f.node(i).engine.get_segment(&segment).unwrap().is_some());
    }
    assert!(
        f.node(f.leader())
            .engine
            .get_segment(&segment)
            .unwrap()
            .is_some(),
        "the segment went with the blob"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn segments_no_app_lists_are_swept_after_the_grace_and_everything_else_stays() {
    let f = start_with(Cluster::start_with(3, more_time).await).await;
    let (id, _sha, _index) = f.put(20 * MIB, 72).await;
    let listed = f.segments_of(&id);
    // What a leader that crashed mid-upload leaves: segments on every node no entry lists.
    let orphan = vec![9u8; 5_000];
    let orphan_hash = sha256_hex(&orphan);
    for i in 0..3 {
        f.node(i).engine.put_segment(&orphan_hash, &orphan).unwrap();
    }
    // A plain blob as old as the orphans.
    let plain = f.clients[0]
        .apps()
        .blob_upload(&f.app, stream(3_000, 4), None)
        .await
        .map(wire)
        .unwrap();
    let plain = plain["id"].as_str().unwrap().to_owned();

    let first = std::time::Instant::now();
    for i in 0..3 {
        f.node(i).sweep_segments_at(first);
    }
    let orphans_on = || {
        (0..3)
            .filter(|i| {
                f.node(*i)
                    .engine
                    .get_segment(&orphan_hash)
                    .unwrap()
                    .is_some()
            })
            .count()
    };
    assert_eq!(orphans_on(), 3, "swept at first sight");
    let later = first + SEGMENT_GRACE + Duration::from_secs(1);
    for i in 0..3 {
        f.node(i).sweep_segments_at(later);
    }
    assert_eq!(orphans_on(), 0, "the orphans outlived the grace");
    assert!(f.holders(&id).len() >= 2, "a listed segment was swept");
    for h in &listed {
        assert!(f.node(f.leader()).engine.get_segment(h).unwrap().is_some());
    }
    assert!(f
        .node(f.leader())
        .engine
        .get_blob(&plain)
        .unwrap()
        .is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_segment_whose_pin_dropped_before_its_entry_applied_waits_out_the_grace() {
    let f = start_with(Cluster::start_with(3, more_time).await).await;
    let bytes = vec![6u8; 2_000];
    let hash = sha256_hex(&bytes);
    f.node(0).engine.put_segment(&hash, &bytes).unwrap();
    let present = || f.node(0).engine.get_segment(&hash).unwrap().is_some();
    let first = std::time::Instant::now();
    let pin = f.node(0).pin_segments(std::slice::from_ref(&hash));
    f.node(0).sweep_segments_at(first);
    drop(pin);
    f.node(0).sweep_segments_at(first + Duration::from_secs(1));
    assert!(present(), "deleted at once, before the grace");
    f.node(0)
        .sweep_segments_at(first + SEGMENT_GRACE + Duration::from_secs(2));
    assert!(!present(), "kept past the grace");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_segment_written_again_restarts_its_grace_on_every_write_path() {
    let f = start_with(Cluster::start_with(3, more_time).await).await;
    let bytes = vec![8u8; 2_000];
    let hash = sha256_hex(&bytes);
    let n = f.node(0);
    n.keep_segment(&hash, bytes.clone()).await.unwrap();
    let present = || n.engine.get_segment(&hash).unwrap().is_some();
    let first = std::time::Instant::now();
    n.sweep_segments_at(first);
    // Written again a moment before its deadline, as a retried body is.
    n.keep_segment(&hash, bytes.clone()).await.unwrap();
    let second = first + SEGMENT_GRACE + Duration::from_secs(1);
    n.sweep_segments_at(second);
    assert!(present(), "deleted on the first write's clock");
    n.sweep_segments_at(second + SEGMENT_GRACE - Duration::from_secs(1));
    assert!(present(), "deleted before a grace from the second sight");
    n.sweep_segments_at(second + SEGMENT_GRACE + Duration::from_secs(1));
    assert!(!present(), "kept past a grace from the second write");
}

/// `sweep_past_grace` sweeps at now and again past the grace; a segment that became unlisted
/// between the two (a follower applied the entry that forgot its file) is first seen at the later
/// time, and the next call must still delete it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_segment_first_seen_unlisted_by_a_later_sweep_goes_with_the_next_sweep_past_the_grace() {
    let f = start_with(Cluster::start_with(3, more_time).await).await;
    let bytes = vec![4u8; 2_000];
    let hash = sha256_hex(&bytes);
    f.node(0).engine.put_segment(&hash, &bytes).unwrap();
    let present = || f.node(0).engine.get_segment(&hash).unwrap().is_some();
    let first = std::time::Instant::now();
    let pin = f.node(0).pin_segments(std::slice::from_ref(&hash));
    f.node(0).sweep_segments_at(first);
    drop(pin);
    f.node(0)
        .sweep_segments_at(first + SEGMENT_GRACE + Duration::from_secs(1));
    assert!(present(), "deleted at first sight");

    f.sweep_past_grace();
    assert!(
        !present(),
        "kept past the grace of the sweep that first saw it"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_segment_a_node_got_before_it_applied_the_entry_survives_the_next_sweep() {
    let f = start_with(Cluster::start_with(3, more_time).await).await;
    let handed = vec![5u8; 2_000];
    let hash = sha256_hex(&handed);
    f.node(0).engine.put_segment(&hash, &handed).unwrap();
    f.sweep();
    f.sweep();
    assert!(f.node(0).engine.get_segment(&hash).unwrap().is_some());
}

/// The status of a raw request to node `to`'s internal route, sent as node `from` over its own
/// sealed channel.
async fn as_node(
    f: &Fixture,
    from: usize,
    to: usize,
    method: reqwest::Method,
    path: &str,
    body: Vec<u8>,
) -> u16 {
    let channel = calimero_sealed::client::SealedTransport::identified_as(
        f.c.urls[to].parse().unwrap(),
        reqwest::Client::new(),
        Arc::new(HttpAttestor {
            policy: Policy {
                allow_mock: true,
                ..Policy::default()
            },
            seen_release: Arc::default(),
        }),
        f.node(from).transport.static_key(),
    );
    let mut request = reqwest::Client::new()
        .request(method.clone(), format!("{}{path}", f.c.urls[to]))
        .header("x-cluster-auth", f.node(0).cluster_secret())
        .header("x-calimero-node", (from as u64 + 1).to_string());
    if method == reqwest::Method::POST {
        request = request.header("content-type", "application/json");
    }
    if !body.is_empty() {
        request = request.body(body);
    }
    channel
        .execute(request.build().unwrap())
        .await
        .unwrap()
        .status()
        .as_u16()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_segment_routes_judge_the_caller_and_the_hash_and_offer_no_delete() {
    use calimero_node::files::SEGMENT_BYTES;
    use reqwest::Method;

    // Node 3 runs a release nobody approved, so it hosts nothing and may hold nothing.
    let c = Cluster::start_with(3, |cfg| {
        more_time(cfg);
        cfg.tee_release = Some(if cfg.node_id == 3 { "2.0.0" } else { "1.0.0" }.into());
    })
    .await;
    let f = start_with(c).await;
    let (id, _sha, _index) = f.put(20 * MIB, 73).await;
    let leader = f.leader();
    let approved = (0..2).find(|i| *i != leader).unwrap();
    let segment = f.segments_of(&id)[0].clone();
    let path = format!("internal/segment/{segment}");

    // A put is judged by its bytes: another hash, and more than a segment.
    let bad = format!("internal/segment/{}", sha256_hex(b"other"));
    assert_eq!(
        as_node(&f, approved, leader, Method::PUT, &bad, b"nope".to_vec()).await,
        400
    );
    let big = vec![1u8; SEGMENT_BYTES + 1];
    let big_path = format!("internal/segment/{}", sha256_hex(&big));
    assert_eq!(
        as_node(&f, approved, leader, Method::PUT, &big_path, big).await,
        400
    );

    // A get is answered to an approved node, refused to one that is not, and a hash nobody lists
    // is unknown.
    assert_eq!(
        as_node(&f, approved, leader, Method::GET, &path, Vec::new()).await,
        200
    );
    assert_eq!(
        as_node(&f, 2, leader, Method::GET, &path, Vec::new()).await,
        403
    );
    let unknown = format!("internal/segment/{}", sha256_hex(b"nobody lists this"));
    assert_eq!(
        as_node(&f, approved, leader, Method::GET, &unknown, Vec::new()).await,
        404
    );

    // There is no peer delete of a segment: the sweep alone removes them.
    let pending = vec![3u8; 500];
    let pending_hash = sha256_hex(&pending);
    f.node(leader)
        .engine
        .put_segment(&pending_hash, &pending)
        .unwrap();
    for hash in [&segment, &pending_hash] {
        let body = serde_json::to_vec(&json!({ "hash": hash })).unwrap();
        let status = as_node(
            &f,
            approved,
            leader,
            Method::POST,
            "internal/segment/delete",
            body,
        )
        .await;
        assert_eq!(status, 405);
        assert!(f.node(leader).engine.get_segment(hash).unwrap().is_some());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_blob_routes_refuse_a_name_that_is_not_a_hash() {
    use reqwest::Method;

    let f = start_with(Cluster::start_with(3, more_time).await).await;
    let (id, _sha, _index) = f.put(20 * MIB, 74).await;
    let leader = f.leader();
    let peer = (0..3).find(|i| *i != leader).unwrap();
    let segment = f.segments_of(&id)[0].clone();
    for route in ["internal/blob/delete", "internal/blob/get"] {
        for name in [format!("seg.{segment}"), segment.to_uppercase()] {
            let body = serde_json::to_vec(&json!({ "hash": name })).unwrap();
            let status = as_node(&f, peer, leader, Method::POST, route, body).await;
            assert_eq!(status, 400, "{route} {name}");
        }
    }
    assert!(f
        .node(leader)
        .engine
        .get_segment(&segment)
        .unwrap()
        .is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reader_holds_one_segment_so_a_larger_file_opens_under_a_small_cap() {
    let f = start_with(Cluster::start_with(3, more_time).await).await;
    let (id, sha, index) = f.put(40 * MIB, 62).await;
    let leader = f.leader();
    // A segment fits in 34 MiB, the whole file does not.
    f.node(leader).limit_run_open_bytes(34 * MIB);
    assert_eq!(f.read_on(leader, &id, index).await.unwrap()["sha256"], sha);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_run_cannot_hold_more_than_its_cap_open() {
    let f = start().await;
    let (id, _sha, _index) = f.put(500_000, 8).await;
    let leader = f.leader();
    // Room for the file once (500_000 bytes) in one run, not twice.
    f.node(leader).limit_run_open_bytes(600_000);
    assert!(f.node(leader).read_sealed_file(&f.app, &id, 1).is_ok());
    let e = f.node(leader).read_sealed_file(&f.app, &id, 2).unwrap_err();
    assert!(e.contains("not available"), "{e}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_conflicting_entry_removes_the_files_stored_for_it() {
    let f = start().await;
    let leader = f.leader();
    let before = f.node(leader).engine.blob_count().unwrap();
    f.node(leader).conflict_next_call();
    // The first run conflicts and its file is dropped; the call runs again.
    let (_id, _sha, _index) = f.put(100_000, 40).await;
    f.until("the conflicted run left its bytes behind", || {
        f.sweep_past_grace();
        (0..3).all(|i| f.node(i).engine.blob_count().unwrap() <= before + 1)
            && f.node(leader).engine.blob_count().unwrap() == before + 1
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_bytes_being_pushed_are_bounded_across_calls() {
    let f = start().await;
    let leader = f.leader();
    f.node(leader).limit_push_bytes(1_000);
    let account = f.clients[0].auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let req = CallRequest::new(
        f.app.clone(),
        "putFile".to_owned(),
        json!({ "len": "100000", "seed": "1" }),
        Caller::Account { account },
    );
    let e = f.node(leader).call_component(&req).await.unwrap_err();
    assert_eq!(e.code, "FILES_UNAVAILABLE", "{e}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_through_a_node_that_hosts_no_replica_keeps_the_leaders_answer() {
    let c = Cluster::start_with(4, more_fuel).await;
    let f = start_with(c).await;
    let app = f.c.nodes[0]
        .as_ref()
        .unwrap()
        .node
        .sys(|s| s.apps[&f.app].clone());
    let outsider = (1..=4).find(|n| !app.replicas.contains(n)).unwrap() as usize - 1;
    // The outsider reaches the app through the first replica: make that one a follower.
    let first = app.replicas[0] as usize - 1;
    let second = app.replicas[1] as usize - 1;
    for _ in 0..30 {
        if f.c.app_leader(&f.app).is_some_and(|l| l != first) {
            break;
        }
        let g = f.node(second).hosted(&f.app).unwrap();
        let _r = g.raft().trigger().elect(false).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    assert_ne!(f.leader(), first, "the first replica still leads");
    let leader = f.leader();
    for i in (0..4).filter(|i| *i != leader && *i != outsider) {
        f.node(i).set_peer_blobs(PeerBlobs::Refuse);
    }
    let account = f.clients[0].auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let caller = Caller::Account { account };
    let keyed = |method: &str| CallRequest {
        idempotency_key: Some("k".to_owned()),
        ..CallRequest::new(
            f.app.clone(),
            method.to_owned(),
            json!({ "len": "1000", "seed": "1" }),
            caller.clone(),
        )
    };
    let pushes = f.node(leader).file_pushes();
    let e = f
        .node(outsider)
        .call_component(&keyed("putFile"))
        .await
        .unwrap_err();
    assert_eq!(e.code, "FILES_UNAVAILABLE", "{e}");
    assert_eq!(
        f.node(leader).file_pushes(),
        pushes + 1,
        "attempted more than once"
    );
    let e = f
        .node(outsider)
        .call_component(&keyed("noSuchMethod"))
        .await
        .unwrap_err();
    assert_eq!(e.code, "APP_ERROR", "{e}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_replica_move_hands_the_files_to_the_joining_node() {
    let c = Cluster::start_with(4, more_fuel).await;
    let f = start_with(c).await;
    let (id, _sha, _index) = f.put(150_000, 30).await;
    let app = f.c.nodes[0]
        .as_ref()
        .unwrap()
        .node
        .sys(|s| s.apps[&f.app].clone());
    let spare = (1..=4).find(|n| !app.replicas.contains(n)).unwrap();
    let leader = f.leader() as u64 + 1;
    let target: Vec<u64> = app
        .replicas
        .iter()
        .copied()
        .filter(|r| *r != leader)
        .chain([spare])
        .collect();
    let ops = f.c.client(leader as usize - 1);
    ops.use_api_key("ops-secret").await;
    let _moved = ops
        .ops()
        .set_replicas(&f.app, typed(json!(target)), Some(&common::operator_sign))
        .await
        .unwrap();
    let joined = f.c.nodes[spare as usize - 1].as_ref().unwrap();
    for h in f.segments_of(&id) {
        assert!(joined.node.engine.get_segment(&h).unwrap().is_some());
    }
    // The bundle at upload, then the bundle and the file handed over once: the second
    // hand-over sends nothing the node already holds.
    assert_eq!(joined.node.blob_puts_seen(), 3);
}

/// A move that takes the app's leader off ends with the new replicas still electing one: a
/// file's info (a read as the leader answers it) asked the moment the move answered is served
/// once they have, through the node that joined and through the one that left alike.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_file_is_read_the_moment_a_move_took_its_leader_off() {
    let c = Cluster::start_with(4, more_fuel).await;
    let f = start_with(c).await;
    let (id, sha, _index) = f.put(150_000, 31).await;
    let app = f.node(0).sys(|s| s.apps[&f.app].clone());
    let spare = (1..=4).find(|n| !app.replicas.contains(n)).unwrap();
    let leader = f.leader() as u64 + 1;
    let target: Vec<u64> = app
        .replicas
        .iter()
        .copied()
        .filter(|r| *r != leader)
        .chain([spare])
        .collect();
    let ops = f.c.client(leader as usize - 1);
    ops.use_api_key("ops-secret").await;
    let _moved = ops
        .ops()
        .set_replicas(&f.app, typed(json!(target)), Some(&common::operator_sign))
        .await
        .unwrap();
    for (who, node) in [("joined", spare), ("left", leader)] {
        let info = f.clients[node as usize - 1]
            .apps()
            .file_info(&f.app, &id)
            .await
            .map(wire)
            .unwrap();
        assert_eq!(info["size"], json!(150_000), "{who}");
        assert_eq!(info["sha256"], json!(sha), "{who}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_snapshot_install_carries_the_marks() {
    let mut f = start_with(
        Cluster::start_with(3, |cfg| {
            more_fuel(cfg);
            cfg.raft.snapshot_every = 20;
        })
        .await,
    )
    .await;
    let leader = f.c.app_leader(&f.app).unwrap();
    let lagging = (leader + 1) % 3;
    let lagging_applied = f.c.applied_on(lagging, &f.app);
    f.c.stop(lagging).await;

    let writer = &f.clients[(leader + 2) % 3];
    let r = writer
        .apps()
        .call(
            &f.app,
            "putFile",
            Some(json!({ "len": "70000", "seed": "4" })),
            None,
            None,
        )
        .await
        .unwrap();
    let id = r.result["id"].as_str().unwrap().to_owned();
    let index = r.index;
    for _ in 0..300 {
        let _r = writer
            .apps()
            .call(
                &f.app,
                "putFile",
                Some(json!({ "len": "1", "seed": "1" })),
                None,
                None,
            )
            .await
            .unwrap();
    }
    let g = f.node(leader).hosted(&f.app).unwrap();
    g.snapshot_now().await.unwrap();
    drop(g);

    f.c.restart(lagging, |cfg| cfg.raft.snapshot_every = 1_000_000)
        .await;
    let target = f.c.applied_on(leader, &f.app);
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    loop {
        let group = f.node(lagging).hosted(&f.app);
        let installed = group.as_ref().is_some_and(|g| {
            g.applied() >= target
                && f.node(lagging)
                    .engine
                    .snapshot_file(g.id())
                    .unwrap()
                    .is_some_and(|(index, _, _)| index > lagging_applied)
        });
        if installed {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no snapshot installed"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let mark = f
        .mark(lagging, &id)
        .expect("the mark came with the snapshot");
    assert_eq!(mark.size, 70_000);
    assert!(mark.file.is_some());
    assert_eq!(f.mark(leader, &id), Some(mark));
    // The bytes were pushed while it was down: it fetches them.
    let read = f.read_on(lagging, &id, index).await.unwrap();
    assert_eq!(read["size"], "70000");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn blobs_info_answers_for_a_file_and_blobs_grant_refuses_it() {
    let f = start().await;
    let (id, sha, index) = f.put(100_000, 14).await;
    for i in 0..3 {
        let info = f.clients[i]
            .apps()
            .view(
                &f.app,
                "blobInfo",
                Some(json!({ "id": id })),
                Some(ViewsRequestConsistency::Stale),
                Some(index),
            )
            .await
            .unwrap();
        assert_eq!(
            info.result,
            json!({ "size": "100000", "sha256": sha, "mime": "" }),
            "node {i}"
        );
    }
    let e = f.clients[0]
        .apps()
        .view(
            &f.app,
            "shareFile",
            Some(json!({ "id": id })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("TRAP"), "{e}");
    let none = f.clients[0]
        .apps()
        .view(
            &f.app,
            "blobInfo",
            Some(json!({ "id": "11".repeat(32) })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap();
    assert_eq!(none.result, Value::Null);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_blob_routes_refuse_a_file_id() {
    let f = start().await;
    let (id, _sha, _index) = f.put(100_000, 15).await;
    let alice = &f.clients[0];
    let refused = |e: calimero_client::Error, what: &str| {
        assert_eq!(e.code(), Some("NOT_SUPPORTED"), "{what}: {e}");
    };
    refused(
        alice
            .apps()
            .blob_download(&f.app, &id, None)
            .await
            .unwrap_err(),
        "download",
    );
    // Another node's route answers the same.
    refused(
        f.clients[2]
            .apps()
            .blob_download(&f.app, &id, None)
            .await
            .unwrap_err(),
        "download",
    );
    refused(
        alice.apps().blob_delete(&f.app, &id).await.unwrap_err(),
        "delete",
    );
    // The preimage of the id, uploaded as a blob, would claim the file's id.
    let mut preimage = b"calimero.file.segments.v2\0".to_vec();
    let hashes = f.segments_of(&id);
    preimage.extend_from_slice(&u32::try_from(hashes.len()).unwrap().to_be_bytes());
    for h in &hashes {
        preimage.extend_from_slice(&hex::decode(h).unwrap());
    }
    assert_eq!(sha256_hex(&preimage), id);
    refused(
        alice
            .apps()
            .blob_upload(&f.app, preimage, None)
            .await
            .unwrap_err(),
        "upload",
    );
    // The owner sees the file in the file listing and not in the blob listing.
    let listed = alice.apps().files_list(&f.app).await.map(wire).unwrap();
    assert_eq!(listed["files"].as_array().unwrap().len(), 1, "{listed}");
    assert_eq!(
        alice.apps().blob_list(&f.app).await.map(wire).unwrap()["blobs"],
        json!([])
    );
    for i in 0..3 {
        assert!(f.mark(i, &id).is_some_and(|r| r.file.is_some()), "node {i}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_ciphertext_runs_hold_before_their_entries_is_bounded_and_returned() {
    let f = start().await;
    let leader = f.leader();
    let node = f.node(leader);
    let full = node.pending_file_bytes_left();
    let (_id, _sha, _index) = f.put(100_000, 50).await;
    assert_eq!(
        node.pending_file_bytes_left(),
        full,
        "a finished call kept bytes"
    );

    // Other runs hold all but 150_000 bytes: a bigger file cannot be held, and the call is
    // aborted and retried, not logged.
    node.limit_pending_file_bytes(150_000);
    let applied = f.applied();
    let before = f.blob_counts();
    let e = f.clients[0]
        .apps()
        .call(
            &f.app,
            "putFile",
            Some(json!({ "len": "400000", "seed": "51" })),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("TIMEOUT"), "{e}");
    assert_eq!(f.applied(), applied, "the refused call was logged");
    assert_eq!(f.blob_counts(), before);
    assert_eq!(
        node.pending_file_bytes_left(),
        150_000,
        "a failed run kept bytes"
    );

    // What was left still takes a smaller file, and gives the bytes back.
    let (_id, _sha, _index) = f.put(100_000, 52).await;
    assert_eq!(node.pending_file_bytes_left(), 150_000);
}

/// The file bytes `usage` shows for `payer`.
fn used(usage: &Value, payer: &str) -> u64 {
    usage["fileBytes"][payer].as_u64().unwrap_or(0)
}

fn status(e: calimero_client::Error) -> (u16, String) {
    match e {
        calimero_client::Error::Api { status, code, .. } => (status, code),
        other => panic!("{other:?}"),
    }
}

impl Fixture {
    async fn account(&self) -> String {
        self.clients[0].auth().me().await.map(wire).unwrap()["accountId"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    async fn upload(
        &self,
        via: usize,
        len: usize,
        seed: u64,
    ) -> Result<Value, Box<calimero_client::Error>> {
        let sent = self.clients[via]
            .upload_bytes(&self.app, stream(len, seed))
            .await;
        if let Ok(up) = &sent {
            let _cached = self.find_segments(up["id"].as_str().unwrap());
        }
        sent.map_err(Box::new)
    }

    /// Uploads `stream(len, seed)` as a plain blob through node `via`.
    async fn blob_upload(
        &self,
        via: usize,
        len: usize,
        seed: u64,
    ) -> Result<Value, Box<calimero_client::Error>> {
        self.clients[via]
            .apps()
            .blob_upload(&self.app, stream(len, seed), None)
            .await
            .map(wire)
            .map_err(Box::new)
    }

    /// Who the app's files are charged to: alice's personal organization, where
    /// the app went as it named none, asked of the first node that answers (a
    /// test may stop one, or delete the app).
    async fn payer(&self) -> String {
        for c in &self.clients {
            if let Ok(org) = c.sole_org().await {
                return org;
            }
        }
        panic!("no node answers");
    }

    /// Alice's file bytes, as `/auth/usage` shows them.
    async fn charged(&self) -> u64 {
        let payer = self.payer().await;
        used(
            &self.clients[0].auth().usage().await.map(wire).unwrap(),
            &payer,
        )
    }

    async fn set_file_quota(&self, bytes: u64) {
        let ops = self.c.client(1);
        ops.use_api_key("ops-secret").await;
        let _ok = ops
            .ops()
            .quotas_set(
                typed(json!({ "maxFileBytesPerOrg": bytes })),
                Some(&common::operator_sign),
            )
            .await
            .unwrap();
    }

    /// The file records the replicas hold, summed.
    fn marks(&self) -> usize {
        (0..3)
            .map(|i| {
                let g = self.node(i).hosted(&self.app).unwrap();
                g.read_local(|m, _| {
                    (m.state.component.blobs.records.values())
                        .filter(|r| r.file.is_some())
                        .count()
                })
            })
            .sum()
    }

    /// Waits for the quota's count of alice's file bytes to reach `bytes`.
    async fn until_charged(&self, bytes: u64) {
        crate::harness::poll::eventually(
            crate::harness::poll::EVENTUALLY,
            &format!("charged {bytes}"),
            || async {
                let charged = self.charged().await;
                if charged == bytes {
                    Ok(())
                } else {
                    Err(charged)
                }
            },
        )
        .await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_uploaded_file_is_read_by_the_app_and_stored_as_its_bytes() {
    let f = start().await;
    let plain = stream(LEN, 21);
    let up = f.upload(1, LEN, 21).await.unwrap();
    let id = up["id"].as_str().unwrap().to_owned();
    assert_eq!(up["size"], json!(LEN));
    assert_eq!(up["sha256"], json!(sha256_hex(&plain)));
    let index = up["index"].as_u64().unwrap();

    for i in 0..3 {
        let seen = f.read_on(i, &id, index).await.unwrap();
        assert_eq!(
            seen,
            json!({ "size": LEN.to_string(), "sha256": sha256_hex(&plain) })
        );
    }
    assert!(f.holders(&id).len() >= 2, "held by {:?}", f.holders(&id));
    for i in f.holders(&id) {
        assert!(f.stored(i, &id) == plain, "node {i}");
        assert!(f.mark(i, &id).is_some_and(|r| r.file.is_some()));
    }

    let listed = f.clients[0]
        .apps()
        .files_list(&f.app)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(listed["files"].as_array().unwrap().len(), 1, "{listed}");
    assert_eq!(listed["files"][0]["id"], json!(id));
    assert_eq!(listed["files"][0]["sha256"], json!(sha256_hex(&plain)));
    assert_eq!(f.charged().await, LEN as u64);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_uploaded_file_answers_its_uploader_through_every_node_and_a_made_file_none() {
    let f = start().await;
    let alice = f.account().await;
    let who = |id: String| {
        let f = &f;
        async move {
            let r = f.clients[0]
                .apps()
                .view(
                    &f.app,
                    "uploaderOf",
                    Some(json!({ "id": id })),
                    Some(ViewsRequestConsistency::Strong),
                    None,
                )
                .await
                .unwrap();
            r.result
        }
    };
    let mut ids = Vec::new();
    for via in 0..3 {
        let up = f.upload(via, 5_000, 1).await.unwrap();
        ids.push(up["id"].as_str().unwrap().to_owned());
    }
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 1, "a file is named by its bytes: one file");
    for id in ids {
        assert_eq!(who(id).await, json!(alice));
    }
    let (made, ..) = f.put(5_000, 2).await;
    assert_eq!(who(made).await, Value::Null);
    assert_eq!(who("ab".repeat(32)).await, Value::Null);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_file_is_not_downloadable() {
    let f = start().await;
    let up = f.upload(0, 1000, 1).await.unwrap();
    let e = f.clients[0]
        .apps()
        .blob_download(&f.app, up["id"].as_str().unwrap(), None)
        .await
        .unwrap_err();
    assert_eq!(status(e), (409, "NOT_SUPPORTED".to_owned()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_upload_through_a_node_that_hosts_no_replica_is_stored_on_the_replicas() {
    let c = Cluster::start_with(4, more_fuel).await;
    let f = start_with(c).await;
    let app = f.node(0).sys(|s| s.apps[&f.app].clone());
    let outsider = (1..=4).find(|n| !app.replicas.contains(n)).unwrap() as usize - 1;
    assert!(f.node(outsider).hosted(&f.app).is_none());
    // The outsider asks the first replica: make that one a follower, which names the leader.
    let first = app.replicas[0] as usize - 1;
    let second = app.replicas[1] as usize - 1;
    for _ in 0..30 {
        if f.c.app_leader(&f.app).is_some_and(|l| l != first) {
            break;
        }
        let g = f.node(second).hosted(&f.app).unwrap();
        let _r = g.raft().trigger().elect(false).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    assert_ne!(f.leader(), first, "the first replica still leads");
    let outsider_blobs = f.node(outsider).engine.blob_count().unwrap();
    let up = f.upload(outsider, 100_000, 2).await.unwrap();
    let id = up["id"].as_str().unwrap();
    assert!(f.holders(id).len() >= 2, "held by {:?}", f.holders(id));
    assert!(
        !f.holders(id).contains(&outsider),
        "the outsider stores nothing"
    );
    assert_eq!(
        f.node(outsider).engine.blob_count().unwrap(),
        outsider_blobs
    );
    let seen = f
        .read_on(
            app.replicas[0] as usize - 1,
            id,
            up["index"].as_u64().unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(seen["size"], "100000");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_read_only_key_cannot_upload() {
    let f = start().await;
    let (_id, key) = f.clients[0]
        .auth()
        .apikey_create(
            typed(json!({ "readOnly": true, "apps": [f.app] })),
            Some(&mut *f.passkey.lock().await),
        )
        .await
        .map(|k| (k.key_id, k.key))
        .unwrap();
    let agent = f.c.client(2);
    agent.use_api_key(&key).await;
    let before = (f.blob_counts(), f.marks(), f.charged().await);
    let e = agent
        .upload_bytes(&f.app, stream(5000, 1))
        .await
        .unwrap_err();
    assert_eq!(status(e), (403, "FORBIDDEN".to_owned()));
    assert_eq!((f.blob_counts(), f.marks(), f.charged().await), before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_upload_past_the_quota_is_refused_and_leaves_nothing() {
    let f = start().await;
    f.set_file_quota(10_000).await;
    let before = f.blob_counts();
    let e = f.upload(1, 20_000, 1).await.unwrap_err();
    assert_eq!(status(*e), (429, "QUOTA_EXCEEDED".to_owned()));
    assert_eq!(f.blob_counts(), before);
    f.until("no replica keeps a mark", || f.marks() == 0).await;
    assert_eq!(f.charged().await, 0);

    let _ok = f.upload(0, 6_000, 2).await.unwrap();
    let e = f.upload(2, 6_000, 3).await.unwrap_err();
    assert_eq!(status(*e), (429, "QUOTA_EXCEEDED".to_owned()));
    assert_eq!(f.charged().await, 6_000);
    f.until("one file, marked on three replicas", || f.marks() == 3)
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_creating_a_file_past_the_quota_fails_and_logs_nothing() {
    let f = start().await;
    f.set_file_quota(10_000).await;
    let (_id, _sha, _index) = f.put(6_000, 1).await;
    assert_eq!(f.charged().await, 6_000);
    let (before, applied) = (f.blob_counts(), f.applied());
    let pushes = f.node(f.leader()).file_pushes();
    let e = f.clients[0]
        .apps()
        .call(
            &f.app,
            "putFile",
            Some(json!({ "len": "6000", "seed": "2" })),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("QUOTA_EXCEEDED"), "{e}");
    assert_eq!(
        f.node(f.leader()).file_pushes(),
        pushes,
        "a refused charge pushed bytes"
    );
    assert_eq!(f.blob_counts(), before, "nothing was stored");
    assert_eq!(f.applied(), applied, "nothing was logged");
    f.until("the mark reaches every replica", || f.marks() == 3)
        .await;
    assert_eq!(f.charged().await, 6_000);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unreferenced_file_is_forgotten_after_the_idle_time_and_releases_its_quota() {
    let f = start().await;
    let up = f.upload(0, 30_000, 8).await.unwrap();
    let id = up["id"].as_str().unwrap().to_owned();
    let (kept, _sha, _index) = f.put(2_000, 9).await;
    assert_eq!(f.charged().await, 32_000);
    let _index = f.pass_the_idle_time().await;
    // The unreferenced upload is collected and released; the file a value refers to stays
    // charged, and the run's own unreferenced file (8 bytes) is not due yet.
    f.until("a replica keeps the upload's record", || {
        !f.recorded_anywhere(&id)
    })
    .await;
    f.wait_gone(&id).await;
    f.until_charged(2_000 + 8).await;
    assert!(f.mark(0, &kept).is_some());
    assert!(f.holders(&kept).len() >= 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_segment_an_app_stops_listing_survives_the_next_sweep_and_goes_after_the_grace() {
    let f = start().await;
    let up = f.upload(0, 30_000, 8).await.unwrap();
    let id = up["id"].as_str().unwrap().to_owned();
    let _cached = f.segments_of(&id);
    f.sweep();
    let _index = f.pass_the_idle_time().await;
    f.until("the app forgets the file", || !f.recorded_anywhere(&id))
        .await;
    f.sweep();
    f.sweep();
    assert!(
        !f.holders_of_any(&id).is_empty(),
        "a segment no app lists went before the grace"
    );
    f.wait_gone(&id).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn each_collection_releases_only_what_it_collected() {
    let f = start().await;
    let first = f.upload(0, 30_000, 1).await.unwrap();
    let _index = f.pass_the_idle_time().await;
    f.until_charged(8).await;
    assert!(!f.recorded_anywhere(first["id"].as_str().unwrap()));
    // A later upload and collection leave the eight-byte file of the run that is not due.
    let second = f.upload(0, 20_000, 2).await.unwrap();
    f.until_charged(20_008).await;
    let _index = f.pass_the_idle_time().await;
    f.until_charged(8).await;
    assert!(!f.recorded_anywhere(second["id"].as_str().unwrap()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_file_commands_are_not_methods_anyone_can_call() {
    let f = start().await;
    let _up = f.upload(0, 1_000, 9).await.unwrap();
    let before = (f.applied(), f.charged().await);
    let mark = json!({ "id": "ab".repeat(32), "size": 5, "sha256": "" });
    let args = json!({ "mark": mark });
    let e = f.clients[0]
        .apps()
        .call(&f.app, "__file", Some(args.clone()), None, None)
        .await
        .unwrap_err();
    assert_ne!(e.code(), None, "{e}");
    let e = f.clients[0]
        .apps()
        .view(
            &f.app,
            "__file",
            Some(args),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap_err();
    assert_ne!(e.code(), None, "as a view: {e}");
    assert_eq!((f.applied(), f.charged().await), before);
    f.until("the mark reaches every replica", || f.marks() == 3)
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_upload_whose_commit_failed_before_it_applied_is_retried_without_leaking() {
    let f = start().await;
    f.node(f.leader()).fail_next_mark_commit(1);
    let before: u64 = f.blob_counts().iter().sum();
    let up = f.upload(f.leader(), 20_000, 1).await.unwrap();
    let id = up["id"].as_str().unwrap();
    // The first attempt's bytes and charge were undone; only the answered file remains.
    assert_eq!(f.charged().await, 20_000);
    f.until("the mark reaches every replica", || f.marks() == 3)
        .await;
    let held = f.holders(id).len() as u64;
    f.until("the first attempt's bytes are removed", || {
        f.sweep_past_grace();
        f.blob_counts().iter().sum::<u64>() == before + held
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_upload_whose_commit_failed_after_it_applied_succeeds() {
    let f = start().await;
    f.node(f.leader()).fail_next_mark_commit(2);
    let up = f.upload(f.leader(), 20_000, 1).await.unwrap();
    let id = up["id"].as_str().unwrap();
    f.until("the mark reaches every replica", || f.marks() == 3)
        .await;
    assert_eq!(f.charged().await, 20_000);
    assert!(f.mark(f.leader(), id).is_some());
    assert!(up["index"].as_u64().unwrap() > 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_upload_that_meets_a_recorded_answer_for_its_key_returns_it_and_undoes_its_own() {
    let f = start().await;
    f.node(f.leader()).fail_next_mark_commit(3);
    let before: u64 = f.blob_counts().iter().sum();
    let up = f.upload(f.leader(), 20_000, 1).await.unwrap();
    let recorded = hex::encode(calimero_node::files::file_id(&[[0xab; 32]]));
    assert_eq!(up["id"], json!(recorded), "the recorded answer");
    f.until_charged(0).await;
    f.until("the new file's bytes are removed", || {
        f.sweep_past_grace();
        f.blob_counts().iter().sum::<u64>() == before
    })
    .await;
}

/// An organization with a public app of its own, and a signed-up client of each role.
struct Org {
    app: String,
    guest: Client,
    member: Client,
    stranger: Client,
}

async fn org_with_a_public_app(f: &Fixture) -> Org {
    let alice = &f.clients[0];
    let org = alice
        .orgs()
        .create("Docs", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]
        .as_str()
        .unwrap()
        .to_owned();
    let bundle = alice
        .packages()
        .bundle_put(common::component("fixture-files"))
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps().create(typed(json!({ "name": "open", "bundle": &bundle, "org": org, "grants": [{ "kind": "anyone" }] })))
        .await.map(|a| a.app_id)
        .unwrap();
    let join = |role: &'static str, node: usize, name: &'static str| {
        let org = org.clone();
        async move {
            let (c, _k) = signed_up(&f.c, node, name).await;
            if role != "stranger" {
                let token = alice
                    .orgs()
                    .invite_create(
                        &org,
                        typed(json!({ "role": role })),
                        Some(&mut *f.passkey.lock().await),
                    )
                    .await
                    .map(wire)
                    .unwrap()["token"]
                    .as_str()
                    .unwrap()
                    .to_owned();
                let _r = c.orgs().invite_redeem(&token).await.unwrap();
            }
            c
        }
    };
    Org {
        app,
        guest: join("guest", 1, "gus").await,
        member: join("member", 2, "mia").await,
        stranger: join("stranger", 1, "sam").await,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_members_and_above_upload_to_a_public_app_of_an_organization() {
    let f = start().await;
    let o = org_with_a_public_app(&f).await;
    for (who, c) in [("guest", &o.guest), ("stranger", &o.stranger)] {
        let e = c.upload_bytes(&o.app, stream(5_000, 1)).await.unwrap_err();
        assert_eq!(status(e), (403, "FORBIDDEN".to_owned()), "{who}");
    }
    let _ok = o
        .member
        .upload_bytes(&o.app, stream(5_000, 2))
        .await
        .unwrap();
    let _ok = f.clients[0]
        .upload_bytes(&o.app, stream(5_000, 3))
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_members_and_above_list_the_files_of_a_public_app_of_an_organization() {
    let f = start().await;
    let o = org_with_a_public_app(&f).await;
    let plain = stream(5_000, 3);
    let up = f.clients[0]
        .upload_bytes(&o.app, plain.clone())
        .await
        .unwrap();
    let id = up["id"].as_str().unwrap();

    // A file's hash is the plaintext's: others may not list the files.
    for (who, c) in [("guest", &o.guest), ("stranger", &o.stranger)] {
        let e = c.apps().files_list(&o.app).await.unwrap_err();
        assert_eq!(status(e), (403, "FORBIDDEN".to_owned()), "{who}");
    }
    for (who, c) in [("member", &o.member), ("owner", &f.clients[0])] {
        let listed = c.apps().files_list(&o.app).await.map(wire).unwrap();
        assert_eq!(listed["files"][0]["id"], json!(id), "{who}");
        assert_eq!(
            listed["files"][0]["sha256"],
            json!(sha256_hex(&plain)),
            "{who}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_info_of_a_file_is_its_size_and_hash_for_those_who_list_files_and_unknown_to_the_rest()
{
    let f = start().await;
    let o = org_with_a_public_app(&f).await;
    let plain = stream(5_000, 3);
    let up = f.clients[0]
        .upload_bytes(&o.app, plain.clone())
        .await
        .unwrap();
    let id = up["id"].as_str().unwrap();
    let raw = <[u8; 32]>::try_from(hex::decode(id).unwrap()).unwrap();
    f.until("every replica applied the upload", || {
        (0..f.c.nodes.len())
            .filter_map(|i| f.node(i).hosted(&o.app))
            .all(|g| g.read_local(|m, _| m.state.component.blobs.records.contains_key(&raw)))
    })
    .await;

    for (who, c) in [("member", &o.member), ("owner", &f.clients[0])] {
        let info = c.apps().file_info(&o.app, id).await.map(wire).unwrap();
        assert_eq!(info["size"], json!(5_000), "{who}");
        assert_eq!(info["sha256"], json!(sha256_hex(&plain)), "{who}");
        // Never the key or any content.
        let mut keys: Vec<_> = info.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(keys, ["blobId", "id", "sha256", "size"], "{who}");
    }
    // A caller who may call the app but not list its files may not ask for one either.
    for (who, c) in [("guest", &o.guest), ("stranger", &o.stranger)] {
        let e = c.apps().file_info(&o.app, id).await.unwrap_err();
        assert_eq!(status(e), (403, "FORBIDDEN".to_owned()), "{who}");
    }
    let e = o
        .member
        .apps()
        .file_info(&o.app, &"11".repeat(32))
        .await
        .unwrap_err();
    assert_eq!(status(e), (404, "NOT_FOUND".to_owned()));
    // Downloading it stays refused to everyone.
    for c in [&o.member, &f.clients[0]] {
        let e = c.apps().blob_download(&o.app, id, None).await.unwrap_err();
        assert_eq!(status(e), (409, "NOT_SUPPORTED".to_owned()));
    }
}

/// A replica restarted after an upload committed has not applied it yet; what blob info and the
/// blob list read must still hold the upload, as the leader has it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_info_and_the_list_of_an_upload_are_read_from_the_leader() {
    let mut f = start_with(
        Cluster::start_with(3, |cfg| {
            more_fuel(cfg);
            cfg.raft.heartbeat_ms = 2_000;
            cfg.raft.election_min_ms = 8_000;
            cfg.raft.election_max_ms = 12_000;
        })
        .await,
    )
    .await;
    let leader = f.leader();
    let follower = (leader + 1) % 3;
    // The follower must still be behind when it is read below: hold the app's group on it
    // so the leader cannot replicate to it, however soon it restarts.
    let (url, group) = (
        f.node(follower).config.public_url.clone(),
        f.node(leader).sys(|s| s.apps[&f.app].group),
    );
    calimero_node::testing::hold_raft(&url, group, true);
    f.c.stop(follower).await;
    let owner = &f.clients[leader];
    let plain = owner
        .apps()
        .blob_upload(&f.app, stream(2_000, 7), None)
        .await
        .map(wire)
        .unwrap();
    let file = owner.upload_bytes(&f.app, stream(4_000, 9)).await.unwrap();
    let (plain, file) = (plain["id"].as_str().unwrap(), file["id"].as_str().unwrap());
    f.c.restart(follower, |_| {}).await;
    hosted_after_restart(&f, follower).await;

    let app = f.node(follower).sys(|s| s.apps[&f.app].clone());
    let (plain, file) = (hex_id(plain), hex_id(file));
    let local = f.node(follower).storage_stats(&app).await.unwrap();
    assert!(
        local.blobs.iter().all(|(id, _)| *id != plain),
        "the replica already applied the blob"
    );
    calimero_node::testing::hold_raft(&url, group, false);
    let stats = f.node(follower).storage_stats_strong(&app).await.unwrap();
    assert!(
        stats.blobs.iter().any(|(id, _)| *id == plain),
        "blob unseen"
    );
    assert!(
        stats.files.iter().any(|(id, ..)| *id == file),
        "file unseen"
    );
}

/// Waits until node `i` hosts the app, then answers its group.
async fn hosted_after_restart(f: &Fixture, i: usize) {
    crate::harness::poll::until(
        crate::harness::poll::EVENTUALLY,
        &format!("node {i} hosts the app after its restart"),
        || f.node(i).hosted(&f.app).is_some(),
    )
    .await;
}

fn slow_raft(cfg: &mut calimero_node::Config) {
    more_fuel(cfg);
    cfg.raft.heartbeat_ms = 1_000;
    cfg.raft.election_min_ms = 4_000;
    cfg.raft.election_max_ms = 6_000;
}

fn listed(stats: &Value, id: &[u8; 32]) -> bool {
    let id = hex::encode(id);
    stats["blobs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|b| b[0] == json!(id))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn internal_storage_answers_strongly_only_as_the_leader() {
    let mut f = start_with(Cluster::start_with(3, slow_raft).await).await;
    let leader = f.leader();
    let follower = (leader + 1) % 3;
    // The follower must still be behind when it is read below: hold the app's group on it
    // so the leader cannot replicate to it, however soon it restarts.
    let (url, group) = (
        f.node(follower).config.public_url.clone(),
        f.node(leader).sys(|s| s.apps[&f.app].group),
    );
    calimero_node::testing::hold_raft(&url, group, true);
    f.c.stop(follower).await;
    let up = f.clients[leader]
        .apps()
        .blob_upload(&f.app, stream(2_000, 7), None)
        .await
        .map(wire)
        .unwrap();
    let id = hex_id(up["id"].as_str().unwrap());
    f.c.restart(follower, |_| {}).await;
    hosted_after_restart(&f, follower).await;

    let addr = |i: usize| f.node(0).sys(|s| s.nodes[&(i as u64 + 1)].addr.clone());
    let ask = |strong: Option<bool>| {
        let mut body = json!({ "app": f.app });
        if let Some(s) = strong {
            body["strong"] = json!(s);
        }
        body
    };
    let from = f.node(leader);
    let local = from
        .peer_post(&addr(follower), "internal/storage", &ask(None))
        .await
        .unwrap();
    assert!(!listed(&local, &id), "the replica already applied the blob");
    calimero_node::testing::hold_raft(&url, group, false);
    let refused = from
        .peer_post(&addr(follower), "internal/storage", &ask(Some(true)))
        .await;
    assert!(refused.is_err(), "a follower answered a strong read");
    let strong = f
        .node(follower)
        .peer_post(&addr(leader), "internal/storage", &ask(Some(true)))
        .await
        .unwrap();
    assert!(listed(&strong, &id), "{strong}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_node_that_hosts_no_replica_reads_the_upload_from_the_leader() {
    let mut f = start_with(Cluster::start_with(4, slow_raft).await).await;
    let app = f.node(0).sys(|s| s.apps[&f.app].clone());
    let outsider = (1..=4).find(|n| !app.replicas.contains(n)).unwrap() as usize - 1;
    // The outsider asks the replicas in order: make the first a lagging follower.
    let first = app.replicas[0] as usize - 1;
    let second = app.replicas[1] as usize - 1;
    for _ in 0..30 {
        if f.c.app_leader(&f.app).is_some_and(|l| l != first) {
            break;
        }
        let g = f.node(second).hosted(&f.app).unwrap();
        let _r = g.raft().trigger().elect(false).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    let leader = f.leader();
    assert_ne!(leader, first, "the first replica still leads");
    // The upload is charged in the system log: keep its leader running too.
    for _ in 0..30 {
        if !f.node(first).system.status().is_leader {
            break;
        }
        let _r = f.node(second).system.raft().trigger().elect(false).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    assert!(
        !f.node(first).system.status().is_leader,
        "the first replica still leads the system group"
    );
    f.c.stop(first).await;
    let up = f.clients[leader]
        .apps()
        .blob_upload(&f.app, stream(2_000, 7), None)
        .await
        .map(wire)
        .unwrap();
    let id = hex_id(up["id"].as_str().unwrap());
    f.c.restart(first, |_| {}).await;
    hosted_after_restart(&f, first).await;

    let stats = f.node(outsider).storage_stats_strong(&app).await.unwrap();
    assert!(stats.blobs.iter().any(|(b, _)| *b == id), "blob unseen");
}

fn hex_id(id: &str) -> [u8; 32] {
    <[u8; 32]>::try_from(hex::decode(id).unwrap()).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deleted_apps_sealed_files_leave_every_replica_and_the_quota() {
    let f = start().await;
    let up = f.upload(0, 30_000, 8).await.unwrap();
    let uploaded = up["id"].as_str().unwrap().to_owned();
    let (made, _sha, _index) = f.put(2_000, 9).await;
    assert_eq!(f.charged().await, 32_000);
    assert!(!f.holders(&uploaded).is_empty() && !f.holders(&made).is_empty());

    let _ok = f.clients[0].apps().delete(&f.app).await.unwrap();
    f.wait_gone(&uploaded).await;
    f.wait_gone(&made).await;
    assert_eq!(f.charged().await, 0);
}

const PART: usize = 16 * MIB;

/// The error an upload route answered: status, code and details.
fn refusal(e: impl Into<Box<calimero_client::Error>>) -> (u16, String, Value) {
    match *e.into() {
        calimero_client::Error::Api {
            status,
            code,
            details,
            ..
        } => (status, code, details),
        other => panic!("{other:?}"),
    }
}

type Answer = Result<Value, Box<calimero_client::Error>>;

/// The upload session routes, as a client calls them through node `via`.
impl Fixture {
    async fn begin(&self, via: usize, size: usize) -> Answer {
        self.clients[via]
            .apps()
            .upload_begin(&self.app, size as u64, None)
            .await
            .map(wire)
            .map_err(Box::new)
    }

    async fn begun(&self, via: usize, size: usize) -> String {
        let begun = self.begin(via, size).await.unwrap();
        begun["uploadId"].as_str().unwrap().to_owned()
    }

    async fn put_part(&self, via: usize, upload: &str, k: usize, plain: &[u8]) -> Answer {
        let part = &plain[(k * PART).min(plain.len())..((k + 1) * PART).min(plain.len())];
        self.clients[via]
            .apps()
            .upload_part(&self.app, upload, &k.to_string(), part.to_vec())
            .await
            .map(wire)
            .map_err(Box::new)
    }

    async fn put_all(&self, via: usize, upload: &str, plain: &[u8]) {
        for k in 0..plain.len().div_ceil(PART).max(1) {
            let answer = self.put_part(via, upload, k, plain).await.unwrap();
            assert_eq!(answer, json!({ "next": k + 1 }));
        }
    }

    async fn upload_status(&self, via: usize, upload: &str) -> Answer {
        self.clients[via]
            .apps()
            .upload_status(&self.app, upload)
            .await
            .map(wire)
            .map_err(Box::new)
    }

    async fn complete(&self, via: usize, upload: &str) -> Answer {
        self.clients[via]
            .apps()
            .upload_complete(&self.app, upload)
            .await
            .map(wire)
            .map_err(Box::new)
    }

    /// `complete`, sent again with the same upload after each `503 FILES_UNAVAILABLE` once its
    /// `retryAfter` passed, as a client does; any other refusal, or none landing in 15 s, fails.
    async fn complete_retrying(&self, via: usize, upload: &str) -> Value {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        loop {
            let e = match self.complete(via, upload).await {
                Ok(done) => return done,
                Err(e) => e,
            };
            let (status, code, details) = refusal(e);
            assert_eq!((status, code.as_str()), (503, "FILES_UNAVAILABLE"));
            let after = Duration::from_secs(details["retryAfter"].as_u64().unwrap());
            assert!(
                tokio::time::Instant::now() + after < deadline,
                "complete still answers 503 after 15 s"
            );
            tokio::time::sleep(after).await;
        }
    }

    async fn abort(&self, via: usize, upload: &str) -> Answer {
        self.clients[via]
            .apps()
            .upload_abort(&self.app, upload)
            .await
            .map(wire)
            .map_err(Box::new)
    }

    /// Every segment any running node stores.
    fn stored_segments(&self) -> Vec<(usize, String)> {
        let mut all = Vec::new();
        for i in (0..self.c.nodes.len()).filter(|i| self.c.nodes[*i].is_some()) {
            all.extend((self.node(i).engine.list_segments().unwrap().into_iter()).map(|h| (i, h)));
        }
        all
    }

    async fn until_no_segments(&self) {
        self.until("no node keeps a segment", || {
            self.sweep_past_grace();
            self.stored_segments().is_empty()
        })
        .await;
    }

    async fn until_leader_is_not(&self, old: usize) -> usize {
        crate::harness::poll::found(crate::harness::poll::EVENTUALLY, "a new leader", || {
            self.c.app_leader(&self.app).filter(|i| *i != old)
        })
        .await
    }
}

/// An upload in three parts commits one file mark in one entry, and charges nothing before
/// `complete`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_three_part_upload_commits_one_mark_at_one_index() {
    let f = start_with(Cluster::start_with(3, more_time).await).await;
    let via = (f.leader() + 1) % 3;
    let plain = stream(40 * MIB, 71);
    let begun = f.begin(via, plain.len()).await.unwrap();
    assert_eq!(begun["partBytes"], json!(PART));
    assert_eq!(begun["parts"], json!(3));
    assert!(begun["expiresAt"].is_number(), "{begun}");
    let upload = begun["uploadId"].as_str().unwrap().to_owned();

    f.put_all(via, &upload, &plain).await;
    let status = f.upload_status(via, &upload).await.unwrap();
    assert_eq!(status["next"], json!(3), "{status}");
    assert_eq!(
        (f.marks(), f.charged().await),
        (0, 0),
        "nothing before complete"
    );

    let done = f.complete(via, &upload).await.unwrap();
    let id = done["id"].as_str().unwrap().to_owned();
    assert_eq!(done["size"], json!(plain.len()));
    assert_eq!(done["sha256"], json!(sha256_hex(&plain)));
    let index = done["index"].as_u64().unwrap();
    let _cached = f.find_segments(&id);
    f.until("one mark on each replica", || f.marks() == 3).await;
    assert_eq!(f.charged().await, plain.len() as u64);
    assert_eq!(f.segments_of(&id).len(), 3);
    assert!(f.holders(&id).len() >= 2, "{:?}", f.holders(&id));
    assert_eq!(
        f.read_on(via, &id, index).await.unwrap()["sha256"],
        done["sha256"]
    );

    // A retried complete is the first answer, and marks nothing twice.
    assert_eq!(f.complete(via, &upload).await.unwrap(), done);
    assert_eq!(f.marks(), 3);
    assert_eq!(f.charged().await, plain.len() as u64);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn parts_go_in_order_and_a_resent_part_replays_its_answer() {
    let f = start_with(Cluster::start_with(3, more_time).await).await;
    let plain = stream(20 * MIB, 72);
    let upload = f.begun(1, plain.len()).await;

    let (status, code, details) = refusal(f.put_part(1, &upload, 1, &plain).await.unwrap_err());
    assert_eq!((status, code.as_str()), (409, "PART_OUT_OF_ORDER"));
    assert_eq!(details["next"], json!(0));

    assert_eq!(
        f.put_part(1, &upload, 0, &plain).await.unwrap(),
        json!({ "next": 1 })
    );
    assert_eq!(
        f.put_part(2, &upload, 0, &plain).await.unwrap(),
        json!({ "next": 1 })
    );
    let mut other = plain.clone();
    other[100] ^= 1;
    let (status, code, _) = refusal(f.put_part(1, &upload, 0, &other).await.unwrap_err());
    assert_eq!((status, code.as_str()), (409, "PART_CONFLICT"));
    let (status, code, _) = refusal(f.put_part(1, &upload, 1, &plain[..PART]).await.unwrap_err());
    assert_eq!(
        (status, code.as_str()),
        (400, "BAD_PART"),
        "a last part of the wrong length"
    );

    let (status, code, details) = refusal(f.complete(1, &upload).await.unwrap_err());
    assert_eq!((status, code.as_str()), (409, "UPLOAD_INCOMPLETE"));
    assert_eq!(details["next"], json!(1));

    assert_eq!(
        f.put_part(1, &upload, 1, &plain).await.unwrap(),
        json!({ "next": 2 })
    );
    let done = f.complete(0, &upload).await.unwrap();
    assert_eq!(done["sha256"], json!(sha256_hex(&plain)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_aborted_upload_leaves_no_bytes_and_no_charge() {
    let f = start_with(Cluster::start_with(3, more_time).await).await;
    let plain = stream(40 * MIB, 73);
    let upload = f.begun(1, plain.len()).await;
    for k in 0..2 {
        let _next = f.put_part(1, &upload, k, &plain).await.unwrap();
    }
    assert!(
        !f.stored_segments().is_empty(),
        "parts are stored as they arrive"
    );
    assert_eq!(f.charged().await, 0);

    assert_eq!(f.abort(2, &upload).await.unwrap(), json!({}));
    f.until_no_segments().await;
    assert_eq!((f.charged().await, f.marks()), (0, 0));
    let (status, code, _) = refusal(f.upload_status(1, &upload).await.unwrap_err());
    assert_eq!((status, code.as_str()), (404, "UPLOAD_UNKNOWN"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_upload_id_that_is_not_one_begin_minted_is_unknown_on_every_route() {
    let f = start_with(Cluster::start_with(3, more_time).await).await;
    let via = (f.leader() + 1) % 3;
    let plain = stream(1_000, 91);
    for id in ["..%2F..%2Fx", "a%2Fb", "short"] {
        let answers = [
            f.put_part(via, id, 0, &plain).await,
            f.upload_status(via, id).await,
            f.complete(via, id).await,
            f.abort(via, id).await,
        ];
        for answer in answers {
            let (status, code, _) = refusal(answer.unwrap_err());
            assert_eq!((status, code.as_str()), (404, "UPLOAD_UNKNOWN"), "{id}");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_segment_store_ends_the_session_and_leaves_no_bytes() {
    let f = start_with(Cluster::start_with(3, more_time).await).await;
    let plain = stream(40 * MIB, 77);
    let upload = f.begun(1, plain.len()).await;
    let _next = f.put_part(1, &upload, 0, &plain).await.unwrap();

    // The session lives on the app's leader, whichever node the client asked.
    f.node(f.leader()).fail_next_segment_store();
    let (status, _, _) = refusal(f.put_part(1, &upload, 1, &plain).await.unwrap_err());
    assert!(status >= 500, "{status}");
    let (status, code, _) = refusal(f.put_part(1, &upload, 1, &plain).await.unwrap_err());
    assert_eq!((status, code.as_str()), (404, "UPLOAD_UNKNOWN"));
    f.until_no_segments().await;
    assert_eq!((f.charged().await, f.marks()), (0, 0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_idle_upload_expires_and_leaves_no_bytes_and_no_charge() {
    let f = start_with(Cluster::start_with(3, more_time).await).await;
    let plain = stream(20 * MIB, 74);
    let upload = f.begun(1, plain.len()).await;
    let _next = f.put_part(1, &upload, 0, &plain).await.unwrap();
    assert!(!f.stored_segments().is_empty());

    f.c.advance_all(15 * 60 * 1000 + 1_000);
    f.until_no_segments().await;
    assert_eq!(f.charged().await, 0);
    let (status, code, _) = refusal(f.upload_status(1, &upload).await.unwrap_err());
    assert_eq!((status, code.as_str()), (404, "UPLOAD_UNKNOWN"));
    let (status, code, _) = refusal(f.put_part(1, &upload, 1, &plain).await.unwrap_err());
    assert_eq!((status, code.as_str()), (404, "UPLOAD_UNKNOWN"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn complete_after_the_quota_filled_is_429_with_no_bytes_and_no_charge() {
    let f = start_with(Cluster::start_with(3, more_time).await).await;
    f.set_file_quota(30 * MIB as u64).await;
    let plain = stream(20 * MIB, 75);
    let upload = f.begun(1, plain.len()).await;
    f.put_all(1, &upload, &plain).await;

    // Another file takes the room the session's begin saw.
    let (other, _sha, _index) = f.put(15 * MIB, 76).await;
    let kept = f.segments_of(&other);
    let (status, code, _) = refusal(f.complete(1, &upload).await.unwrap_err());
    assert_eq!((status, code.as_str()), (429, "QUOTA_EXCEEDED"));
    f.until("only the other file's segments remain", || {
        f.sweep_past_grace();
        f.stored_segments().iter().all(|(_, h)| kept.contains(h))
    })
    .await;
    assert_eq!(f.charged().await, 15 * MIB as u64);
    f.until("one file, marked on three replicas", || f.marks() == 3)
        .await;
    let (status, code, _) = refusal(f.upload_status(1, &upload).await.unwrap_err());
    assert_eq!((status, code.as_str()), (404, "UPLOAD_UNKNOWN"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_leader_change_mid_upload_ends_the_session() {
    let mut f = start_with(Cluster::start_with(3, more_time).await).await;
    let leader = f.leader();
    let via = (leader + 1) % 3;
    let plain = stream(40 * MIB, 77);
    let upload = f.begun(via, plain.len()).await;
    let _next = f.put_part(via, &upload, 0, &plain).await.unwrap();

    f.c.stop(leader).await;
    let _new = f.until_leader_is_not(leader).await;
    let (status, code, _) = refusal(f.put_part(via, &upload, 1, &plain).await.unwrap_err());
    assert_eq!((status, code.as_str()), (404, "UPLOAD_UNKNOWN"));
    let (status, code, _) = refusal(f.upload_status(via, &upload).await.unwrap_err());
    assert_eq!((status, code.as_str()), (404, "UPLOAD_UNKNOWN"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_complete_retried_after_a_leader_change_replays_its_answer() {
    let mut f = start_with(Cluster::start_with(3, more_time).await).await;
    let leader = f.leader();
    let via = (leader + 1) % 3;
    let plain = stream(20 * MIB, 78);
    let upload = f.begun(via, plain.len()).await;
    f.put_all(via, &upload, &plain).await;
    let done = f.complete(via, &upload).await.unwrap();

    f.c.stop(leader).await;
    let _new = f.until_leader_is_not(leader).await;
    assert_eq!(f.complete(via, &upload).await.unwrap(), done);
    let payer = f.payer().await;
    let want = plain.len() as u64;
    crate::harness::poll::eventually(crate::harness::poll::EVENTUALLY, "charged once", || async {
        let charged = used(
            &f.clients[via].auth().usage().await.map(wire).unwrap(),
            &payer,
        );
        if charged == want {
            Ok(())
        } else {
            Err(charged)
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_belongs_to_the_account_that_began_it() {
    let f = start().await;
    let o = org_with_a_public_app(&f).await;
    let begun = f.clients[0]
        .apps()
        .upload_begin(&o.app, 1_000, None)
        .await
        .unwrap();
    let upload = begun.upload_id;

    let unknown = |e: calimero_client::Error| {
        let (status, code, _) = refusal(e);
        assert_eq!((status, code.as_str()), (404, "UPLOAD_UNKNOWN"));
    };
    unknown(
        o.member
            .apps()
            .upload_status(&o.app, &upload)
            .await
            .unwrap_err(),
    );
    unknown(
        o.member
            .apps()
            .upload_part(&o.app, &upload, "0", vec![1; 1_000])
            .await
            .unwrap_err(),
    );
    unknown(
        o.member
            .apps()
            .upload_complete(&o.app, &upload)
            .await
            .unwrap_err(),
    );
    unknown(
        o.member
            .apps()
            .upload_abort(&o.app, &upload)
            .await
            .unwrap_err(),
    );
    for (who, c) in [("guest", &o.guest), ("stranger", &o.stranger)] {
        let e = c
            .apps()
            .upload_begin(&o.app, 1_000, None)
            .await
            .unwrap_err();
        assert_eq!(refusal(e).0, 403, "{who}");
    }
    // Still the owner's, untouched.
    let ok = f.clients[0]
        .apps()
        .upload_status(&o.app, &upload)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(ok["next"], json!(0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_app_holds_four_sessions_at_once() {
    let f = start().await;
    let mut open = Vec::new();
    for _ in 0..4 {
        open.push(f.begun(1, 1_000).await);
    }
    let (status, code, _) = refusal(f.begin(1, 1_000).await.unwrap_err());
    assert_eq!((status, code.as_str()), (429, "TOO_MANY_UPLOADS"));
    let _gone = f.abort(1, &open[0]).await.unwrap();
    let _again = f.begun(2, 1_000).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_is_refused_past_the_file_cap_and_a_single_request_past_one_part() {
    let f = start().await;
    let over = calimero_app_host::MAX_FILE_BYTES as usize + 1;
    let (status, code, _) = refusal(f.begin(0, over).await.unwrap_err());
    assert_eq!((status, code.as_str()), (413, "TOO_LARGE"));
    let e = f.clients[0]
        .apps()
        .files_upload(&f.app, stream(PART + 1, 79))
        .await
        .unwrap_err();
    let (status, code, _) = refusal(e);
    assert_eq!((status, code.as_str()), (413, "TOO_LARGE"));
    let ok = f.upload(1, PART, 80).await.unwrap();
    assert_eq!(ok["size"], json!(PART));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn files_are_listed_and_described_under_files_and_leave_the_blob_listing() {
    let f = start().await;
    let plain = stream(5_000, 81);
    let file = f.clients[0]
        .upload_bytes(&f.app, plain.clone())
        .await
        .unwrap();
    let id = file["id"].as_str().unwrap();
    let mut keys: Vec<_> = file.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(keys, ["blobId", "id", "index", "sha256", "size"]);
    let blob = f.clients[0]
        .apps()
        .blob_upload(&f.app, vec![9; 300], None)
        .await
        .map(wire)
        .unwrap();

    let listed = f.clients[1]
        .apps()
        .files_list(&f.app)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(listed["files"].as_array().unwrap().len(), 1, "{listed}");
    assert_eq!(listed["files"][0]["id"], json!(id));
    assert_eq!(listed["files"][0]["sha256"], json!(sha256_hex(&plain)));
    let info = f.clients[2]
        .apps()
        .file_info(&f.app, id)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(info["size"], json!(5_000));
    assert_eq!(info["sha256"], json!(sha256_hex(&plain)));

    let blobs = f.clients[0]
        .apps()
        .blob_list(&f.app)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(blobs["blobs"].as_array().unwrap().len(), 1, "{blobs}");
    assert_eq!(blobs["blobs"][0]["id"], blob["id"]);
    let e = f.clients[0].apps().blob_info(&f.app, id).await.unwrap_err();
    assert_eq!(status(e), (409, "NOT_SUPPORTED".to_owned()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_sealed_query_is_refused_and_stores_nothing() {
    let f = start().await;
    let bytes = stream(5_000, 82);
    let e = f.clients[0]
        .apps()
        .blob_upload(&f.app, bytes, Some(true))
        .await
        .unwrap_err();
    assert_eq!(status(e), (400, "USE_FILES_API".to_owned()));
    let blobs = f.clients[0]
        .apps()
        .blob_list(&f.app)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(blobs["blobs"], json!([]));
    let files = f.clients[0]
        .apps()
        .files_list(&f.app)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(files["files"], json!([]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_complete_whose_commit_failed_before_it_applied_undoes_the_upload() {
    let f = start_with(Cluster::start_with(3, more_time).await).await;
    let leader = f.leader();
    let plain = stream(20 * MIB, 83);
    let upload = f.begun(leader, plain.len()).await;
    f.put_all(leader, &upload, &plain).await;

    f.node(leader).fail_next_mark_commit(1);
    let (status, code, _) = refusal(f.complete(leader, &upload).await.unwrap_err());
    assert_eq!((status, code.as_str()), (503, "UNAVAILABLE"));
    f.until_no_segments().await;
    assert_eq!((f.charged().await, f.marks()), (0, 0));
    let (status, code, _) = refusal(f.complete(leader, &upload).await.unwrap_err());
    assert_eq!((status, code.as_str()), (404, "UPLOAD_UNKNOWN"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unknown_commit_that_never_landed_is_refunded_when_the_session_ends() {
    let f = start_with(Cluster::start_with(3, more_time).await).await;
    let leader = f.leader();
    let plain = stream(20 * MIB, 92);
    let upload = f.begun(leader, plain.len()).await;
    f.put_all(leader, &upload, &plain).await;

    f.node(leader).fail_next_mark_commit(1);
    f.node(leader).fail_next_barrier();
    let (status, _, _) = refusal(f.complete(leader, &upload).await.unwrap_err());
    assert_eq!(status, 503);
    assert_eq!(
        f.charged().await,
        plain.len() as u64,
        "charged until it ends"
    );

    assert_eq!(f.abort(leader, &upload).await.unwrap(), json!({}));
    f.until_no_segments().await;
    f.until_charged(0).await;
    assert_eq!(f.marks(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unknown_commit_that_landed_keeps_its_charge_and_segments_when_the_session_ends() {
    let f = start_with(Cluster::start_with(3, more_time).await).await;
    let leader = f.leader();
    let plain = stream(20 * MIB, 93);
    let upload = f.begun(leader, plain.len()).await;
    f.put_all(leader, &upload, &plain).await;

    f.node(leader).fail_next_mark_commit(2);
    f.node(leader).fail_next_barrier();
    let (status, _, _) = refusal(f.complete(leader, &upload).await.unwrap_err());
    assert_eq!(status, 503);

    assert_eq!(f.abort(leader, &upload).await.unwrap(), json!({}));
    f.until("the mark reaches every replica", || f.marks() == 3)
        .await;
    f.sweep_past_grace();
    assert_eq!(f.charged().await, plain.len() as u64);
    assert!(f.stored_segments().len() >= 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_complete_whose_commit_failed_after_it_applied_succeeds() {
    let f = start_with(Cluster::start_with(3, more_time).await).await;
    let leader = f.leader();
    let plain = stream(20 * MIB, 84);
    let upload = f.begun(leader, plain.len()).await;
    f.put_all(leader, &upload, &plain).await;

    f.node(leader).fail_next_mark_commit(2);
    let done = f.complete(leader, &upload).await.unwrap();
    assert_eq!(done["sha256"], json!(sha256_hex(&plain)));
    f.until("the mark reaches every replica", || f.marks() == 3)
        .await;
    assert_eq!(f.charged().await, plain.len() as u64);
}

/// How many of `hashes` node `i` stores.
fn stored_of(f: &Fixture, i: usize, hashes: &[String]) -> usize {
    let held = f.node(i).engine.list_segments().unwrap();
    hashes.iter().filter(|h| held.contains(h)).count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn parts_are_answered_before_a_slow_replica_has_them_and_complete_waits_for_a_majority() {
    let f = start_with(Cluster::start_with(3, more_time).await).await;
    let leader = f.leader();
    let slow = (leader + 1) % 3;
    f.node(slow).set_peer_blobs(PeerBlobs::Delay(3_000));
    let plain = stream(40 * MIB, 85);
    let upload = f.begun(leader, plain.len()).await;

    f.put_all(leader, &upload, &plain).await;
    assert_eq!(
        f.node(slow).engine.list_segments().unwrap().len(),
        0,
        "the parts were answered before the slow replica took their segments"
    );

    let done = f.complete(leader, &upload).await.unwrap();
    let id = done["id"].as_str().unwrap();
    let _cached = f.find_segments(id);
    assert!(f.holders(id).len() >= 2, "a majority holds every segment");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn with_the_window_full_the_next_parts_answer_waits_for_a_slot() {
    let f = start_with(Cluster::start_with(3, more_time).await).await;
    let leader = f.leader();
    let followers: Vec<usize> = (0..3).filter(|i| *i != leader).collect();
    f.node(leader).set_upload_window(1);
    // Both followers hold a put back, so no majority holds part 0 before the delay passed: a
    // slot frees on a majority, never on a particular replica.
    let delay = Duration::from_secs(3);
    for i in &followers {
        f.node(*i).set_peer_blobs(PeerBlobs::Delay(3_000));
    }
    let plain = stream(40 * MIB, 86);
    let upload = f.begun(leader, plain.len()).await;

    let started = std::time::Instant::now();
    let _next = f.put_part(leader, &upload, 0, &plain).await.unwrap();
    let first: Vec<String> = f.node(leader).engine.list_segments().unwrap();
    assert_eq!(first.len(), 1);
    for i in &followers {
        assert_eq!(
            stored_of(&f, *i, &first),
            0,
            "part 0 answered while it is on the way"
        );
    }

    let _next = f.put_part(leader, &upload, 1, &plain).await.unwrap();
    assert!(
        started.elapsed() >= delay,
        "part 1 was answered before part 0 could reach a majority"
    );
    let holding = (0..3).filter(|i| stored_of(&f, *i, &first) == 1).count();
    assert!(
        holding >= 2,
        "part 1 was answered once part 0 was on a majority, not on {holding} nodes"
    );
}

/// The other order: the segment was new when this session stored it, and someone else stored
/// the same bytes before the session ended.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_aborted_upload_keeps_a_segment_another_writer_stored_after_it() {
    let f = start().await;
    let leader = f.leader();
    let node = f.node(leader);
    let app = node.sys(|s| s.apps[&f.app].clone());
    let plain = stream(100_000, 77);
    let upload = f.begun(leader, plain.len()).await;
    f.put_all(leader, &upload, &plain).await;
    let body = axum::body::Bytes::from(plain);
    let (mark, _hold) = node.store_body(&app, body, "other", None).await.unwrap();
    assert_eq!(f.abort(leader, &upload).await.unwrap(), json!({}));
    // The session's removal of its segments runs in the background.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let held = node.engine.get_segment(&mark.segments[0]).unwrap();
    assert!(held.is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_upload_aborted_mid_pipeline_leaves_no_bytes_and_no_charge() {
    let f = start_with(Cluster::start_with(3, more_time).await).await;
    let leader = f.leader();
    let slow = (leader + 1) % 3;
    f.node(slow).set_peer_blobs(PeerBlobs::Delay(2_000));
    let plain = stream(40 * MIB, 87);
    let upload = f.begun(leader, plain.len()).await;
    for k in 0..2 {
        let _next = f.put_part(leader, &upload, k, &plain).await.unwrap();
    }

    assert_eq!(f.abort(leader, &upload).await.unwrap(), json!({}));
    f.until_no_segments().await;
    assert_eq!((f.charged().await, f.marks()), (0, 0));
    let (status, code, _) = refusal(f.upload_status(leader, &upload).await.unwrap_err());
    assert_eq!((status, code.as_str()), (404, "UPLOAD_UNKNOWN"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_push_is_retried_and_complete_answers_503_until_it_lands() {
    let f = start_with(Cluster::start_with(3, more_time).await).await;
    let leader = f.leader();
    // `complete` gives up on the refused pushes after 3 s here, not the 20 s a cluster waits.
    f.node(leader)
        .set_upload_complete_wait(Duration::from_secs(3));
    for i in (0..3).filter(|i| *i != leader) {
        f.node(i).set_peer_blobs(PeerBlobs::Refuse);
    }
    let plain = stream(20 * MIB, 88);
    let upload = f.begun(leader, plain.len()).await;
    f.put_all(leader, &upload, &plain).await;

    let (status, code, _) = refusal(f.complete(leader, &upload).await.unwrap_err());
    assert_eq!((status, code.as_str()), (503, "FILES_UNAVAILABLE"));
    assert_eq!(
        (f.charged().await, f.marks()),
        (0, 0),
        "nothing before every segment is on a majority"
    );

    for i in (0..3).filter(|i| *i != leader) {
        f.node(i).set_peer_blobs(PeerBlobs::Accept);
    }
    // The pushes went on in the background with backoff (up to `PUSH_RETRY_MAX`, 5 s, longer
    // than this 3 s wait): a `complete` can still answer 503 until the next attempt lands, so
    // the client retries with the same key, as the 503 says.
    let done = f.complete_retrying(leader, &upload).await;
    assert_eq!(done["sha256"], json!(sha256_hex(&plain)));
    f.until("one mark on each replica", || f.marks() == 3).await;
    assert_eq!(f.charged().await, plain.len() as u64);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_owner_exports_a_sealed_file_and_reads_exactly_its_plaintext() {
    let f = start().await;
    // Just past one segment of plaintext, so the file is two segments.
    for (len, seed) in [(LEN, 31), (17 * MIB + 123, 32)] {
        let up = f.upload(0, len, seed).await.unwrap();
        let id = up["id"].as_str().unwrap();
        for client in &f.clients {
            let got = client.export_file(&f.app, id).await.unwrap();
            assert!(got == stream(len, seed), "{len} bytes through a node");
        }
        assert_eq!(f.segments_of(id).len(), if len > 16 * MIB { 2 } else { 1 });
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_export_answer_is_the_files_record() {
    let f = start().await;
    let up = f.upload(0, 5_000, 33).await.unwrap();
    let id = up["id"].as_str().unwrap();
    let answer = f.clients[0]
        .apps()
        .exports_export(&f.app, id, None)
        .await
        .map(wire)
        .unwrap();
    let mut keys: Vec<_> = answer.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(keys, ["app", "id", "segments", "sha256", "size"]);
    assert_eq!(answer["segments"], json!(f.segments_of(id)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stranger_on_a_public_app_cannot_export_or_fetch_segments() {
    let f = start().await;
    let o = org_with_a_public_app(&f).await;
    let up = f.clients[0]
        .upload_bytes(&o.app, stream(5_000, 3))
        .await
        .unwrap();
    let id = up["id"].as_str().unwrap();
    for (who, c) in [("guest", &o.guest), ("stranger", &o.stranger)] {
        let e = c.export_file(&o.app, id).await.unwrap_err();
        assert_eq!(status(e), (403, "FORBIDDEN".to_owned()), "{who} export");
        let e = c.apps().exports_export(&o.app, id, None).await.unwrap_err();
        assert_eq!(status(e), (403, "FORBIDDEN".to_owned()), "{who} raw export");
        let e = c
            .apps()
            .exports_segment(&o.app, id, "0", None)
            .await
            .unwrap_err();
        assert_eq!(status(e), (403, "FORBIDDEN".to_owned()), "{who} segment");
    }
    for (who, c) in [("member", &o.member), ("owner", &f.clients[0])] {
        assert!(
            c.export_file(&o.app, id).await.unwrap() == stream(5_000, 3),
            "{who}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn exporting_a_file_the_app_does_not_hold_answers_404() {
    let f = start().await;
    let alice = &f.clients[0];
    let blob = alice
        .apps()
        .blob_upload(&f.app, vec![7; 100], None)
        .await
        .map(wire)
        .unwrap();
    let up = f.upload(0, 5_000, 34).await.unwrap();
    let real = up["id"].as_str().unwrap();
    let missing = "11".repeat(32);
    for id in [missing.as_str(), blob["id"].as_str().unwrap()] {
        let e = alice.export_file(&f.app, id).await.unwrap_err();
        assert_eq!(status(e), (404, "NOT_FOUND".to_owned()), "{id}");
        let e = alice
            .apps()
            .exports_segment(&f.app, id, "0", None)
            .await
            .unwrap_err();
        assert_eq!(status(e), (404, "NOT_FOUND".to_owned()), "{id} segment");
    }
    let e = alice
        .apps()
        .exports_segment(&f.app, real, "1", None)
        .await
        .unwrap_err();
    assert_eq!(status(e), (404, "NO_SUCH_SEGMENT".to_owned()));
    let e = alice
        .apps()
        .exports_segment(&f.app, real, "x", None)
        .await
        .unwrap_err();
    assert_eq!(status(e), (404, "NO_SUCH_SEGMENT".to_owned()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn exports_are_rate_limited() {
    let f = start().await;
    let up = f.upload(0, 5_000, 36).await.unwrap();
    let mut refused = None;
    for n in 0..60 {
        match f.clients[0]
            .apps()
            .exports_export(&f.app, up["id"].as_str().unwrap(), None)
            .await
        {
            Ok(_) => {}
            Err(e) => {
                refused = Some((n, status(e)));
                break;
            }
        }
    }
    let (n, refusal) = refused.expect("a loop of exports is stopped");
    assert_eq!(refusal, (429, "TOO_MANY_EXPORTS".to_owned()));
    assert!((20..=45).contains(&n), "stopped after {n}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_uploaded_blob_is_charged_to_the_payer_and_its_delete_gives_it_back() {
    let f = start().await;
    let up = f.blob_upload(1, 6_000, 31).await.unwrap();
    f.until_charged(6_000).await;
    // The same bytes again: the app holds one blob, charged once.
    let _again = f.blob_upload(2, 6_000, 31).await.unwrap();
    let _more = f.blob_upload(0, 2_000, 32).await.unwrap();
    f.until_charged(8_000).await;

    let id = up["id"].as_str().unwrap();
    let _logged = f.clients[0].apps().blob_delete(&f.app, id).await.unwrap();
    f.until_charged(2_000).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_blob_upload_past_the_quota_is_refused_and_stores_nothing() {
    let f = start().await;
    f.set_file_quota(10_000).await;
    let before = f.blob_counts();
    let e = f.blob_upload(1, 20_000, 33).await.unwrap_err();
    assert_eq!(status(*e), (429, "QUOTA_EXCEEDED".to_owned()));
    assert_eq!(f.blob_counts(), before, "a refused upload stored bytes");
    f.until_charged(0).await;

    let _ok = f.blob_upload(0, 6_000, 34).await.unwrap();
    let e = f.blob_upload(2, 6_000, 35).await.unwrap_err();
    assert_eq!(status(*e), (429, "QUOTA_EXCEEDED".to_owned()));
    f.until_charged(6_000).await;
    let listed = f.clients[0]
        .apps()
        .blob_list(&f.app)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(
        listed["blobs"].as_array().map(Vec::len),
        Some(1),
        "{listed}"
    );
}

/// The segments node `i` is missing, as its last repair pass left `/ops/metrics`.
async fn segments_missing(f: &Fixture, i: usize) -> u64 {
    let ops = f.c.client(i);
    ops.use_api_key("ops-secret").await;
    let text = ops.ops().metrics().await.unwrap();
    text.lines()
        .find_map(|l| l.strip_prefix("calimero_segments_missing "))
        .expect("no calimero_segments_missing line")
        .parse()
        .unwrap()
}

fn forget_segments(f: &Fixture, i: usize, id: &str) {
    for h in f.segments_of(id) {
        f.node(i).engine.delete_segment(&h).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repair_pass_restores_the_segments_a_follower_lost_and_it_serves_the_file_alone() {
    let mut f = start().await;
    let (id, sha, index) = f.put(500_000, 5).await;
    f.read_on(2, &id, index).await.unwrap();
    forget_segments(&f, 2, &id);
    assert!(!f.holders(&id).contains(&2));
    f.node(2).repair_segments().await;
    assert!(f.holders(&id).contains(&2), "the pass restored nothing");
    f.c.stop(0).await;
    f.c.stop(1).await;
    let bytes = f.node(2).read_sealed_file(&f.app, &id, 1).unwrap();
    assert_eq!(sha256_hex(&bytes), sha);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_follower_that_applied_the_record_but_never_got_the_segments_is_repaired() {
    let f = start().await;
    let follower = (0..3).find(|i| *i != f.leader()).unwrap();
    f.node(follower).set_peer_blobs(PeerBlobs::Refuse);
    let (id, _sha, index) = f.put(500_000, 6).await;
    applied_on(&f, follower, index).await;
    f.node(follower).set_peer_blobs(PeerBlobs::Accept);
    assert!(f.mark(follower, &id).is_some());
    assert!(!f.holders(&id).contains(&follower), "the push got through");
    f.node(follower).repair_segments().await;
    assert!(f.holders(&id).contains(&follower));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_segment_no_replica_can_supply_stays_missing_and_is_counted_without_stalling_the_pass() {
    let f = start().await;
    let (id, _sha, index) = f.put(500_000, 7).await;
    f.read_on(1, &id, index).await.unwrap();
    for i in 0..3 {
        forget_segments(&f, i, &id);
    }
    let n = f.segments_of(&id).len() as u64;
    for _ in 0..2 {
        let pass = f.node(1).repair_segments();
        tokio::time::timeout(Duration::from_secs(10), pass)
            .await
            .expect("the pass stalled");
        assert!(!f.holders_of_any(&id).contains(&1));
        assert_eq!(segments_missing(&f, 1).await, n);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_node_that_hosts_no_replica_fetches_nothing() {
    let f = start_with(Cluster::start_with(4, more_fuel).await).await;
    let app = f.node(0).sys(|s| s.apps[&f.app].clone());
    let outsider = (1..=4).find(|n| !app.replicas.contains(n)).unwrap() as usize - 1;
    let (_id, _sha, index) = f.put(500_000, 9).await;
    applied_on(&f, f.leader(), index).await;
    f.node(outsider).repair_segments().await;
    assert!(f.node(outsider).engine.list_segments().unwrap().is_empty());
    assert_eq!(segments_missing(&f, outsider).await, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pass_fetches_at_most_its_limit_and_the_next_one_continues() {
    let f = start_with(Cluster::start_with(3, more_time).await).await;
    let (id, _sha, index) = f.put(20 * MIB, 10).await;
    f.read_on(2, &id, index).await.unwrap();
    forget_segments(&f, 2, &id);
    let all = f.segments_of(&id);
    assert!(all.len() >= 2);
    let held = || {
        (all.iter())
            .filter(|h| f.node(2).engine.get_segment(h).unwrap().is_some())
            .count()
    };
    f.node(2).repair_segments_up_to(1).await;
    assert_eq!(held(), 1);
    assert_eq!(segments_missing(&f, 2).await, all.len() as u64 - 1);
    f.node(2).repair_segments_up_to(1).await;
    assert_eq!(held(), 2.min(all.len()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_missing_count_is_on_ops_metrics_and_returns_to_zero_after_repair() {
    let f = start().await;
    let (id, _sha, index) = f.put(500_000, 11).await;
    f.read_on(2, &id, index).await.unwrap();
    assert_eq!(segments_missing(&f, 2).await, 0);
    forget_segments(&f, 2, &id);
    f.node(2).repair_segments_up_to(0).await;
    assert_eq!(
        segments_missing(&f, 2).await,
        f.segments_of(&id).len() as u64
    );
    f.node(2).repair_segments().await;
    assert_eq!(segments_missing(&f, 2).await, 0);
}

impl Fixture {
    /// Runs node `r`'s repair pass while `during` runs, the other replicas slow to serve a segment.
    async fn repair_while(&self, r: usize, during: impl std::future::Future<Output = ()>) {
        let others = || (0..3).filter(|i| *i != r);
        for i in others() {
            self.node(i)
                .set_peer_blobs(PeerBlobs::DelayServe(SLOW_SERVE_MS));
        }
        tokio::join!(self.node(r).repair_segments(), async {
            tokio::time::sleep(Duration::from_millis(300)).await;
            during.await;
        });
        for i in others() {
            self.node(i).set_peer_blobs(PeerBlobs::Accept);
        }
    }

    /// Forgets files `ids` and passes the idle time, until node `i` applied the collection.
    async fn collect(&self, i: usize, ids: &[&str]) {
        for id in ids {
            let _forgot = self.clients[0]
                .apps()
                .call(
                    &self.app,
                    "forgetFile",
                    Some(json!({ "id": id })),
                    None,
                    None,
                )
                .await
                .unwrap();
        }
        let index = self.pass_the_idle_time().await;
        applied_on(self, i, index).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pass_never_deletes_the_segments_an_upload_stores_meanwhile() {
    let f = start().await;
    let r = (f.leader() + 1) % 3;
    let (a, _, ia) = f.put(200_000, 21).await;
    let (b, _, ib) = f.put(200_000, 22).await;
    f.read_on(r, &a, ia).await.unwrap();
    f.read_on(r, &b, ib).await.unwrap();
    let held: Vec<(String, Vec<u8>)> = [&a, &b]
        .iter()
        .flat_map(|id| f.segments_of(id))
        .map(|h| {
            let bytes = f.node(f.leader()).engine.get_segment(&h).unwrap().unwrap();
            (h, bytes)
        })
        .collect();
    forget_segments(&f, r, &a);
    forget_segments(&f, r, &b);
    f.repair_while(r, async {
        f.collect(r, &[&a, &b]).await;
        // What an upload of the same bytes stores meanwhile: no file lists it, nothing pins it.
        for (h, bytes) in &held {
            f.node(r).engine.put_segment(h, bytes).unwrap();
        }
    })
    .await;
    for (h, _) in &held {
        assert!(
            f.node(r).engine.get_segment(h).unwrap().is_some(),
            "the pass deleted a segment an upload stored"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_file_collected_while_the_pass_fetches_leaves_its_segment_to_the_sweep() {
    let f = start().await;
    let r = (f.leader() + 1) % 3;
    let (id, _sha, index) = f.put(200_000, 23).await;
    f.read_on(r, &id, index).await.unwrap();
    forget_segments(&f, r, &id);
    f.repair_while(r, f.collect(r, &[&id])).await;
    assert!(
        f.holders_of_any(&id).contains(&r),
        "the pass fetched nothing or deleted it"
    );
    let now = std::time::Instant::now();
    f.node(r).sweep_segments_at(now);
    f.node(r)
        .sweep_segments_at(now + SEGMENT_GRACE - Duration::from_secs(1));
    assert!(f.holders_of_any(&id).contains(&r), "swept before its grace");
    f.node(r)
        .sweep_segments_at(now + SEGMENT_GRACE + Duration::from_secs(1));
    assert!(
        !f.holders_of_any(&id).contains(&r),
        "the sweep kept the segment of a collected file"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_collected_file_a_lagging_peer_still_serves_is_not_fetched_back() {
    let f = start().await;
    let leader = f.leader();
    let (r, lagging) = ((leader + 1) % 3, (leader + 2) % 3);
    let (id, _sha, index) = f.put(200_000, 24).await;
    f.read_on(r, &id, index).await.unwrap();
    f.read_on(lagging, &id, index).await.unwrap();
    let url = f.node(lagging).config.public_url.clone();
    let group = f.node(leader).sys(|s| s.apps[&f.app].group);
    calimero_node::testing::hold_raft(&url, group, true);
    f.collect(r, &[&id]).await;
    assert!(f.mark(lagging, &id).is_some(), "the peer already collected");
    forget_segments(&f, r, &id);
    f.node(r).repair_segments().await;
    calimero_node::testing::hold_raft(&url, group, false);
    assert!(
        !f.holders_of_any(&id).contains(&r),
        "a collected file came back"
    );
}

/// A client timeout well under `STALLED_SERVE_MS`, so a stalled peer fails inside the test.
fn short_peer_timeout(cfg: &mut calimero_node::Config) {
    more_fuel(cfg);
    calimero_node::testing::shared_http_timeout(&cfg.data_dir, Duration::from_secs(2));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_peer_that_stalls_does_not_keep_the_pass_from_asking_the_next() {
    let f = start_with(Cluster::start_with(3, short_peer_timeout).await).await;
    let r = (f.leader() + 1) % 3;
    let (id, _sha, index) = f.put(200_000, 26).await;
    f.read_on(r, &id, index).await.unwrap();
    // Either peer may be asked first: each takes a turn at stalling.
    for stalled in (0..3).filter(|i| *i != r) {
        forget_segments(&f, r, &id);
        f.node(stalled)
            .set_peer_blobs(PeerBlobs::DelayServe(STALLED_SERVE_MS));
        f.node(r).repair_segments().await;
        f.node(stalled).set_peer_blobs(PeerBlobs::Accept);
        assert!(
            f.holders(&id).contains(&r),
            "peer {stalled} stalled and the pass gave up on the file"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_peer_that_answers_the_wrong_bytes_is_skipped_for_the_next() {
    let f = start().await;
    let r = (f.leader() + 1) % 3;
    let (id, _sha, index) = f.put(200_000, 27).await;
    f.read_on(r, &id, index).await.unwrap();
    for wrong in (0..3).filter(|i| *i != r) {
        forget_segments(&f, r, &id);
        f.node(wrong).set_peer_blobs(PeerBlobs::ServeWrong);
        f.node(r).repair_segments().await;
        f.node(wrong).set_peer_blobs(PeerBlobs::Accept);
        assert!(
            f.holders(&id).contains(&r),
            "peer {wrong} answered wrong bytes and the pass gave up on the file"
        );
    }
    let other = (0..3).filter(|i| *i != r);
    other.for_each(|i| f.node(i).set_peer_blobs(PeerBlobs::ServeWrong));
    forget_segments(&f, r, &id);
    f.node(r).repair_segments().await;
    assert!(!f.holders_of_any(&id).contains(&r), "wrong bytes were kept");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_ends_a_pass_that_waits_on_a_slow_replica() {
    let f = start().await;
    let r = (f.leader() + 1) % 3;
    let (id, _sha, index) = f.put(200_000, 25).await;
    f.read_on(r, &id, index).await.unwrap();
    forget_segments(&f, r, &id);
    for i in (0..3).filter(|i| *i != r) {
        f.node(i).set_peer_blobs(PeerBlobs::DelayServe(8_000));
    }
    let stop = tokio_util::sync::CancellationToken::new();
    let later = stop.clone();
    drop(tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        later.cancel();
    }));
    let began = std::time::Instant::now();
    f.node(r).repair_segments_until(&stop).await;
    assert!(
        began.elapsed() < Duration::from_secs(3),
        "the pass ignored the stop"
    );
}
