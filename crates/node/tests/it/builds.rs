//! `/ops/apps/{app}/build` over the log and the digests of a running cluster. The tests
//! write the full copies and packs, so that they say what each needs.

#![allow(clippy::disallowed_methods, reason = "a test may block its thread")]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use calimero_client::types::ViewsRequestConsistency;
use calimero_client::{Client, Error, Request};
use calimero_log::machine::replay::REPLAY_MEMORY;
use calimero_log::types::{Entry, LogId};
use calimero_log::{DigestAt, NodeId, Replay, StateDigest, DIGEST_VERSION};
use calimero_node::app::AppMachine;
use calimero_node::backup::build::PIECES;
use calimero_node::backup::copy::{self, Copy, CopyManifest};
use calimero_node::backup::pack::{End, History, PackWriter, PieceOf, Proof, Proving, RowOf};
use calimero_node::testing;
use reqwest::Method;
use serde_json::{json, Value};

use crate::common::{signed_up, typed, wire, Cluster};
use crate::harness::poll::{eventually, found, until, EVENTUALLY};
use crate::harness::{self, kv_wasm};
use crate::pieces::all_files;

const FOUNDING: &str = "f0";
/// Replicas record the digest of their state every so many entries.
pub(crate) const EVERY: u64 = calimero_log::digest::DIGEST_EVERY;

/// Where uploaded backups are brought back to, in a backup directory.
pub(crate) const BROUGHT_BACK: &str = ".brought-back";
const KEYS: [&str; 5] = ["k0", "k1", "k2", "k3", "k4"];

pub(crate) type Rows = Vec<(Vec<u8>, Vec<u8>)>;

async fn deploy(cl: &Client, name: &str) -> String {
    let bundle = cl.packages().bundle_put(kv_wasm()).await.unwrap().hash;
    let made = cl
        .apps()
        .create(typed(json!({ "name": name, "bundle": bundle })));
    let made = made.await.map(wire).unwrap();
    made["appId"].as_str().unwrap().to_owned()
}

async fn set(cl: &Client, app: &str, key: &str, value: &str) -> u64 {
    let args = json!({ "key": key, "value": value });
    let called = cl.apps().call(app, "set", Some(args), None, None, None);
    called.await.unwrap().index
}

/// Writes to `app` until its log is at `index` at least, and answers where it is.
async fn write_up_to(cl: &Client, app: &str, index: u64) -> u64 {
    for n in 0.. {
        let at = set(cl, app, KEYS[n % KEYS.len()], &format!("{index}.{n}")).await;
        if at >= index {
            return at;
        }
    }
    unreachable!("it writes until then")
}

/// What the app answers for each of [`KEYS`].
async fn read(cl: &Client, app: &str) -> Vec<Value> {
    let mut all = Vec::new();
    for key in KEYS {
        let args = Some(json!({ "key": key }));
        let strong = Some(ViewsRequestConsistency::Strong);
        let view = cl.apps().view(app, "get", args, strong, None);
        all.push(view.await.unwrap().result);
    }
    all
}

/// The rows of `app` as node `i` holds them, once it applied `index` and no more.
pub(crate) async fn rows_on(c: &Cluster, i: usize, app: &str, index: u64) -> Rows {
    let node = &c.nodes[i].as_ref().unwrap().node;
    let applied = || {
        node.hosted(app)
            .is_some_and(|g| g.status().applied == index)
    };
    until(EVENTUALLY, "a node applied the app's log", applied).await;
    let group = node.hosted(app).unwrap().id();
    let mut rows = Vec::new();
    let each = |k: &[u8], v: &[u8]| {
        rows.push((k.to_vec(), v.to_vec()));
        Ok(true)
    };
    node.engine.group_state(group).scan(&[], each).unwrap();
    rows
}

/// The log of an app as a node holds it, with the state after each entry.
struct Log {
    key: [u8; 32],
    of: History,
    entries: Vec<Entry>,
    digests: Vec<StateDigest>,
    rows: Vec<Rows>,
    /// What each replica recorded.
    recorded: Vec<(NodeId, Vec<DigestAt>)>,
}

/// What a pack says otherwise than the log does.
#[derive(Clone, Copy, Default)]
struct Says {
    merod: Option<&'static str>,
    version: Option<u32>,
    unproven: bool,
    /// Its piece is left out: the row still says where the log ended.
    without: bool,
}

impl Log {
    async fn of(c: &Cluster, i: usize, app: &str) -> Self {
        let node = &c.nodes[i].as_ref().unwrap().node;
        let group = node.hosted(app).unwrap().id();
        let state = node.engine.group_state(group);
        let entries = calimero_log::testing::log_entries(&state).await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let machine = AppMachine::new(app.to_owned());
        let mut replay = Replay::new(
            dir.path(),
            node.cluster_key(),
            group,
            machine,
            REPLAY_MEMORY,
        )
        .unwrap();
        let (mut digests, mut rows) = (Vec::new(), Vec::new());
        for e in &entries {
            replay.apply(vec![e.clone()]).unwrap();
            digests.push(replay.stands_at().unwrap().1);
            let mut here = Vec::new();
            let each = |k: &[u8], v: &[u8]| {
                here.push((k.to_vec(), v.to_vec()));
                Ok(true)
            };
            replay.state().scan(&[], each).unwrap();
            rows.push(here);
        }
        let running = c.nodes.iter().flatten();
        let recorded = running.filter_map(|r| {
            let digests = r.node.hosted(app)?.digests()?;
            Some((r.node.config.node_id, digests.recorded))
        });
        Self {
            key: *node.cluster_key(),
            of: History {
                app: app.to_owned(),
                group,
                founding: FOUNDING.into(),
            },
            entries,
            digests,
            rows,
            recorded: recorded.collect(),
        }
    }

    fn n(index: u64) -> usize {
        usize::try_from(index).unwrap()
    }

    /// What the replicas recorded at the last such entry up to `index`.
    fn proof(&self, index: u64) -> Proof {
        let at = DigestAt {
            index: index / EVERY * EVERY,
            digest: self.digests[Self::n(index / EVERY * EVERY)],
        };
        let agreed = self.recorded.iter().filter(|(_, all)| all.contains(&at));
        Proof {
            at,
            digest_version: DIGEST_VERSION,
            agreed: agreed.map(|(node, _)| *node).collect(),
            voters: vec![self
                .recorded
                .iter()
                .map(|(node, _)| *node)
                .collect::<BTreeSet<_>>()],
            decided_at: None,
        }
    }

    /// Writes the full copy at `index` into `dir`, proven at the next entry with a digest, if the
    /// log goes that far.
    fn copy(&self, dir: &Path, index: u64) -> String {
        let state = At {
            id: self.entries[Self::n(index)].log_id,
            rows: self.rows[Self::n(index)].clone(),
        };
        let proven_at = index.next_multiple_of(EVERY);
        let proof = (Self::n(proven_at) < self.entries.len()).then(|| self.proof(proven_at));
        write_copy(dir, &self.key, &self.of, &state, 1, proof)
    }

    /// Writes the pack of `minute` into `dir`: the entries `from` to `to`, which was the last.
    fn pack(&self, dir: &Path, minute: u64, (from, to): (u64, u64), says: Says) {
        let entries = &self.entries[Self::n(from - 1)..=Self::n(to)];
        let digests = [from - 1, to].map(|index| self.digests[Self::n(index)]);
        let proof = self.proof(to);
        write_pack(
            dir,
            (&self.key, &self.of),
            minute,
            entries,
            digests,
            proof,
            says,
        );
    }
}

/// Writes a full copy of `state` made at `at`. Answers its name.
fn write_copy(
    dir: &Path,
    key: &[u8; 32],
    of: &History,
    state: &At,
    at: u64,
    proof: Option<Proof>,
) -> String {
    let manifest = CopyManifest {
        format: 2,
        merod: calimero_node::RELEASE_VERSION.into(),
        release: "test".into(),
        node: 1,
        of: of.clone(),
        last: state.id,
        digest: digest_of(&state.rows),
        digest_version: DIGEST_VERSION,
        state_bytes: 0,
        state_rows: 0,
        at,
        guessed: false,
        confirmed_at: None,
        file_bytes: 0,
        sha256: String::new(),
        needed_to_read: Vec::new(),
    };
    let name = copy::write(dir, key, manifest, |out| {
        (state.rows.iter()).try_for_each(|(k, v)| out.row(k, v))
    })
    .unwrap();
    let copy = Copy::find(dir, key, &of.app, &name, calimero_node::RELEASE_VERSION).unwrap();
    if let Some(proof) = proof {
        copy.put_proof(key, &proof).unwrap();
    }
    name
}

/// Writes the pack of `minute`, of all `entries` but the first, which it goes on from, with the
/// digests after that one and after the last.
fn write_pack(
    dir: &Path,
    (key, of): (&[u8; 32], &History),
    minute: u64,
    entries: &[Entry],
    [digest_before, digest]: [StateDigest; 2],
    proof: Proof,
    says: Says,
) {
    let last = entries[entries.len() - 1].log_id;
    let name = format!("{minute}.1.0000000000000000.pack");
    let merod = says.merod.unwrap_or(calimero_node::RELEASE_VERSION);
    let mut out = PackWriter::new(Vec::new(), key, &name, minute, 1, merod).unwrap();
    let piece = PieceOf {
        before: Some(entries[0].log_id),
        last,
        entries: Box::new(entries[1..].iter().cloned().map(Ok)),
        added: &[],
        removed: &[],
        whole_parts: false,
        digests: &[],
        end: End {
            digest_before: Some(digest_before),
            digest,
            digest_version: says.version.unwrap_or(DIGEST_VERSION),
            state_bytes: 1_000,
            state_rows: 1,
            at: minute * 60 + 59,
            guessed: false,
        },
    };
    out.app(RowOf {
        of: of.clone(),
        committed: Some(last),
        complete: true,
        at: Some(minute * 60 + 59),
        guessed: false,
        confirmed_at: Some(minute * 60 + 59),
        proving: if says.unproven {
            Proving::NotYet
        } else {
            Proving::Proven
        },
        proof: (!says.unproven).then_some(proof),
        doubt: None,
        piece: (!says.without).then_some(piece),
    })
    .unwrap();
    std::fs::create_dir_all(dir.join(PIECES)).unwrap();
    std::fs::write(dir.join(PIECES).join(&name), out.finish().unwrap()).unwrap();
}

fn digest_of(rows: &Rows) -> StateDigest {
    let of = |d: StateDigest, (k, v): &(Vec<u8>, Vec<u8>)| d.plus(StateDigest::of_row(k, v));
    rows.iter().fold(StateDigest::default(), of)
}

/// The rows an app had, and the last entry they hold.
pub(crate) struct At {
    pub(crate) id: LogId,
    pub(crate) rows: Rows,
}

/// The rows of `app` on node `i` now.
pub(crate) async fn now(c: &Cluster, i: usize, app: &str) -> At {
    now_on(&c.nodes[i].as_ref().unwrap().node, app).await
}

async fn now_on(node: &calimero_node::Node, app: &str) -> At {
    eventually(EVENTUALLY, "the app stands still", || async {
        let g = node.hosted(app).ok_or("no replica")?;
        let applied = g.status().applied;
        let state = node.engine.group_state(g.id());
        let rows = calimero_log::testing::portable_rows(&state).unwrap();
        let log = calimero_log::testing::log_entries(&state).await.unwrap();
        let last = log.last().filter(|e| e.log_id.index == applied);
        let id = last.ok_or("its last entry is not applied")?.log_id;
        let still = g.status().applied == applied;
        still.then_some(At { id, rows }).ok_or("it goes on")
    })
    .await
}

/// Writes a full copy of what `node` holds of the app into `dir`, as made in `minute`.
pub(crate) async fn copy_now(node: &calimero_node::Node, app: &str, dir: &Path, minute: u64) {
    let of = History {
        app: app.to_owned(),
        group: node.hosted(app).unwrap().id(),
        founding: FOUNDING.into(),
    };
    let state = now_on(node, app).await;
    let _name = write_copy(dir, node.cluster_key(), &of, &state, minute * 60, None);
}

/// Backs up what node `i` holds of the app's log from `began` to `end`, as minute `minute`: a full
/// copy in the minute before it, and a pack. Both are entries whose digests the replicas record.
pub(crate) async fn back_up(c: &Cluster, i: usize, app: &str, minute: u64, states: [&At; 2]) {
    back_up_as(c, i, app, minute, states, Says::default()).await;
}

/// [`back_up`], but no pack says that the replicas agreed on the state at the end.
pub(crate) async fn back_up_unproven(
    c: &Cluster,
    i: usize,
    app: &str,
    minute: u64,
    states: [&At; 2],
) {
    let says = Says {
        unproven: true,
        ..Says::default()
    };
    back_up_as(c, i, app, minute, states, says).await;
}

async fn back_up_as(
    c: &Cluster,
    i: usize,
    app: &str,
    minute: u64,
    [began, end]: [&At; 2],
    says: Says,
) {
    let node = &c.nodes[i].as_ref().unwrap().node;
    let of = History {
        app: app.to_owned(),
        group: node.hosted(app).unwrap().id(),
        founding: FOUNDING.into(),
    };
    let digests = [began, end].map(|at| digest_of(&at.rows));
    let mut voters = BTreeSet::new();
    let [of_copy, proof] = [0, 1].map(|n| Proof {
        at: DigestAt {
            index: [began, end][n].id.index,
            digest: digests[n],
        },
        digest_version: DIGEST_VERSION,
        agreed: BTreeSet::new(),
        voters: Vec::new(),
        decided_at: None,
    });
    for r in c.nodes.iter().flatten() {
        let g = r.node.hosted(app).unwrap();
        assert!(g.wait_applied(end.id.index, EVENTUALLY).await);
        let recorded = g.digests().unwrap().recorded;
        assert!(recorded.contains(&of_copy.at) && recorded.contains(&proof.at));
        let _new = voters.insert(r.node.config.node_id);
    }
    let [of_copy, proof] = [of_copy, proof].map(|p| Proof {
        agreed: voters.clone(),
        voters: vec![voters.clone()],
        ..p
    });
    let state = node.engine.group_state(of.group);
    let mut log = calimero_log::testing::log_entries(&state).await.unwrap();
    log.retain(|e| (began.id.index..=end.id.index).contains(&e.log_id.index));
    let (dir, key) = (backups(c, i), node.cluster_key());
    let copied = (minute - 1) * 60;
    let _name = write_copy(&dir, key, &of, began, copied, Some(of_copy));
    write_pack(&dir, (key, &of), minute, &log, digests, proof, says);
}

fn data_dir(c: &Cluster, i: usize) -> &Path {
    &c.configs[i].data_dir
}

fn backups(c: &Cluster, i: usize) -> PathBuf {
    c.configs[i].backup_dir.clone().unwrap()
}

pub(crate) async fn ops_at(c: &Cluster, i: usize) -> Client {
    let cl = c.client(i);
    cl.use_api_key("ops-secret").await;
    cl
}

pub(crate) async fn build(ops: &Client, app: &str, body: Value) -> Result<Value, Box<Error>> {
    let request = Request::new(Method::POST, format!("ops/apps/{app}/build")).json(body);
    ops.transport().json(request).await.map_err(Box::new)
}

async fn status(ops: &Client, app: &str) -> Result<Value, Box<Error>> {
    let request = Request::new(Method::GET, format!("ops/apps/{app}/build"));
    ops.transport().json(request).await.map_err(Box::new)
}

/// The status and the code of a refusal.
fn said(e: &Error) -> (u16, &str) {
    match e {
        Error::Api { status, code, .. } => (*status, code),
        e => panic!("no answer: {e}"),
    }
}

/// The rows of the state that was built, read from its file.
pub(crate) fn built_rows(c: &Cluster, i: usize, app: &str, built: &Value) -> Rows {
    let key = c.nodes[i].as_ref().unwrap().node.cluster_key();
    let dir = data_dir(c, i).join(calimero_node::node::BUILT_DIR);
    let name = built["name"].as_str().unwrap();
    let file = calimero_node::backup::find(&dir, key, app, name).unwrap();
    assert_eq!(json!(file.sha256), built["sha256"]);
    let mut rows = Vec::new();
    let each = |k: &[u8], v: &[u8]| {
        rows.push((k.to_vec(), v.to_vec()));
        Ok(())
    };
    calimero_log::read_snapshot_file(key, file.group, &file.snapshot_id, &file.path, each).unwrap();
    rows
}

/// An app of a cluster of `n` that wrote through two minutes, 10 and 11, which node 1 backed up.
struct World {
    c: Cluster,
    alice: Client,
    app: String,
    log: Log,
    /// The last entry of each, and the rows the app had then.
    ends: [u64; 2],
    rows: [Rows; 2],
    /// What the app answered at the end of the first.
    read_at_first: Vec<Value>,
}

const FIRST: u64 = 10;
const SECOND: u64 = 11;
const COPY_AT: u64 = 5;

/// The cluster, whose app's minutes are not written down yet; the first ends at entry `first`.
async fn ran(n: u64, first: u64) -> World {
    let c = Cluster::start(n).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let app = deploy(&alice, "kv").await;
    let first = write_up_to(&alice, &app, first).await;
    let read_at_first = read(&alice, &app).await;
    let at_first = rows_on(&c, 0, &app, first).await;
    let second = write_up_to(&alice, &app, 2 * EVERY).await;
    assert_eq!(second, 2 * EVERY, "an entry with a digest, which proves it");
    let at_second = rows_on(&c, 0, &app, second).await;
    for i in 1..c.nodes.len() {
        let _rows = rows_on(&c, i, &app, second).await;
    }
    let log = Log::of(&c, 0, &app).await;
    World {
        c,
        alice,
        app,
        log,
        ends: [first, second],
        rows: [at_first, at_second],
        read_at_first,
    }
}

async fn backed_up(n: u64) -> World {
    let w = ran(n, EVERY + 4).await;
    w.back_up(0);
    w
}

impl World {
    fn back_up(&self, i: usize) {
        let dir = backups(&self.c, i);
        let _name = self.log.copy(&dir, COPY_AT);
        self.first(&dir, Says::default());
        self.second(&dir, Says::default());
    }

    fn first(&self, dir: &Path, says: Says) {
        self.log.pack(dir, FIRST, (COPY_AT + 1, self.ends[0]), says);
    }

    fn second(&self, dir: &Path, says: Says) {
        let entries = (self.ends[0] + 1, self.ends[1]);
        self.log.pack(dir, SECOND, entries, says);
    }

    /// Where a build of the app writes its file last.
    fn last_step(&self) -> PathBuf {
        let built = data_dir(&self.c, 0).join(calimero_node::node::BUILT_DIR);
        built.join(format!(".{}.build", self.app)).join("built")
    }
}

/// The minutes the operator asks for are built from the log of the running cluster, with the rows
/// every replica had then, while the app goes on.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_minute_is_built_with_the_rows_the_app_had() {
    let w = backed_up(3).await;
    let ops = ops_at(&w.c, 0).await;
    let e = status(&ops, &w.app).await.unwrap_err();
    assert_eq!(said(&e), (404, "NOT_FOUND"), "{e}");
    let now = set(&w.alice, &w.app, "later", "x").await;
    for (n, minute) in [FIRST, SECOND].into_iter().enumerate() {
        let built = build(&ops, &w.app, json!({ "minute": minute }))
            .await
            .unwrap();
        assert!(built_rows(&w.c, 0, &w.app, &built) == w.rows[n], "{built}");
        let term = w.log.entries[Log::n(w.ends[n])]
            .log_id
            .committed_leader_id()
            .term;
        let expected = json!({
            "name": built["name"], "sha256": built["sha256"],
            "minute": minute, "founding": FOUNDING, "group": w.log.of.group,
            "term": term, "index": w.ends[n], "at": minute * 60 + 59, "asOf": minute * 60 + 59,
            "proven": true, "newestMinute": SECOND, "namedUntil": { "1": SECOND }, "holeAfter": false,
            "packsFrom": [1], "voters": [1, 2, 3], "unread": [], "moreUnread": 0,
            "missingSegments": [], "moreMissing": 0,
        });
        assert_eq!(built, expected);
        let last = status(&ops, &w.app).await.unwrap();
        assert_eq!(
            (&last["running"], &last["built"]),
            (&json!(false), &expected)
        );
        assert!(last["endedAt"].as_u64() >= last["startedAt"].as_u64());
    }
    // It was built on that node alone, whichever node holds the app.
    let other = ops_at(&w.c, 1).await;
    let e = status(&other, &w.app).await.unwrap_err();
    assert_eq!(e.code(), Some("NOT_FOUND"), "{e}");
    let e = build(&other, &w.app, json!({ "minute": FIRST }))
        .await
        .unwrap_err();
    assert_eq!(said(&e), (404, "BACKUP_NOT_FOUND"), "{e}");
    assert!(e.to_string().contains("nothing to build from"), "{e}");
    // Nothing of the app changed.
    assert_eq!(set(&w.alice, &w.app, "later", "y").await, now + 1);
}

/// Each way a build is refused, over the API: the code, and the nearest minutes to be had.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_minute_that_is_not_to_be_had_is_refused_with_the_nearest() {
    // Its own pack proves the first minute, whatever the one after says.
    let w = ran(1, EVERY).await;
    let (ops, dir) = (ops_at(&w.c, 0).await, backups(&w.c, 0));
    let refused = async |body: Value, status: u16, code: &str, details: Value| {
        let e = build(&ops, &w.app, body).await.unwrap_err();
        assert_eq!(said(&e), (status, code), "{e}");
        assert_eq!(e.details().cloned().unwrap_or_default(), details, "{e}");
        let last = self::status(&ops, &w.app).await.unwrap();
        assert_eq!(last["error"]["error"], code, "{last}");
        assert_eq!(last["running"], false);
    };
    let near = |before: Option<u64>, after: Option<u64>| json!({ "nearest": { "before": before, "after": after } });
    let minute = |m: u64| json!({ "minute": m });
    refused(minute(FIRST), 404, "BACKUP_NOT_FOUND", json!(null)).await;
    w.back_up(0);
    // The packs say what the app had up to a second before the third minute.
    let both = near(Some(SECOND), None);
    refused(minute(SECOND + 2), 409, "MINUTE_NOT_BACKED_UP", both).await;
    let named = json!({ "minute": FIRST, "founding": "f9" });
    let foundings = json!({ "foundings": [FOUNDING] });
    refused(named, 409, "FOUNDING_NOT_CLEAR", foundings).await;
    let without = |f: fn(&mut Says)| {
        let mut says = Says::default();
        f(&mut says);
        says
    };
    let only = || near(Some(FIRST), None);
    w.second(&dir, without(|s| s.without = true));
    refused(minute(SECOND), 409, "BACKUP_GAP", only()).await;
    w.second(&dir, without(|s| s.unproven = true));
    refused(minute(SECOND), 409, "NOT_PROVEN", only()).await;
    w.second(&dir, without(|s| s.version = Some(DIGEST_VERSION + 1)));
    refused(minute(SECOND), 409, "OTHER_DIGEST_VERSION", only()).await;
    w.second(&dir, without(|s| s.merod = Some("99.0.0")));
    // What the first minute's pack says is not too old for the second, and is for the third.
    let built = build(&ops, &w.app, minute(SECOND)).await.unwrap();
    assert_eq!(built["asOf"], json!(FIRST * 60 + 59), "{built}");
    let third = minute(SECOND + 1);
    refused(third.clone(), 409, "BACKUP_FROM_NEWER_RELEASE", only()).await;
    std::fs::write(dir.join(PIECES).join("11.1.0000000000000000.pack"), "x").unwrap();
    let e = build(&ops, &w.app, third).await.unwrap_err();
    assert!(
        e.to_string()
            .contains("pieces/11.1.0000000000000000.pack: "),
        "{e}"
    );

    // Before anything is looked for.
    let e = build(&ops, "none", minute(FIRST)).await.unwrap_err();
    assert_eq!(said(&e), (404, "NOT_FOUND"), "{e}");
    let e = status(&ops, "none").await.unwrap_err();
    assert_eq!(said(&e), (404, "NOT_FOUND"), "{e}");
    for asked in [
        build(&w.alice, &w.app, minute(FIRST)).await,
        status(&w.alice, &w.app).await,
    ] {
        let e = asked.unwrap_err();
        assert!(matches!(said(&e).0, 401 | 403), "{e}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_without_a_backup_directory_builds_nothing() {
    let c = Cluster::start_with(1, |config| config.backup_dir = None).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let app = deploy(&alice, "kv").await;
    let ops = ops_at(&c, 0).await;
    for asked in [
        json!({ "minute": 1 }),
        json!({ "minute": 1, "broughtBack": "r-1" }),
    ] {
        let e = build(&ops, &app, asked).await.unwrap_err();
        assert_eq!(said(&e), (409, "NO_BACKUP_DIR"), "{e}");
    }
}

/// A node with no copy of the app's organization still answers for what lies on it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_build_is_answered_by_the_node_reached_also_without_a_copy() {
    let c = harness::Cluster::start_sparse_with(1, |_| {}).await;
    let (alice, _pk) = harness::signed_up(&c, 0, "alice").await;
    let app = deploy(&alice, "kv").await;
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let e = build(&ops, &app, json!({ "minute": 1 })).await.unwrap_err();
    assert_eq!(said(&e), (404, "BACKUP_NOT_FOUND"), "{e}");
    let reached = &c.nodes[0].as_ref().unwrap().node;
    let note = reached.config.data_dir.join(format!("built/{app}/.last"));
    assert!(note.exists(), "{}", note.display());
    let last = status(&ops, &app).await.unwrap();
    assert_eq!(last["error"]["error"], "BACKUP_NOT_FOUND", "{last}");
}

/// Who approves releases decides where an app's state is opened, and so where it is built.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_on_a_release_the_app_did_not_approve_builds_nothing() {
    let c = Cluster::start_with(3, |config| {
        let release = if config.node_id == 3 {
            "2.0.0"
        } else {
            "1.0.0"
        };
        config.tee_release = Some(release.into());
    })
    .await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let app = deploy(&alice, "kv").await;
    for (i, expected) in [(0, (404, "BACKUP_NOT_FOUND")), (2, (403, "FORBIDDEN"))] {
        let ops = ops_at(&c, i).await;
        let e = build(&ops, &app, json!({ "minute": 1 })).await.unwrap_err();
        assert_eq!(said(&e), expected, "node {i}: {e}");
    }

    // Approved in the organization's own group, which root's mirror does not show yet.
    let node = &c.nodes[0].as_ref().unwrap().node;
    let org = node.sys(|s| s.apps.records[&app].org.clone());
    testing::hold_mirror(&org, true);
    let approved = (alice.orgs()).release_approval(&org, "2.0.0", Some(true), Some(&mut pk));
    let _approved = approved.await.unwrap();
    let ops = ops_at(&c, 2).await;
    let e = build(&ops, &app, json!({ "minute": 1 })).await.unwrap_err();
    testing::hold_mirror(&org, false);
    assert_eq!(said(&e), (404, "BACKUP_NOT_FOUND"), "{e}");
}

/// What nothing proves is built for who asks for it, under a name that says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_unproven_minute_is_built_when_the_request_says_so() {
    let w = ran(1, EVERY + 4).await;
    let (ops, dir) = (ops_at(&w.c, 0).await, backups(&w.c, 0));
    let _name = w.log.copy(&dir, COPY_AT);
    let says = Says {
        unproven: true,
        ..Says::default()
    };
    w.first(&dir, says);
    let e = build(&ops, &w.app, json!({ "minute": FIRST }))
        .await
        .unwrap_err();
    assert_eq!(said(&e), (409, "NOT_PROVEN"), "{e}");
    let asked = json!({ "minute": FIRST, "unproven": true });
    let built = build(&ops, &w.app, asked).await.unwrap();
    assert_eq!(built["proven"], false);
    let name = built["name"].as_str().unwrap();
    assert!(name.ends_with("-unproven.snap"), "{name}");
    assert!(built_rows(&w.c, 0, &w.app, &built) == w.rows[0]);
}

/// A build goes on when who asked for it is gone, and another is refused until it ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn one_state_is_built_at_a_time_and_goes_on_without_its_caller() {
    let w = backed_up(1).await;
    let other = deploy(&w.alice, "other").await;
    let ops = ops_at(&w.c, 0).await;
    let last_step = w.last_step();
    testing::slow_backup_files(&last_step, Duration::from_secs(600));
    let asked = {
        let (ops, app) = (ops_at(&w.c, 0).await, w.app.clone());
        tokio::spawn(async move { build(&ops, &app, json!({ "minute": FIRST })).await })
    };
    let waits = || testing::backup_file_waiting(&last_step);
    until(EVENTUALLY, "the build writes its file", waits).await;
    asked.abort();
    let _aborted = asked.await;

    let running = status(&ops, &w.app).await.unwrap();
    let expected = json!({ "running": true, "minute": FIRST, "unproven": false, "startedAt": running["startedAt"] });
    assert_eq!(running, expected);
    for app in [&other, &w.app] {
        let e = build(&ops, app, json!({ "minute": FIRST }))
            .await
            .unwrap_err();
        assert_eq!(said(&e), (409, "BUILD_IN_PROGRESS"), "{e}");
        assert_eq!(e.details(), Some(&json!({ "building": w.app })), "{e}");
    }
    assert_eq!(
        status(&ops, &other).await.unwrap_err().code(),
        Some("NOT_FOUND")
    );
    // The sweep leaves a build that runs alone, however old its files, and takes the others'.
    let node = &w.c.nodes[0].as_ref().unwrap().node;
    let built = data_dir(&w.c, 0).join("built");
    let of_other = [built.join(&other), built.join(".gone.build")];
    for dir in &of_other {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("x"), "x").unwrap();
    }
    node.sweep_built(SystemTime::now() + Duration::from_secs(3 * 86_400));
    assert!(of_other.iter().all(|dir| !dir.exists()));
    assert!(built.join(&w.app).join(".last").exists());
    testing::heal_backup_files(&last_step);
    let ended = || async {
        let last = status(&ops, &w.app).await.unwrap();
        (last["running"] == false).then_some(last).ok_or("it runs")
    };
    let last = eventually(EVENTUALLY, "the build ended", ended).await;
    assert!(
        built_rows(&w.c, 0, &w.app, &last["built"]) == w.rows[0],
        "{last}"
    );
}

/// How a build went is known also where the disk takes no note of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_build_whose_end_is_not_written_down_did_not_stop() {
    let w = backed_up(1).await;
    let last_step = w.last_step();
    testing::slow_backup_files(&last_step, Duration::from_secs(600));
    let note = data_dir(&w.c, 0).join("built").join(&w.app).join(".last");
    let spoil = async {
        let waits = || testing::backup_file_waiting(&last_step);
        until(EVENTUALLY, "the build writes its file", waits).await;
        std::fs::remove_file(&note).unwrap();
        std::fs::create_dir(&note).unwrap();
        testing::heal_backup_files(&last_step);
    };
    let ops = ops_at(&w.c, 0).await;
    let asked = build(&ops, &w.app, json!({ "minute": FIRST }));
    let (built, ()) = tokio::join!(asked, spoil);
    let last = status(&ops, &w.app).await.unwrap();
    assert_eq!(last["running"], false, "{last}");
    let built = built.unwrap();
    assert_eq!(last["built"], built);

    // Another app's that is written down leaves it, and its own next one is told in its place.
    let other = deploy(&w.alice, "other").await;
    let e = build(&ops, &other, json!({ "minute": FIRST }))
        .await
        .unwrap_err();
    assert_eq!(said(&e), (404, "BACKUP_NOT_FOUND"));
    let last = status(&ops, &w.app).await.unwrap();
    assert_eq!(last["built"], built, "{last}");
    std::fs::remove_dir(&note).unwrap();
    let again = build(&ops, &w.app, json!({ "minute": FIRST }));
    let again = again.await.unwrap();
    assert_eq!(status(&ops, &w.app).await.unwrap()["built"], again);
}

/// A node that stops while a build reads ends it, and says so once it runs again; the last step
/// is not cut short.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_that_stops_ends_a_build_that_reads_and_not_one_that_writes_its_file() {
    let mut w = backed_up(1).await;
    // A pack whose bytes do not come: the build waits in reading it.
    let pipe = backups(&w.c, 0)
        .join(PIECES)
        .join("12.1.0000000000000000.pack");
    let made = std::process::Command::new("mkfifo").arg(&pipe).status();
    assert!(made.unwrap().success());
    let ask = |ops: Client, app: String| {
        tokio::spawn(async move { build(&ops, &app, json!({ "minute": FIRST })).await })
    };
    let asked = ask(ops_at(&w.c, 0).await, w.app.clone());
    let writer = {
        let pipe = pipe.clone();
        // Opens once the build has it open too.
        let open = move || std::fs::OpenOptions::new().write(true).open(pipe).unwrap();
        tokio::task::spawn_blocking(open).await.unwrap()
    };
    // The stop is asked for before the pack ends.
    tokio::join!(biased; w.c.stop(0), async { drop(writer) });
    assert!(asked.await.unwrap().is_err());
    std::fs::remove_file(&pipe).unwrap();
    w.c.restart(0, |_| {}).await;
    let ops = ops_at(&w.c, 0).await;
    let last = status(&ops, &w.app).await.unwrap();
    assert_eq!(last["error"]["error"], "NODE_STOPPING", "{last}");
    assert!(
        last["endedAt"].is_u64() && last["running"] == false,
        "{last}"
    );
    assert!(!w.last_step().parent().unwrap().exists());

    let last_step = w.last_step();
    testing::slow_backup_files(&last_step, Duration::from_secs(600));
    let asked = ask(ops_at(&w.c, 0).await, w.app.clone());
    let waits = || testing::backup_file_waiting(&last_step);
    until(EVENTUALLY, "the build writes its file", waits).await;
    // What a node that is killed now finds when it runs again.
    let note = data_dir(&w.c, 0).join("built").join(&w.app).join(".last");
    let cut_short = std::fs::read(&note).unwrap();
    tokio::join!(biased; w.c.stop(0), async { testing::heal_backup_files(&last_step) });
    let _answer = asked.await;
    w.c.restart(0, |_| {}).await;
    let ops = ops_at(&w.c, 0).await;
    let last = status(&ops, &w.app).await.unwrap();
    assert!(
        built_rows(&w.c, 0, &w.app, &last["built"]) == w.rows[0],
        "{last}"
    );

    std::fs::write(&note, "x").unwrap();
    let e = status(&ops, &w.app).await.unwrap_err();
    assert_eq!(said(&e), (500, "INTERNAL"), "{e}");
    std::fs::write(&note, cut_short).unwrap();
    let last = status(&ops, &w.app).await.unwrap();
    assert_eq!(last["error"]["error"], "NODE_STOPPING", "{last}");
    assert!(
        last["running"] == false && last["endedAt"].is_null(),
        "{last}"
    );
}

/// What was built is kept for a day, also over a restart, and what a killed node left goes at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_built_state_is_removed_after_a_day() {
    let mut w = backed_up(1).await;
    let ops = ops_at(&w.c, 0).await;
    let built = build(&ops, &w.app, json!({ "minute": FIRST }))
        .await
        .unwrap();
    let left = w.last_step();
    std::fs::create_dir_all(&left).unwrap();
    std::fs::write(left.join("x"), "x").unwrap();
    w.c.restart(0, |_| {}).await;
    let node = &w.c.nodes[0].as_ref().unwrap().node;
    let hours = |n: u64| SystemTime::now() + Duration::from_secs(n * 3600);
    node.sweep_built(hours(23));
    assert!(built_rows(&w.c, 0, &w.app, &built) == w.rows[0]);
    assert!(!left.parent().unwrap().exists());
    node.sweep_built(hours(24));
    let dir = data_dir(&w.c, 0).join("built");
    assert_eq!(std::fs::read_dir(dir).unwrap().count(), 0);
    let ops = ops_at(&w.c, 0).await;
    assert_eq!(
        status(&ops, &w.app).await.unwrap_err().code(),
        Some("NOT_FOUND")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_operator_changes_how_long_a_build_may_take_and_its_state_is_kept() {
    let w = backed_up(1).await;
    let ops = ops_at(&w.c, 0).await;
    let node = &w.c.nodes[0].as_ref().unwrap().node;
    let set = async |change: Value| {
        let set = (ops.ops()).quotas_set(typed(change), Some(&harness::operator_sign));
        drop(set.await.unwrap());
    };
    let hours = |n: u64| Duration::from_secs(n * 3600);
    testing::builds_begun(data_dir(&w.c, 0), hours(2));
    set(json!({ "maxRestoreBuildHours": 2, "restoreFilesKeptHours": 30 })).await;
    let first = json!({ "minute": FIRST });
    let e = build(&ops, &w.app, first.clone()).await.unwrap_err();
    assert_eq!(said(&e), (409, "BUILD_TOO_LONG"), "{e}");
    set(json!({ "maxRestoreBuildHours": 3 })).await;
    let built = build(&ops, &w.app, first).await.unwrap();

    node.sweep_built(SystemTime::now() + hours(29));
    assert!(built_rows(&w.c, 0, &w.app, &built) == w.rows[0]);
    set(json!({ "restoreFilesKeptHours": 28 })).await;
    node.sweep_built(SystemTime::now() + hours(29));
    assert_eq!(
        status(&ops, &w.app).await.unwrap_err().code(),
        Some("NOT_FOUND")
    );
}

pub(crate) async fn restore(
    c: &Cluster,
    i: usize,
    app: &str,
    body: Value,
) -> Result<Value, Box<Error>> {
    let request = Request::new(Method::POST, format!("ops/apps/{app}/restore")).json(body);
    let ops = ops_at(c, i).await;
    let transport = ops.transport();
    transport
        .approved(request, None, Some(&crate::common::operator_sign))
        .await
        .map_err(Box::new)
}

/// The kind and value of each row a restore gives back as it was: events (`e`) stay behind, the head
/// (`h`) counts them anew, and each group names its rows its own way.
pub(crate) fn given_back(rows: &Rows) -> Vec<(u8, &[u8])> {
    let kinds = rows.iter().map(|(k, v)| (k[0], v.as_slice()));
    let mut given: Vec<_> = kinds.filter(|(k, _)| !b"eh".contains(k)).collect();
    given.sort_unstable();
    given
}

/// The state of a minute of a running cluster, built and restored: every replica holds what the
/// app had at that minute and nothing it wrote after, and it takes writes again.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_built_minute_is_restored_on_every_replica() {
    let w = backed_up(3).await;
    let ops = ops_at(&w.c, 0).await;
    let built = build(&ops, &w.app, json!({ "minute": FIRST }))
        .await
        .unwrap();
    assert_ne!(read(&w.alice, &w.app).await, w.read_at_first);

    // The operator signs its name and hash, as of any backup.
    let request = Request::new(Method::POST, format!("ops/apps/{}/restore", w.app));
    let unsigned = request.json(json!({ "built": built["name"] }));
    let e = ops.transport().json(unsigned).await.unwrap_err();
    assert_eq!(said(&e), (428, "OPERATOR_SIGNATURE_REQUIRED"), "{e}");
    let signs = e.details().unwrap()["args"].as_str().unwrap().to_owned();
    let signs: Value = serde_json::from_str(&signs).unwrap();
    let app = w.c.nodes[0]
        .as_ref()
        .unwrap()
        .node
        .sys(|s| s.apps.records[&w.app].clone());
    assert_eq!(
        signs,
        json!({
            "org": app.org,
            "backup": built["name"],
            "sha256": built["sha256"],
            "index": signs["index"].as_u64().unwrap(),
            "unproven": false,
            "group": app.group,
            "replicas": [1, 2, 3],
            "bundle": app.bundle,
            "computeBundle": null,
            "useBackupSecrets": false,
        })
    );

    let body = json!({ "built": built["name"] });
    let restored = restore(&w.c, 0, &w.app, body).await.unwrap();
    assert_eq!(restored["backup"]["name"], built["name"]);
    let index = restored["status"]["applied"].as_u64().unwrap();
    for i in 0..3 {
        let rows = rows_on(&w.c, i, &w.app, index).await;
        assert!(given_back(&rows) == given_back(&w.rows[0]), "node {i}");
    }
    assert_eq!(read(&w.alice, &w.app).await, w.read_at_first);
    assert!(set(&w.alice, &w.app, "k1", "again").await > index);
}

/// A restore takes a state that nothing proves only when it says so too.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_unproven_state_is_restored_when_the_request_says_so() {
    let w = ran(1, EVERY + 4).await;
    let (ops, dir) = (ops_at(&w.c, 0).await, backups(&w.c, 0));
    let _name = w.log.copy(&dir, COPY_AT);
    let says = Says {
        unproven: true,
        ..Says::default()
    };
    w.first(&dir, says);
    let asked = json!({ "minute": FIRST, "unproven": true });
    let built = build(&ops, &w.app, asked).await.unwrap();
    let mut body = json!({ "built": built["name"] });
    let e = restore(&w.c, 0, &w.app, body.clone()).await.unwrap_err();
    assert_eq!(said(&e), (409, "NOT_PROVEN"), "{e}");
    body["unproven"] = json!(true);
    let restored = restore(&w.c, 0, &w.app, body).await.unwrap();
    assert_eq!(restored["backup"]["name"], built["name"]);
}

/// The seed has no room for the state: nothing is logged or changed.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_onto_a_full_disk_is_refused_before_it_begins() {
    let w = backed_up(1).await;
    let ops = ops_at(&w.c, 0).await;
    let built = build(&ops, &w.app, json!({ "minute": FIRST }))
        .await
        .unwrap();
    let now = read(&w.alice, &w.app).await;
    let body = json!({ "built": built["name"] });
    testing::disk_free(data_dir(&w.c, 0), 0);
    let e = restore(&w.c, 0, &w.app, body.clone()).await.unwrap_err();
    assert_eq!(said(&e), (409, "NO_DISK_SPACE"), "{e}");
    assert_eq!(read(&w.alice, &w.app).await, now);
    testing::low_disk(data_dir(&w.c, 0), false);
    let _restored = restore(&w.c, 0, &w.app, body).await.unwrap();
    assert_eq!(read(&w.alice, &w.app).await, w.read_at_first);
}

/// What was built elsewhere, or is gone, is not found; and a restore names one source.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_takes_only_what_was_built_on_its_node() {
    let w = backed_up(1).await;
    let ops = ops_at(&w.c, 0).await;
    let built = build(&ops, &w.app, json!({ "minute": FIRST }))
        .await
        .unwrap();
    let both = json!({ "built": built["name"], "backup": built["name"] });
    let e = restore(&w.c, 0, &w.app, both).await.unwrap_err();
    assert_eq!(said(&e), (400, "BAD_REQUEST"), "{e}");
    let as_backup = json!({ "backup": built["name"] });
    let e = restore(&w.c, 0, &w.app, as_backup).await.unwrap_err();
    assert_eq!(said(&e), (404, "BACKUP_NOT_FOUND"), "{e}");
    let node = &w.c.nodes[0].as_ref().unwrap().node;
    node.sweep_built(SystemTime::now() + Duration::from_secs(86_400));
    let gone = json!({ "built": built["name"] });
    let e = restore(&w.c, 0, &w.app, gone).await.unwrap_err();
    assert_eq!(said(&e), (404, "BACKUP_NOT_FOUND"), "{e}");
    assert!(e.to_string().contains("build it again"), "{e}");
}

/// A restore that stopped finds what was built again, however long after, and also on a node that
/// ran again meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_that_stopped_finds_the_built_state_again() {
    let mut w = backed_up(1).await;
    let ops = ops_at(&w.c, 0).await;
    let built = build(&ops, &w.app, json!({ "minute": FIRST }))
        .await
        .unwrap();
    let data = data_dir(&w.c, 0).to_owned();
    testing::restore_resume_after(&data, Duration::from_secs(600));
    calimero_log::testing::fail_replace(&data, w.log.of.group + 1);
    let body = json!({ "built": built["name"] });
    let e = restore(&w.c, 0, &w.app, body).await.unwrap_err();
    assert_eq!(said(&e), (500, "INTERNAL"), "{e}");
    let node = &w.c.nodes[0].as_ref().unwrap().node;
    assert!(node.sys(|s| s.apps.records[&w.app].restore.is_some()));
    node.sweep_built(SystemTime::now() + Duration::from_secs(3 * 86_400));
    assert!(built_rows(&w.c, 0, &w.app, &built) == w.rows[0]);

    testing::restore_resume_after(&data, Duration::ZERO);
    w.c.restart(0, |_| {}).await;
    let node = &w.c.nodes[0].as_ref().unwrap().node;
    let ended = || node.sys(|s| s.apps.records[&w.app].restore.is_none());
    until(EVENTUALLY, "the restore ended", ended).await;
    let _index = set(&w.alice, &w.app, "after", "x").await;
    node.sweep_built(SystemTime::now() + Duration::from_secs(3 * 86_400));
    assert!(!data.join("built").join(&w.app).exists());
}

/// A node whose backup directory has a full copy, a pack and the bytes of the app's file, and the
/// app's log.
async fn with_a_file(w: &crate::common::egress::World) -> (usize, Log) {
    let at = found(EVENTUALLY, "the app has a leader", || {
        w.c.app_leader(&w.app)
    })
    .await;
    let node = &w.c.nodes[at].as_ref().unwrap().node;
    let _report = node.backup_everything().await.unwrap();
    let dir = backups(&w.c, at);
    let log = Log::of(&w.c, at, &w.app).await;
    let last = u64::try_from(log.entries.len()).unwrap() - 1;
    let _name = log.copy(&dir, last - 1);
    let says = Says {
        unproven: true,
        ..Says::default()
    };
    log.pack(&dir, FIRST, (last, last), says);
    (at, log)
}

/// No node's store has the bytes of the app's file any more.
fn forget_the_file(w: &crate::common::egress::World) {
    let bytes = crate::common::egress::file_bytes();
    let hash = hex::encode(calimero_identity::sha256(&bytes));
    for r in w.c.nodes.iter().flatten() {
        r.node.engine.delete_segment(&hash).unwrap();
    }
}

/// The bytes of a built state's files come from beside the backups, and a restore that has them
/// nowhere names what is missing and changes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_files_of_a_built_state_come_from_the_backup_directory() {
    use crate::common::egress::{file_bytes, open, stream};

    let w = open(false).await;
    let (at, log) = with_a_file(&w).await;
    let node = &w.c.nodes[at].as_ref().unwrap().node;
    let (dir, ops) = (backups(&w.c, at), ops_at(&w.c, at).await);
    let last = u64::try_from(log.entries.len()).unwrap() - 1;
    let asked = json!({ "minute": FIRST, "unproven": true });
    let built = build(&ops, &w.app, asked.clone()).await.unwrap();
    assert_eq!(built["missingSegments"], json!([]));

    let segments = dir.join(&w.app).join("segments");
    let away = segments.with_file_name("away");
    std::fs::rename(&segments, &away).unwrap();
    forget_the_file(&w);
    let built = build(&ops, &w.app, asked).await.unwrap();
    let said_last = status(&ops, &w.app).await.unwrap();
    assert_eq!(said_last["built"], built);
    let group = node.hosted(&w.app).unwrap().id();
    // Other backups to take lie where it was built from: one of them does not read.
    let unread = format!("{:020}.{}.x.snap", last + 1, log.of.group);
    let unread_at = dir.join(&w.app).join(&unread);
    std::fs::write(&unread_at, b"x").unwrap();
    let body = json!({ "built": built["name"], "unproven": true });
    let e = restore(&w.c, at, &w.app, body.clone()).await.unwrap_err();
    assert_eq!(said(&e), (409, "RECOVERY_SEGMENTS_MISSING"), "{e}");
    let details = e.details().unwrap();
    assert_eq!(details["unreadBackups"], json!([unread]), "{e}");
    std::fs::remove_file(unread_at).unwrap();
    let missing = details["missingSegments"].clone();
    let missing: Vec<String> = serde_json::from_value(missing).unwrap();
    assert_eq!(missing.len(), 1, "{e}");
    assert_eq!(
        built["missingSegments"],
        json!(missing),
        "known since the build"
    );
    assert!(
        away.join(&missing[0]).exists() && e.to_string().contains(&missing[0]),
        "{e}"
    );
    assert_eq!(node.hosted(&w.app).unwrap().id(), group, "nothing changed");

    std::fs::rename(&away, &segments).unwrap();

    // Nothing built for the app goes while a restore is under way, however old.
    let data = data_dir(&w.c, at).to_owned();
    testing::hold_undos(&data, Some(testing::UndoStep::Write));
    let sweep = async {
        until(EVENTUALLY, "the restore is to be logged", || {
            testing::undo_waits(&data)
        })
        .await;
        node.sweep_built(SystemTime::now() + Duration::from_secs(3 * 86_400));
        testing::hold_undos(&data, None);
    };
    let (restored, ()) = tokio::join!(restore(&w.c, at, &w.app, body), sweep);
    let _restored = restored.unwrap();
    let on_node = w.c.client(at);
    on_node.use_session(w.alice.session().await.unwrap()).await;
    assert_eq!(stream(&w, &on_node).await.unwrap(), file_bytes());
}

/// The bytes of a built state's files that lie nowhere else come from what was brought back, also
/// after the node ran again; no other restore looks there.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_files_of_a_built_state_come_from_what_was_brought_back() {
    use crate::common::egress::{file_bytes, open, stream};

    let mut w = open(false).await;
    let (at, _log) = with_a_file(&w).await;
    let (dir, ops) = (backups(&w.c, at), ops_at(&w.c, at).await);
    let own = dir.join(&w.app).join("segments");
    let brought = dir.join(BROUGHT_BACK).join("r-1/2").join(&w.app);
    std::fs::create_dir_all(&brought).unwrap();
    let brought = brought.join("segments");
    std::fs::rename(&own, &brought).unwrap();
    forget_the_file(&w);
    let segment = (all_files(&brought).into_keys())
        .find(|f| f.file_name().unwrap().len() == 64)
        .unwrap();
    let name = segment.file_name().unwrap().to_owned();
    let asked = json!({ "minute": FIRST, "unproven": true });
    let missing = async || {
        let built = build(&ops, &w.app, asked.clone()).await.unwrap();
        built["missingSegments"].clone()
    };
    assert_eq!(missing().await, json!([]));

    let whole = std::fs::read(&segment).unwrap();
    std::fs::write(&segment, b"x").unwrap();
    assert_eq!(missing().await, json!([name.to_str()]), "it does not open");
    std::fs::write(dir.join("aside"), &whole).unwrap();
    std::fs::remove_file(&segment).unwrap();
    std::os::unix::fs::symlink(dir.join("aside"), &segment).unwrap();
    assert_eq!(missing().await, json!([name.to_str()]), "it is a link");
    std::fs::remove_file(&segment).unwrap();
    std::fs::write(&segment, &whole).unwrap();
    // One that another node uploaded does not stand in the way.
    let others = dir.join(BROUGHT_BACK).join("r-1/1").join(&w.app);
    std::fs::create_dir_all(others.join("segments")).unwrap();
    std::fs::write(others.join("segments").join(&name), b"x").unwrap();
    assert_eq!(missing().await, json!([]));
    // One of its own that is damaged does not stand in the way.
    std::fs::create_dir(&own).unwrap();
    std::fs::write(own.join(&name), b"x").unwrap();
    let built = build(&ops, &w.app, asked.clone()).await.unwrap();
    assert_eq!(built["missingSegments"], json!([]));

    let of_app = std::fs::read_dir(dir.join(&w.app)).unwrap();
    let names = of_app.map(|f| f.unwrap().file_name().into_string().unwrap());
    let state = (names.into_iter())
        .find(|n| n.ends_with("-k.snap"))
        .unwrap();
    let e = restore(&w.c, at, &w.app, json!({ "backup": state }))
        .await
        .unwrap_err();
    assert_eq!(said(&e), (409, "RECOVERY_SEGMENTS_MISSING"), "{e}");

    let before = all_files(&dir.join(BROUGHT_BACK));
    w.c.restart(at, |_| {}).await;
    let body = json!({ "built": built["name"], "unproven": true });
    let _restored = restore(&w.c, at, &w.app, body).await.unwrap();
    let on_node = w.c.client(at);
    on_node.use_session(w.alice.session().await.unwrap()).await;
    assert_eq!(stream(&w, &on_node).await.unwrap(), file_bytes());
    assert!(all_files(&dir.join(BROUGHT_BACK)) == before);
}

/// Says in `folder` what was brought back there.
fn says_ready(folder: &Path, said: &Value) {
    std::fs::write(folder.join("state.json"), said.to_string()).unwrap();
}

/// A build of what was brought back reads that folder alone, once it says that all is there for
/// this app and minute, and names what in it is no good.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_minute_is_built_from_what_was_brought_back_alone() {
    let mut w = backed_up(1).await;
    let ops = ops_at(&w.c, 0).await;
    let own = backups(&w.c, 0);
    let folder = own.join(BROUGHT_BACK).join("r-1");
    let asked = json!({ "minute": SECOND, "broughtBack": "r-1" });
    let refused = async |body: &Value, status: u16, code: &str| {
        let e = build(&ops, &w.app, body.clone()).await.unwrap_err();
        assert_eq!(said(&e), (status, code), "{body}: {e}");
        e.to_string()
    };
    for id in ["", ".", "../r-1", "r_1", &"a".repeat(65)] {
        let body = json!({ "minute": SECOND, "broughtBack": id });
        let _why = refused(&body, 400, "BAD_REQUEST").await;
    }
    let _why = refused(&asked, 409, "NOT_BROUGHT_BACK").await;
    let name = w.log.copy(&folder.join("1"), COPY_AT);
    w.first(&folder, Says::default());
    w.second(&folder, Says::default());
    let _why = refused(&asked, 409, "NOT_BROUGHT_BACK").await;
    let all = json!({ "id": "r-1", "app": w.app, "minute": SECOND, "what": "state", "tars": 3 });
    for (field, other) in [
        ("id", json!("r-2")),
        ("app", json!("another")),
        ("minute", json!(FIRST)),
        ("what", json!("files")),
        ("minute", json!(null)),
    ] {
        let mut said = all.clone();
        said[field] = other;
        says_ready(&folder, &said);
        let _why = refused(&asked, 409, "NOT_BROUGHT_BACK").await;
    }
    says_ready(&folder, &all);
    let built = build(&ops, &w.app, asked.clone()).await.unwrap();
    assert_eq!(built["proven"], true, "{built}");
    assert!(built_rows(&w.c, 0, &w.app, &built) == w.rows[1]);
    let how = status(&ops, &w.app).await.unwrap();
    assert_eq!(how["broughtBack"], "r-1", "{how}");

    // Files of the same names that another node uploaded take nothing away.
    let others = folder.join("0").join(&w.app);
    std::fs::create_dir_all(&others).unwrap();
    let real = folder.join("1").join(&w.app);
    let (manifest, proof) = (format!("{name}.manifest"), format!("{name}.proof"));
    let read = |name: &str| std::fs::read(real.join(name)).unwrap();
    let mut as_long = read(&name);
    as_long[0] ^= 1;
    for (copy, said, proves) in [
        (&as_long[..], read(&manifest), None),
        (b"x", read(&manifest), Some(b"x")),
        (&as_long[..], b"x".to_vec(), Some(b"x")),
    ] {
        std::fs::write(others.join(&name), copy).unwrap();
        std::fs::write(others.join(&manifest), said).unwrap();
        if let Some(proves) = proves {
            std::fs::write(others.join(&proof), proves).unwrap();
        }
        let built = build(&ops, &w.app, asked.clone()).await.unwrap();
        assert_eq!(
            (&built["proven"], &built["unread"]),
            (&json!(true), &json!([]))
        );
        assert!(built_rows(&w.c, 0, &w.app, &built) == w.rows[1]);
    }

    // The node's own directory has each of these whole.
    let pack = |minute: u64| format!("{PIECES}/{minute}.1.0000000000000000.pack");
    let (first, second) = (folder.join(pack(FIRST)), folder.join(pack(SECOND)));
    let whole = std::fs::read(&first).unwrap();
    std::fs::remove_file(&first).unwrap();
    let _why = refused(&asked, 409, "BACKUP_GAP").await;
    std::fs::write(&first, b"x").unwrap();
    let why = refused(&asked, 409, "BACKUP_GAP").await;
    assert!(why.contains(&pack(FIRST)), "it does not open: {why}");
    std::fs::remove_file(&first).unwrap();
    std::os::unix::fs::symlink(own.join(pack(FIRST)), &first).unwrap();
    let why = refused(&asked, 409, "BACKUP_GAP").await;
    assert!(why.contains(&pack(FIRST)), "it is a link: {why}");
    std::fs::remove_file(&first).unwrap();
    let made = std::process::Command::new("mkfifo").arg(&first).status();
    assert!(made.unwrap().success());
    let why = refused(&asked, 409, "BACKUP_GAP").await;
    assert!(why.contains(&pack(FIRST)), "it is a pipe: {why}");
    std::fs::remove_file(&first).unwrap();
    std::fs::write(&first, &whole).unwrap();
    let away = folder.with_file_name("away");
    std::fs::rename(folder.join(PIECES), &away).unwrap();
    std::os::unix::fs::symlink(own.join(PIECES), folder.join(PIECES)).unwrap();
    let why = refused(&asked, 400, "BAD_BACKUP").await;
    assert!(why.contains(&format!("{PIECES}: ")), "{why}");
    std::fs::remove_file(folder.join(PIECES)).unwrap();
    std::fs::rename(&away, folder.join(PIECES)).unwrap();
    let proven = std::fs::read(&second).unwrap();
    let says = Says {
        unproven: true,
        ..Says::default()
    };
    w.second(&folder, says);
    let _why = refused(&asked, 409, "NOT_PROVEN").await;
    std::fs::write(&second, proven).unwrap();

    // The node's own files are not needed, and a node that ran again goes on with what is there.
    std::fs::remove_dir_all(own.join(PIECES)).unwrap();
    std::fs::remove_dir_all(own.join(&w.app)).unwrap();
    let before = all_files(&folder);
    w.c.restart(0, |_| {}).await;
    let ops = ops_at(&w.c, 0).await;
    let built = build(&ops, &w.app, asked).await.unwrap();
    let body = json!({ "built": built["name"] });
    let restored = restore(&w.c, 0, &w.app, body).await.unwrap();
    let index = restored["status"]["applied"].as_u64().unwrap();
    let rows = rows_on(&w.c, 0, &w.app, index).await;
    assert!(given_back(&rows) == given_back(&w.rows[1]));
    assert!(all_files(&folder) == before);
}

/// A restore that names the group it replaces changes nothing once the app is in another one.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_of_another_group_than_the_one_named_is_refused() {
    let w = backed_up(1).await;
    let ops = ops_at(&w.c, 0).await;
    let built = build(&ops, &w.app, json!({ "minute": SECOND }))
        .await
        .unwrap();
    let node = &w.c.nodes[0].as_ref().unwrap().node;
    let group = || node.sys(|s| s.apps.records[&w.app].group);
    let first = group();
    let body = json!({ "built": built["name"], "group": first });
    let _restored = restore(&w.c, 0, &w.app, body.clone()).await.unwrap();
    let second = group();
    assert_ne!(first, second);
    let e = restore(&w.c, 0, &w.app, body).await.unwrap_err();
    assert_eq!(said(&e), (409, "APP_GROUP_CHANGED"), "{e}");
    assert_eq!(group(), second, "nothing changed");
}

/// Neither route answers anyone but the operator, nor one who only says that a node vouches for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_build_routes_are_the_operators_alone() {
    let c = Cluster::start(1).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let app = deploy(&alice, "kv").await;
    let path = format!("ops/apps/{app}/build");
    let wrong = c.client(0);
    wrong.use_api_key("not-the-ops-token").await;
    let vouched = [("x-calimero-relay-operator", "1"), ("x-calimero-node", "1")];
    for (who, cl, headers) in [
        ("no token", c.client(0), &[][..]),
        ("a wrong token", wrong, &[]),
        ("a member", alice, &[]),
        ("a peer nobody identified", c.client(0), &vouched),
    ] {
        for method in [Method::GET, Method::POST] {
            let mut request = Request::new(method.clone(), path.clone());
            if method == Method::POST {
                request = request.json(json!({ "minute": 1 }));
            }
            for (name, value) in headers {
                let name = reqwest::header::HeaderName::from_static(name);
                request = request.header(name, reqwest::header::HeaderValue::from_static(value));
            }
            let e = cl.transport().json(request).await.unwrap_err();
            assert_eq!(said(&e), (403, "FORBIDDEN"), "{who}, {method}: {e}");
        }
    }
    let ops = ops_at(&c, 0).await;
    let e = status(&ops, &app).await.unwrap_err();
    assert_eq!(
        said(&e),
        (404, "NOT_FOUND"),
        "none of them began a build: {e}"
    );
}

/// The organization an app is in now decides, not the one it was in.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_release_is_judged_by_the_organization_the_app_moved_to() {
    let c = Cluster::start_with(3, |config| {
        let release = if config.node_id == 3 {
            "2.0.0"
        } else {
            "1.0.0"
        };
        config.tee_release = Some(release.into());
    })
    .await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let app = deploy(&alice, "kv").await;
    let node = &c.nodes[0].as_ref().unwrap().node;
    let first = node.sys(|s| s.apps.records[&app].org.clone());
    let other = wire(alice.orgs().create("other", None, None).await.unwrap());
    let other = other["orgId"].as_str().unwrap().to_owned();
    let approved = (alice.orgs()).release_approval(&other, "2.0.0", Some(true), Some(&mut pk));
    let _approved = approved.await.unwrap();
    let ops = ops_at(&c, 2).await;
    let asked = async || {
        let e = build(&ops, &app, json!({ "minute": 1 })).await.unwrap_err();
        said(&e).0
    };
    assert_eq!(asked().await, 403);
    for (org, expected) in [(&other, 404), (&first, 403)] {
        let moved = (alice.apps()).app_move(&app, org, Some(false), Some(&mut pk));
        let _moved = moved.await.unwrap();
        assert_eq!(asked().await, expected);
    }
}

/// What the operator signs names one built state: it restores no other of the same app.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_signature_for_one_built_state_restores_no_other() {
    use base64::Engine as _;

    let w = backed_up(1).await;
    let ops = ops_at(&w.c, 0).await;
    let mut built = Vec::new();
    for minute in [FIRST, SECOND] {
        let state = build(&ops, &w.app, json!({ "minute": minute })).await;
        built.push(state.unwrap()["name"].clone());
    }
    let send = async |body: Value| {
        let request = Request::new(Method::POST, format!("ops/apps/{}/restore", w.app));
        ops.transport().json(request.json(body)).await
    };
    let e = send(json!({ "built": built[0] })).await.unwrap_err();
    assert_eq!(said(&e), (428, "OPERATOR_SIGNATURE_REQUIRED"), "{e}");
    let asked = e.details().unwrap();
    let message = asked["message"].as_str().unwrap();
    let message = (base64::engine::general_purpose::STANDARD.decode(message)).unwrap();
    let signature = hex::encode(crate::common::operator_sign(&message));
    let proof = json!({ "nonce": asked["nonce"], "signature": signature });
    let e = send(json!({ "built": built[1], "operatorProof": proof })).await;
    let e = e.unwrap_err();
    assert_eq!(said(&e), (403, "BAD_OPERATOR_SIGNATURE"), "{e}");
    assert_ne!(
        read(&w.alice, &w.app).await,
        w.read_at_first,
        "nothing changed"
    );
    let restored = send(json!({ "built": built[0], "operatorProof": proof })).await;
    assert_eq!(restored.unwrap()["backup"]["name"], built[0]);
    assert_eq!(read(&w.alice, &w.app).await, w.read_at_first);
}
