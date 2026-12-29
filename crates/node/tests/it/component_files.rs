//! Files of a component app on a cluster, through the client and the `files` fixture
//! (`apps/fixture-files`): stored on the replicas before the entry, retained by `BlobRef` and
//! collected when nothing refers to them. A guest reads a sealed file only inside a compute run
//! (`compute_runs.rs`), so these tests read through the provider such a run uses.

// Tests corrupt or drop a node's stored bytes directly, off any runtime path.
#![allow(clippy::disallowed_methods)]

use crate::common;
use crate::common::ExportFile;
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
use common::{cut_log, signed_up, stream, typed, wire, Cluster};
use serde_json::{json, Value};

mod bytes_bodies;
mod joins;
mod replica_moves;
mod streamed_views;
mod xcall_bytes;

const MIB: usize = 1024 * 1024;
const SLOW_SERVE_MS: u64 = 2_000; // a slow replica the pass waits on
const STALLED_SERVE_MS: u64 = 5_000; // outlasts the test's 2 s peer timeout
/// Not a multiple of the 64 KiB chunk, so the last chunk is a short one.
const LEN: usize = 3 * MIB + MIB / 2 + 1000;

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

/// A node's configuration for apps on one replica, as one made while the cluster had one node.
fn alone(cfg: &mut calimero_node::Config) {
    more_fuel(cfg);
    cfg.replicas = 1;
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
        self.put_through(0, len, seed).await
    }

    async fn put_through(&self, i: usize, len: usize, seed: u64) -> (String, String, u64) {
        let r = self.clients[i]
            .apps()
            .call(
                &self.app,
                "putFile",
                Some(json!({ "len": len.to_string(), "seed": seed.to_string() })),
                None,
                None,
                None,
            )
            .await
            .unwrap();
        let id = r.result["id"].as_str().unwrap().to_owned();
        // A leader that stepped down right after its answer no longer serves its copy.
        self.until("a node serves the file's record", || {
            self.find_segments(&id).is_some()
        })
        .await;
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
            .map(|r| r.file.segments);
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

    /// Waits until every node applied entry `index`: a peer serves a segment only once its
    /// applied state lists it, so a lagging one is no source for the pass.
    async fn applied_everywhere(&self, index: u64) {
        for i in 0..self.c.nodes.len() {
            applied_on(self, i, index).await;
        }
    }

    fn node(&self, i: usize) -> &calimero_node::Node {
        &self.c.nodes[i].as_ref().unwrap().node
    }

    /// The app's blob record of file `id` on node `i`.
    fn mark(&self, i: usize, id: &str) -> Option<BlobRecord> {
        let raw = <[u8; 32]>::try_from(hex::decode(id).unwrap()).unwrap();
        let g = self.node(i).hosted_even_empty(&self.app)?;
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
        let mark = &record.file;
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
    let app = node.sys(|s| s.apps.records[&f.app].clone());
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
        let _applied = f.c.caught_up_on(i, &f.app).await;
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
        .call(
            &f.app,
            "forgetFile",
            Some(json!({ "id": id })),
            None,
            None,
            None,
        )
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
    f.c.forget_segments(&f.segments_of(&id));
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
        .call(
            &f.app,
            "putFile",
            Some(args.clone()),
            Some("k1"),
            None,
            None,
        )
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
        .call(&f.app, "putFile", Some(args), Some("k1"), None, None)
        .await
        .unwrap();
    assert!(r.index > applied);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_replica_that_takes_no_file_in_time_fails_no_call_and_is_waited_for_once() {
    // The silent replica's connections outlast the whole push.
    let configure = |cfg: &mut calimero_node::Config| {
        more_time(cfg);
        calimero_node::testing::shared_http_timeout(&cfg.data_dir, Duration::from_secs(30));
    };
    let f = start_with(Cluster::start_with(3, configure).await).await;
    let silent = (0..3).find(|i| *i != f.leader()).unwrap();
    f.node(silent).set_peer_blobs(PeerBlobs::Delay(60_000));
    let pushes = f.node(f.leader()).file_pushes();
    let before = f.node(silent).blob_puts_seen();
    let (id, _sha, _index) = f.put(40 * MIB, 5).await;
    assert_eq!(f.segments_of(&id).len(), 3);
    assert_eq!(f.node(f.leader()).file_pushes(), pushes + 1);
    let sent = f.node(silent).blob_puts_seen() - before;
    assert!(
        sent <= 2,
        "it was late with the first two, then sent {sent}"
    );
}

/// A replica that hangs costs a row of calls one wait, not one a call, and lacks nothing after.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hanging_replica_is_not_waited_for_by_every_call() {
    let configure = |cfg: &mut calimero_node::Config| {
        more_time(cfg);
        calimero_node::testing::shared_http_timeout(&cfg.data_dir, Duration::from_secs(30));
    };
    let f = start_with(Cluster::start_with(3, configure).await).await;
    let silent = (0..3).find(|i| *i != f.leader()).unwrap();
    f.node(silent).set_peer_blobs(PeerBlobs::Delay(60_000));
    let before = f.node(silent).blob_puts_seen();
    let started = std::time::Instant::now();
    let mut ids = Vec::new();
    for seed in 200..210 {
        ids.push(f.put(6_000, seed).await.0);
    }
    let took = started.elapsed();
    assert!(took < Duration::from_secs(5), "ten calls took {took:?}");
    assert!(f.node(silent).blob_puts_seen() > before, "it was sent none");
    f.node(silent).set_peer_blobs(PeerBlobs::Accept);
    ids.push(f.put(6_000, 210).await.0);
    for id in &ids {
        crate::harness::poll::until(Duration::from_secs(20), "it holds every file", || {
            f.holders(id).contains(&silent)
        })
        .await;
    }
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
    answer_as_node(f, from, to, method, path, body).await.0
}

/// [`as_node`] with what was answered.
async fn answer_as_node(
    f: &Fixture,
    from: usize,
    to: usize,
    method: reqwest::Method,
    path: &str,
    body: Vec<u8>,
) -> (u16, String) {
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
        f.node(from).sealed_peer_proof(),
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
    let answer = channel.execute(request.build().unwrap()).await.unwrap();
    (answer.status().as_u16(), answer.text().await.unwrap())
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

/// A call whose group stops taking proposals once its file is stored is answered `503`, and its
/// bytes are neither charged nor kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_refused_as_its_groups_proposals_end_leaves_no_file() {
    let f = start().await;
    let node = Arc::clone(&f.c.nodes[f.leader()].as_ref().unwrap().node);
    let (before, charged, applied) = (f.blob_counts(), f.charged().await, f.applied());
    let req = CallRequest::new(
        f.app.clone(),
        "putFile".to_owned(),
        json!({ "len": "100000", "seed": "41" }),
        Caller::Account {
            account: f.account().await,
        },
    );
    let (reached, release) = node.hold_next_file_push();
    // In a task of its own: the call holds its thread while it stores the file.
    let called = tokio::spawn({
        let node = Arc::clone(&node);
        async move { node.call_component(&req).await }
    });
    reached.notified().await;
    assert!(f.charged().await > charged, "the file is counted");
    node.hosted(&f.app).unwrap().end_proposals();
    release.notify_one();
    let e = called.await.unwrap().unwrap_err();
    assert_eq!((e.status, e.code.as_str()), (503, "UNAVAILABLE"), "{e}");
    f.until_charged(charged).await;
    f.until("the refused call left its bytes behind", || {
        f.sweep_past_grace();
        f.blob_counts() == before
    })
    .await;
    assert_eq!(f.applied(), applied, "nothing was logged");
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
        .sys(|s| s.apps.records[&f.app].clone());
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
        .sys(|s| s.apps.records[&f.app].clone());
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
    let joined = f.c.nodes[spare as usize - 1].as_ref().unwrap();
    // An upload needs only a majority of the nodes, so its push may have missed this one.
    let before = joined.node.blob_puts_seen();
    let _moved = ops
        .ops()
        .set_replicas(&f.app, typed(json!(target)), Some(&common::operator_sign))
        .await
        .unwrap();
    for h in f.segments_of(&id) {
        assert!(joined.node.engine.get_segment(&h).unwrap().is_some());
    }
    // The bundle and the file, once each: the second hand-over sends nothing the node
    // already holds.
    assert_eq!(joined.node.blob_puts_seen() - before, 2);
}

/// A move onto fewer nodes leaves every file on each of them, one it never got included: files
/// reach a majority of the replicas, not all of them, and the nodes that leave delete theirs.
/// Here the leader and a follower that stay both lack it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_move_onto_fewer_nodes_brings_each_the_files_it_lacks() {
    let five = |cfg: &mut calimero_node::Config| {
        more_fuel(cfg);
        cfg.replicas = 5;
    };
    let f = start_with(Cluster::start_with(5, five).await).await;
    let (id, _sha, _index) = f.put(150_000, 30).await;
    let segments = f.segments_of(&id);
    f.until("every replica holds the file", || f.holders(&id).len() == 5)
        .await;
    let leader = f.leader();
    let stay = [leader, (leader + 1) % 5, (leader + 2) % 5];
    for i in &stay[..2] {
        for h in &segments {
            f.node(*i).engine.delete_segment(h).unwrap();
        }
    }
    let ops = f.c.client(leader);
    ops.use_api_key("ops-secret").await;
    let to = stay.iter().map(|i| *i as u64 + 1).collect();
    let _moved = ops
        .ops()
        .set_replicas(&f.app, to, Some(&common::operator_sign))
        .await
        .unwrap();
    let holders = f.holders(&id);
    assert!(stay.iter().all(|i| holders.contains(i)), "{holders:?}");
}

/// A move whose last hand-over fails is refused with the node that leaves still in the app's set
/// and voting, so its copies stay; the retry ends it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_move_keeps_the_old_replicas_until_every_file_is_handed_over() {
    let f = start_with(Cluster::start_with(4, more_fuel).await).await;
    let (id, _sha, _index) = f.put(150_000, 30).await;
    let leader = f.leader();
    let on = (f.node(leader)).sys(|s| s.apps.records[&f.app].replicas.clone());
    let joins = (1..=4).find(|n| !on.contains(n)).unwrap();
    let target: Vec<u64> = (1..=4).filter(|n| *n != leader as u64 + 1).collect();
    let ops = f.c.client(leader);
    ops.use_api_key("ops-secret").await;
    let set = || {
        let ops = ops.ops();
        let (app, target) = (&f.app, target.clone());
        async move {
            ops.set_replicas(app, target, Some(&common::operator_sign))
                .await
        }
    };
    let replicas = || {
        f.node(leader)
            .sys(|s| s.apps.records[&f.app].replicas.len())
    };
    f.node(leader).stop_move_at(Some("handing over"), true);
    let e = set().await.unwrap_err();
    assert_eq!(e.code(), Some("UNAVAILABLE"), "{e}");
    assert_eq!(replicas(), 4, "the old nodes are still the app's");
    let voters = f.node(leader).hosted(&f.app).unwrap().status().voters;
    assert!(voters.contains(&(leader as u64 + 1)), "and still vote");
    for h in f.segments_of(&id) {
        f.node(joins as usize - 1)
            .engine
            .delete_segment(&h)
            .unwrap();
    }
    f.node(leader).stop_move_at(None, false);
    let _moved = set().await.unwrap();
    assert_eq!(replicas(), 3);
    assert!(f.holders(&id).contains(&(joins as usize - 1)));
}

/// A replica set that swaps the app's leader for the node that holds no replica, and that node.
fn swap_in_the_spare(f: &Fixture) -> (usize, Vec<u64>) {
    let replicas = f.node(0).sys(|s| s.apps.records[&f.app].replicas.clone());
    let spare = (1..=4).find(|n| !replicas.contains(n)).unwrap();
    let leader = f.leader() as u64 + 1;
    let staying = replicas.into_iter().filter(|r| *r != leader);
    (spare as usize - 1, staying.chain([spare]).collect())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_replica_move_outlasts_a_joining_node_that_is_busy_at_first() {
    let f = start_with(Cluster::start_with(4, more_fuel).await).await;
    let (id, _sha, _index) = f.put(150_000, 30).await;
    let (spare, target) = swap_in_the_spare(&f);
    let ops = f.c.client(f.leader());
    ops.use_api_key("ops-secret").await;
    let joining = f.node(spare);
    let puts = joining.blob_puts_seen();
    joining.set_peer_blobs(PeerBlobs::Refuse);
    let ops = ops.ops();
    let (moved, ()) = tokio::join!(
        ops.set_replicas(&f.app, typed(json!(target)), Some(&common::operator_sign)),
        async {
            f.until("the joining node refuses a put", || {
                joining.blob_puts_seen() > puts
            })
            .await;
            joining.set_peer_blobs(PeerBlobs::Accept);
        }
    );
    let _moved = moved.unwrap();
    for h in f.segments_of(&id) {
        assert!(joining.engine.get_segment(&h).unwrap().is_some());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_replica_move_gives_up_on_a_joining_node_that_stays_busy() {
    let f = start_with(Cluster::start_with(4, more_fuel).await).await;
    let (spare, target) = swap_in_the_spare(&f);
    let ops = f.c.client(f.leader());
    ops.use_api_key("ops-secret").await;
    let joining = f.node(spare);
    let puts = joining.blob_puts_seen();
    joining.set_peer_blobs(PeerBlobs::Refuse);
    let ops = ops.ops();
    let moving = ops.set_replicas(&f.app, typed(json!(target)), Some(&common::operator_sign));
    let e = tokio::time::timeout(Duration::from_secs(25), moving)
        .await
        .expect("the move outlasted its hand-over limit")
        .unwrap_err();
    assert_eq!(e.code(), Some("UNAVAILABLE"), "{e}");
    let refused = format!("node {} could not take the app's bytes", spare + 1);
    assert!(e.to_string().contains(&refused), "{e}");
    assert!(joining.blob_puts_seen() > puts + 1, "asked only once");
}

/// A replica move whose voter change answers `503` past its bound, and commits after, is retried:
/// the retry still hands the app's files to the joining node before the leaving one is dropped
/// from root's set. Root's set is the union by then, so it no longer tells the joining node apart;
/// a file that reached a majority without the joining node (here: the joining node's copies
/// dropped) would be left on the leaving node alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_replica_move_retried_after_its_voter_change_timed_out_still_hands_the_files_over() {
    let c = Cluster::start_with(4, more_fuel).await;
    let f = start_with(c).await;
    let (id, _sha, _index) = f.put(150_000, 30).await;
    let app = f.node(0).sys(|s| s.apps.records[&f.app].clone());
    let spare = (1..=4).find(|n| !app.replicas.contains(n)).unwrap();
    let leader = f.leader();
    let leaving = app
        .replicas
        .iter()
        .copied()
        .find(|r| *r != leader as u64 + 1)
        .unwrap();
    let target: Vec<u64> = app
        .replicas
        .iter()
        .copied()
        .filter(|r| *r != leaving)
        .chain([spare])
        .collect();
    let want: std::collections::BTreeSet<u64> = target.iter().copied().collect();
    let ops = f.c.client(leader);
    ops.use_api_key("ops-secret").await;
    f.node(leader).set_request_wait(Duration::ZERO);
    let e = ops
        .ops()
        .set_replicas(&f.app, typed(json!(target)), Some(&common::operator_sign))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("UNAVAILABLE"), "{e}");
    f.until("the cut-short voter change commits", || {
        let voters = f.node(leader).hosted(&f.app).unwrap().status().voters;
        voters
            .into_iter()
            .collect::<std::collections::BTreeSet<u64>>()
            == want
    })
    .await;
    let joined = f.node(spare as usize - 1);
    for h in f.segments_of(&id) {
        joined.engine.delete_segment(&h).unwrap();
    }
    f.node(leader).set_request_wait(Duration::from_secs(20));
    let _moved = ops
        .ops()
        .set_replicas(&f.app, typed(json!(target)), Some(&common::operator_sign))
        .await
        .unwrap();
    for h in f.segments_of(&id) {
        assert!(
            joined.engine.get_segment(&h).unwrap().is_some(),
            "the joining node lacks segment {h} after the retried move"
        );
    }
    let replicas = f.node(0).sys(|s| s.apps.records[&f.app].replicas.clone());
    assert_eq!(
        replicas
            .into_iter()
            .collect::<std::collections::BTreeSet<u64>>(),
        want
    );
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
    let lagging_applied = f.c.caught_up_on(lagging, &f.app).await;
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
            None,
        )
        .await
        .unwrap();
    let id = r.result["id"].as_str().unwrap().to_owned();
    let index = r.index;
    for i in [leader, (leader + 2) % 3] {
        let g = f.node(i).hosted(&f.app).unwrap();
        cut_log(&g, index).await;
    }

    f.c.restart(lagging, |cfg| cfg.raft.snapshot_every = 1_000_000)
        .await;
    let target = f.c.applied_on(leader, &f.app);
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    loop {
        let group = f.node(lagging).hosted(&f.app);
        let installed = group.as_ref().is_some_and(|g| {
            g.applied() >= target
                && g.metrics()
                    .snapshot
                    .is_some_and(|l| l.index > lagging_applied)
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
    assert_eq!(f.mark(leader, &id), Some(mark));
    // The bytes were pushed while it was down: it fetches them.
    let read = f.read_on(lagging, &id, index).await.unwrap();
    assert_eq!(read["size"], "70000");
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
        // A file past one body is written by the app itself (`putBig`); a smaller one is sent.
        let sent = if len > 16 << 20 {
            let args = json!({ "len": len.to_string(), "seed": seed.to_string() });
            let done = self.clients[via]
                .apps()
                .call(&self.app, "putBig", Some(args), None, None, None)
                .await;
            done.map(|c| {
                use sha2::Digest;
                let id = c.result["id"].clone();
                let sha256 = hex::encode(sha2::Sha256::digest(stream(len, seed)));
                json!({ "id": id, "blobId": id, "size": len, "sha256": sha256, "index": c.index })
            })
        } else {
            self.clients[via]
                .upload_bytes(&self.app, stream(len, seed))
                .await
        };
        if let Ok(up) = &sent {
            let _cached = self.find_segments(up["id"].as_str().unwrap());
        }
        sent.map_err(Box::new)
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

    /// The file records the replicas hold, summed: the app's replicas are three of the
    /// cluster's nodes, whichever placement chose.
    fn marks(&self) -> usize {
        let replicas = self
            .node(0)
            .sys(|s| s.apps.records[&self.app].replicas.clone());
        replicas
            .iter()
            .map(|id| {
                let g = self.node(*id as usize - 1).hosted(&self.app).unwrap();
                g.read_local(|m, _| m.state.component.blobs.records.len())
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
async fn an_upload_through_a_node_that_hosts_no_replica_is_stored_on_the_replicas() {
    let c = Cluster::start_with(4, more_fuel).await;
    let f = start_with(c).await;
    let app = f.node(0).sys(|s| s.apps.records[&f.app].clone());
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
    common::egress::activate(&f.c).await;
    let (_id, _sha, _index) = f.put(6_000, 1).await;
    assert_eq!(f.charged().await, 6_000);
    let units = common::call_units(&f.c, &f.clients[0], &f.app).await;
    assert!(units.0 > 0, "the first call's: {units:?}");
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
    assert_eq!(
        common::call_units(&f.c, &f.clients[0], &f.app).await,
        units,
        "a run refused after it ran has no call units"
    );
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
        .call(&f.app, "__file", Some(args.clone()), None, None, None)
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

impl Fixture {
    async fn until_leader_is_not(&self, old: usize) -> usize {
        crate::harness::poll::found(crate::harness::poll::EVENTUALLY, "a new leader", || {
            self.c.app_leader(&self.app).filter(|i| *i != old)
        })
        .await
    }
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
async fn a_follower_no_push_reached_fetches_the_segments_once_it_applied_the_entry() {
    let f = start().await;
    let follower = (0..3).find(|i| *i != f.leader()).unwrap();
    f.node(follower).set_peer_blobs(PeerBlobs::Refuse);
    let (id, _sha, _index) = f.put(500_000, 6).await;
    // No repair pass runs within a test: the next is minutes away.
    f.until("the follower fetched the file", || {
        f.holders(&id).contains(&follower)
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_follower_asks_again_for_the_segments_no_replica_served_at_first() {
    let f = start().await;
    let follower = (0..3).find(|i| *i != f.leader()).unwrap();
    f.node(follower).set_peer_blobs(PeerBlobs::Refuse);
    let others = || (0..3).filter(|i| *i != follower);
    for i in others() {
        f.node(i).set_peer_blobs(PeerBlobs::ServeWrong);
    }
    let (id, _sha, index) = f.put(500_000, 6).await;
    applied_on(&f, follower, index).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!f.holders(&id).contains(&follower));
    for i in others() {
        f.node(i).set_peer_blobs(PeerBlobs::Accept);
    }
    f.until("the follower fetched the file", || {
        f.holders(&id).contains(&follower)
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_silent_replica_holds_up_the_fetch_of_new_segments_once() {
    // The silent replica's connections outlast the test.
    let configure = |cfg: &mut calimero_node::Config| {
        more_time(cfg);
        calimero_node::testing::shared_http_timeout(&cfg.data_dir, Duration::from_secs(60));
    };
    let f = start_with(Cluster::start_with(3, configure).await).await;
    let follower = (0..3).find(|i| *i != f.leader()).unwrap();
    f.node(follower).set_peer_blobs(PeerBlobs::Refuse);
    let app = f.node(0).sys(|s| s.apps.records[&f.app].clone());
    let asked_first = (app.replicas.iter().map(|n| *n as usize - 1))
        .find(|i| *i != follower)
        .unwrap();
    f.node(asked_first)
        .set_peer_blobs(PeerBlobs::DelayServe(60_000));
    let (id, _sha, index) = f.put(40 * MIB, 6).await;
    applied_on(&f, follower, index).await;
    assert_eq!(f.segments_of(&id).len(), 3);
    // 5 s of the 10 this waits: with every segment it would be 15 s.
    f.until("the follower fetched the file", || {
        f.holders(&id).contains(&follower)
    })
    .await;
}

/// A replica too slow with one segment may be the only one that has the next: the last try asks it
/// again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_replica_slow_once_is_asked_again_at_the_last_try() {
    let configure = |cfg: &mut calimero_node::Config| {
        more_time(cfg);
        calimero_node::testing::shared_http_timeout(&cfg.data_dir, Duration::from_secs(60));
    };
    let f = start_with(Cluster::start_with(3, configure).await).await;
    let leader = f.leader();
    let (follower, third) = ((leader + 1) % 3, (leader + 2) % 3);
    f.node(follower).set_peer_blobs(PeerBlobs::Refuse);
    f.node(third).set_peer_blobs(PeerBlobs::ServeWrong);
    f.node(leader).set_peer_blobs(PeerBlobs::DelayServe(60_000));
    let (id, _sha, index) = f.put(100_000, 8).await;
    applied_on(&f, follower, index).await;
    // The request it hangs on is with the leader by now; the next one is served at once.
    tokio::time::sleep(Duration::from_secs(1)).await;
    f.node(leader).set_peer_blobs(PeerBlobs::Accept);
    crate::harness::poll::until(
        Duration::from_secs(20),
        "the follower fetched the file",
        || f.holders(&id).contains(&follower),
    )
    .await;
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
    let app = f.node(0).sys(|s| s.apps.records[&f.app].clone());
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
    let group = f.node(leader).sys(|s| s.apps.records[&f.app].group);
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
    f.applied_everywhere(index).await;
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
    f.applied_everywhere(index).await;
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

/// An idle app's segments stay on the recovery disk however old they are, when another app of
/// its holder is written and the holder's directory is pruned.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_idle_apps_old_segments_stay_on_the_recovery_disk() {
    use calimero_node::system::{Authority, BackupHolder};

    let c = Cluster::start_with(3, |cfg| {
        more_fuel(cfg);
        cfg.governance.app_upgrades = Authority::Operator;
    })
    .await;
    let f = start_with(c).await;
    let (id, _sha, index) = f.put(1000, 1).await;
    applied_on(&f, 0, index).await;
    let bundle = f.node(0).sys(|s| s.apps.records[&f.app].bundle.clone());
    let other = f.clients[0]
        .apps()
        .create(typed(json!({ "name": "other", "bundle": bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let ops = f.c.client(0);
    ops.use_api_key("ops-secret").await;
    let (_secret, public) = calimero_node::recovery_disk::new_keypair();
    let _set = ops
        .ops()
        .set_backup_key(&hex::encode(public), Some(&common::operator_sign))
        .await
        .unwrap();

    let node = f.node(0);
    let dir = node.config.recovery_dir.clone().unwrap();
    let at = calimero_node::recovery_disk::holder_dir(&dir, &BackupHolder::Operator);
    let hash = f.segments_of(&id)[0].clone();
    let segment = at.join(format!("seg-{}.{hash}", f.app));
    f.until("node 0 did not get the segment", || {
        node.engine.get_segment(&hash).unwrap().is_some()
    })
    .await;
    for _ in 0..100 {
        let _pass = node.write_recovery().await.unwrap();
        if segment.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let days = |n: u64| Duration::from_secs(n * 24 * 3600);
    let old = std::time::SystemTime::now() - days(30);
    let file = std::fs::File::options().write(true).open(&segment).unwrap();
    file.set_modified(old).unwrap();

    let args = json!({ "len": "10", "seed": "2" });
    let call = f.clients[0]
        .apps()
        .call(&other, "putFile", Some(args), None, None, None);
    let index = call.await.unwrap().index;
    f.until("the other app's write was not applied", || {
        f.c.applied_on(0, &other) >= index
    })
    .await;
    assert!(node.write_recovery().await.unwrap().written > 0);
    assert!(segment.exists(), "the idle app still lists it");
}
