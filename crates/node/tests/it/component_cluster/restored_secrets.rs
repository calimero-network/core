//! An app's secret values over a restore and an undo: an app that is there keeps its present ones,
//! and the backup's come back only where the caller chose them or the app is gone.

use super::*;
use std::collections::BTreeMap;

use calimero_client::Passkey;
use calimero_log::{Group, WriteError};
use calimero_node::app::AppMachine;
use calimero_node::component::{encode_entry, ComponentCmd};
use calimero_node::node::{CallRequest, ViewRequest, SYSTEM_GROUP};
use calimero_node::recovery_disk as disk;
use calimero_node::system::cluster_version::Feature;
use calimero_node::system::{shard, SystemCmd};
use calimero_node::testing::{hold_undos, UndoStep};
use common::finished_run;
use tokio::task::JoinHandle;

/// The declared secrets, each with the host it is for.
const SECRETS: [(&str, &str); 4] = [
    ("ADDED", "added.outbound.test"),
    ("KEPT", "kept.outbound.test"),
    ("REMOVED", "removed.outbound.test"),
    ("REPLACED", "replaced.outbound.test"),
];
const PACKAGE: &str = "com.calimero.keeps-secrets";
const BEFORE: [(&str, &str); 3] = [
    ("KEPT", "kept"),
    ("REPLACED", "old"),
    ("REMOVED", "removed"),
];
const NOW: [(&str, &str); 3] = [("ADDED", "added"), ("KEPT", "kept"), ("REPLACED", "new")];

/// What [`World::upgraded`] leaves of [`NOW`].
const SINCE_UPGRADE: [(&str, &str); 2] = [("KEPT", "kept"), ("REPLACED", "newer")];

struct World {
    c: Cluster,
    alice: Client,
    pk: SoftAuthenticator,
    app: String,
    /// The node that holds the backup.
    at: usize,
    backup: String,
}

/// An app with the secrets [`BEFORE`], backed up, and [`NOW`] since; both its releases declare all.
async fn world(configure: impl Fn(&mut calimero_node::Config)) -> World {
    world_of(3, configure).await
}

async fn world_of(nodes: u64, configure: impl Fn(&mut calimero_node::Config)) -> World {
    let c = Cluster::start_with(nodes, configure).await;
    let (alice, pk) = signed_up(&c, 0, "alice").await;
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[23; 32]);
    let sends = SECRETS.map(|(_, host)| format!("https://{host}/v1/"));
    let sends = sends.each_ref().map(String::as_str);
    for version in ["0.1.0", "0.2.0"] {
        let wasm = variant(&kv_wasm(), version);
        let mpk = mpk_with_secrets(PACKAGE, version, &wasm, &publisher, &sends, Some(&SECRETS));
        let _ok = alice.packages().upload(mpk, None).await.unwrap();
    }
    let made = json!({ "name": "kv", "package": PACKAGE, "version": "0.1.0" });
    let app = alice.apps().create(typed(made)).await.unwrap().app_id;
    let mut w = World {
        c,
        alice,
        pk,
        app,
        at: 0,
        backup: String::new(),
    };
    for (name, value) in BEFORE {
        w.set(name, value).await;
    }
    w.write("backed up").await;
    w.at = crate::harness::poll::found(LONG, "the app is led", || w.c.app_leader(&w.app)).await;
    w.backup = backed_up(&w.c, w.at, &w.app).await;
    w.write("later").await;
    w.set("REPLACED", "new").await;
    w.set("ADDED", "added").await;
    let _gone = (w
        .alice
        .apps()
        .secret_clear(&w.app, "REMOVED", Some(&mut w.pk))
        .await)
        .unwrap();
    w
}

const BEFORE_PRESENT_SECRETS: &str = "1.0.13";

fn before_the_choice(config: &mut calimero_node::Config) {
    let version = Some(BEFORE_PRESENT_SECRETS);
    calimero_node::testing::advertise_cluster_version(&config.public_url, version);
}

fn at_the_choice(config: &mut calimero_node::Config) {
    let version = Some(Feature::PresentSecrets.since());
    calimero_node::testing::advertise_cluster_version(&config.public_url, version);
}

const LONG: Duration = Duration::from_secs(20);

/// Until the clock shows a later second than `at`.
async fn past(at: u64) {
    while calimero_node::types::now_secs() <= at {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn backed_up(c: &Cluster, at: usize, app: &str) -> String {
    let node = &c.nodes[at].as_ref().unwrap().node;
    let _report = node.backup_everything().await.unwrap();
    let dir = node.config.backup_dir.clone().unwrap().join(app);
    let files = std::fs::read_dir(dir).unwrap();
    let names = files.map(|f| f.unwrap().file_name().into_string().unwrap());
    names.filter(|n| n.ends_with(".snap")).max().unwrap()
}

fn values(all: &[(&str, &str)]) -> BTreeMap<String, String> {
    all.iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

#[allow(clippy::result_large_err, reason = "the client's own error type")]
impl World {
    async fn set(&mut self, name: &str, value: &str) {
        let set = (self.alice.apps()).secret_set(&self.app, name, value, Some(&mut self.pk));
        let _set = set.await.unwrap();
    }

    async fn write(&self, value: &str) {
        let entry = json!({ "key": "k", "value": value });
        let set = (self.alice.apps()).call(&self.app, "set", Some(entry), None, None, None);
        let _set = set.await.unwrap();
    }

    /// Writes `value` until the app is at an entry whose digest its replicas record.
    async fn up_to_a_digest(&self, value: &str) -> crate::builds::At {
        loop {
            self.write(value).await;
            let at = crate::builds::now(&self.c, self.at, &self.app).await;
            if at.id.index % crate::builds::EVERY == 0 {
                return at;
            }
        }
    }

    fn node(&self, i: usize) -> &Arc<calimero_node::Node> {
        &self.c.nodes[i].as_ref().unwrap().node
    }

    fn silence(&self, silent: bool) {
        for r in self.c.nodes.iter().flatten() {
            calimero_node::testing::silence_secrets(&r.node.config.data_dir, silent);
        }
    }

    fn group(&self) -> u64 {
        self.node(self.at).sys(|s| s.apps.records[&self.app].group)
    }

    async fn ops(&self) -> Client {
        let ops = self.c.client(self.at);
        ops.use_api_key("ops-secret").await;
        ops
    }

    async fn restore(&self, more: Value) -> calimero_client::Result<Value> {
        let mut body = json!({ "backup": self.backup });
        body.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        let path = format!("ops/apps/{}/restore", self.app);
        common::ops_signed(&self.ops().await, &path, body).await
    }

    /// What `key` holds, and the secret values every replica has.
    async fn holds(&self, value: &str, secrets: &[(&str, &str)]) {
        let key = json!({ "key": "k" });
        assert_eq!(
            strong_view(&self.alice, &self.app, "get", key).await,
            json!(value)
        );
        let expected = values(secrets);
        for i in 0..self.c.nodes.len() {
            let have = || {
                let group = self.node(i).hosted(&self.app)?;
                let all = group.read_local(|m, _| m.instance_secrets());
                Some(
                    all.into_iter()
                        .map(|(k, v)| (k, v.value.0))
                        .collect::<BTreeMap<_, _>>(),
                )
            };
            let what = format!("node {i} has the secret values");
            let same = || have().as_ref() == Some(&expected);
            crate::harness::poll::until(LONG, &what, same).await;
        }
    }

    /// How many values node `at` keeps for restores.
    fn kept(&self) -> usize {
        self.kept_on(self.at)
    }

    fn kept_on(&self, i: usize) -> usize {
        let kept = self
            .node(i)
            .engine
            .get_node_meta::<Value>("restore-secrets")
            .unwrap();
        let kept = kept.unwrap_or_default();
        kept.as_object().map_or(0, |all| {
            all.values().map(|k| k.as_array().unwrap().len()).sum()
        })
    }

    /// The restore's statement signed by the operator, as the body carries it.
    fn signed(&self, more: Value) -> Value {
        let source = self.node(self.at).config.backup_dir.clone().unwrap();
        let bytes = std::fs::read(source.join(&self.app).join(&self.backup)).unwrap();
        let sha256 = hex::encode(calimero_identity::sha256(&bytes));
        let node = self.node(self.at);
        let app = node.sys(|s| s.apps.records[&self.app].clone());
        let me = node.config.node_id;
        let mut replicas = vec![me];
        replicas.extend(app.replicas.iter().copied().filter(|id| *id != me));
        let found =
            calimero_node::backup::find(&source, node.cluster_key(), &self.app, &self.backup);
        let mut args = json!({ "org": app.org, "backup": self.backup, "sha256": sha256,
            "index": found.unwrap().index, "unproven": false, "group": app.group,
            "replicas": replicas, "bundle": app.bundle,
            "computeBundle": app.compute_bundle, "useBackupSecrets": false });
        args.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        let statement = common::operator_statement(&self.app, "__restore_app", &args);
        let cluster = &self.node(self.at).config.cluster;
        let signature = common::operator_sign(&statement.operator_message(cluster));
        json!({ "nonce": statement.nonce, "signature": hex::encode(signature) })
    }

    /// Upgrades the app to 0.2.0, then changes its secrets to [`SINCE_UPGRADE`].
    async fn upgraded(&mut self) {
        let to = typed(json!({ "version": "0.2.0" }));
        let up = (self.alice.apps()).upgrade(&self.app, to, Some(&mut self.pk));
        let _up = up.await.unwrap();
        self.set("REPLACED", "newer").await;
        let gone = (self.alice.apps()).secret_clear(&self.app, "ADDED", Some(&mut self.pk));
        let _gone = gone.await.unwrap();
    }

    fn data(&self, i: usize) -> std::path::PathBuf {
        self.node(i).config.data_dir.clone()
    }

    /// A restore of `backup` sent to node `at`.
    async fn restore_begun(&self, more: Value) -> JoinHandle<calimero_client::Result<Value>> {
        let (ops, path) = (self.ops().await, format!("ops/apps/{}/restore", self.app));
        let mut body = json!({ "backup": self.backup });
        (body.as_object_mut().unwrap()).extend(more.as_object().unwrap().clone());
        tokio::spawn(async move { common::ops_signed(&ops, &path, body).await })
    }

    /// An undo sent to node 0.
    async fn undo_begun(&mut self) -> JoinHandle<calimero_client::Result<Value>> {
        self.undo_begun_on(0).await
    }

    async fn undo_begun_on(&mut self, i: usize) -> JoinHandle<calimero_client::Result<Value>> {
        let (client, app) = (self.c.client(i), self.app.clone());
        client
            .use_session(self.alice.session().await.unwrap())
            .await;
        let mut pk = self.pk.clone();
        let _counted = self.pk.get(b"the copy signs one");
        tokio::spawn(async move {
            let undone = client.apps().undo(&app, None, None, Some(&mut pk)).await;
            undone.map(wire)
        })
    }

    /// Until a restore or an undo has read the secret values on node `i`, which holds it there.
    async fn read_once(&self, i: usize) {
        let waits = || calimero_node::testing::undo_waits(&self.data(i));
        crate::harness::poll::until(LONG, "the values are read", waits).await;
    }

    async fn at_its_seed(&self, times: usize) {
        let reached = || calimero_node::testing::seeds_reached(&self.data(self.at)) == times;
        crate::harness::poll::until(LONG, "the restore is at its seed", reached).await;
    }

    /// The group the app left, on each node where it waits.
    fn left(&self) -> Vec<Option<u64>> {
        let left = |i| self.node(i).left_group(&self.app).map(|g| g.id());
        (0..self.c.nodes.len()).map(left).collect()
    }

    /// What node `to` answers a Raft message of node `from` for `group`.
    async fn asks(
        &self,
        from: usize,
        to: usize,
        group: u64,
        rpc: impl Fn(u64) -> Value,
    ) -> Result<Value, String> {
        let (from, to) = (self.node(from), &self.node(to).config);
        let rpc = rpc(from.config.node_id);
        let body = json!({ "group": group, "target": to.node_id, "rpc": rpc });
        let answer = from.peer_post(&to.public_url, "internal/raft", &body).await;
        answer.map_err(|e| format!("{e:#}"))
    }

    async fn record(&self) -> Value {
        wire(self.alice.apps().get(&self.app).await.unwrap())
    }

    fn restoring(&self) -> bool {
        (self.node(self.at)).sys(|s| s.apps.records[&self.app].restore.is_some())
    }

    async fn sent(&self, body: Value) -> calimero_client::Result<Value> {
        let path = format!("ops/apps/{}/restore", self.app);
        let request = Request::new(Method::POST, path).json(body);
        self.ops().await.transport().json(request).await
    }
}

/// A restore of an app that is there keeps its present secret values: one replaced since the
/// backup stays replaced, one removed stays removed, and one set since stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restored_app_keeps_its_present_secrets() {
    let w = world(|_| {}).await;
    let restored = w.restore(json!({})).await.unwrap();
    let gone = || w.left() == [None; 3];
    crate::harness::poll::until(Duration::from_secs(5), "the group left goes", gone).await;
    w.holds("backed up", &NOW).await;
    assert!(!restored.to_string().contains("kept"), "{restored}");
    assert_eq!(w.kept(), 0, "dropped with the end of the restore");
}

/// Where no leader of the app's group answers, a restore is refused before anything changes, names
/// the reason and the option, and says nothing of it to a caller without the operator's token.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_stops_where_the_present_secrets_cannot_be_reached() {
    let mut w = world(|_| {}).await;
    let (leader, group) = (w.at, w.group());
    w.at = (leader + 1) % 3;
    w.backup = backed_up(&w.c, w.at, &w.app).await;
    // The leader is down, and the other two elect none.
    for i in 0..3 {
        calimero_node::testing::hold_raft(&w.c.urls[i], group, true);
    }
    w.c.stop(leader).await;
    // The stopped node may have led the cluster's own groups too, which elect another first.
    let refused = crate::harness::poll::eventually(LONG, "the app's group is asked", || async {
        let e = w.restore(json!({})).await.unwrap_err();
        assert_eq!(w.group(), group, "nothing was logged");
        let early = e.code() == Some("UNAVAILABLE") || e.to_string().contains("could not catch up");
        if early {
            Err(e)
        } else {
            Ok(e)
        }
    });
    let e = refused.await;
    assert_eq!(e.code(), Some("PRESENT_SECRETS_UNREACHABLE"), "{e}");
    let why = e.to_string();
    assert!(
        why.contains("no leader") && why.contains("useBackupSecrets"),
        "{why}"
    );
    assert_eq!(w.group(), group, "nothing was logged");
    assert_eq!(w.kept(), 0);

    let path = format!("ops/apps/{}/restore", w.app);
    let body = json!({ "backup": w.backup });
    let request = Request::new(Method::POST, path).json(body);
    let e = w.alice.transport().json(request).await.unwrap_err();
    assert!(!e.to_string().contains("secret"), "{e}");
    for i in 0..3 {
        calimero_node::testing::hold_raft(&w.c.urls[i], group, false);
    }
}

/// The backup's secret values come back where the caller chose them.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_takes_the_backups_secrets_only_where_chosen() {
    let w = world(|_| {}).await;
    w.silence(true);
    let e = w.restore(json!({})).await.unwrap_err();
    assert_eq!(e.code(), Some("PRESENT_SECRETS_UNREACHABLE"), "{e}");
    let _restored = w
        .restore(json!({ "useBackupSecrets": true }))
        .await
        .unwrap();
    w.holds("backed up", &BEFORE).await;
    assert_eq!(w.kept(), 0);
}

/// The minutes of an app are built from the log each was in, across an upgrade, an undo and a
/// restore; and one that is restored brings its own secret values back where the caller chose them.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_minute_is_built_on_each_side_of_an_upgrade_an_undo_and_a_restore() {
    use crate::builds;
    use crate::common::egress::restore_undone;

    let mut w = world(|_| {}).await;
    let ops = w.ops().await;
    let mut had = Vec::new();
    for (minute, then) in [(10, "upgraded"), (20, "undone"), (30, "restored")] {
        match then {
            "undone" => {
                let (alice, pk) = (w.alice.apps(), &mut w.pk);
                let undone = alice.undo(&w.app, None, None, Some(pk)).await.map(wire);
                assert_eq!(undone.unwrap()["restored"], true);
            }
            "restored" => {
                let path = format!("ops/apps/{}/restore", w.app);
                let body = json!({ "backup": w.backup });
                let _restored = restore_undone(&ops, &path, body).await.unwrap();
            }
            _ => {}
        }
        let began = w.up_to_a_digest("begun").await;
        if then == "upgraded" {
            w.upgraded().await;
        }
        let end = w.up_to_a_digest(then).await;
        builds::back_up(&w.c, w.at, &w.app, minute, [&began, &end]).await;
        had.push((minute, w.group(), end.rows));
    }
    for (minute, group, rows) in &had {
        let asked = json!({ "minute": minute });
        let built = builds::build(&ops, &w.app, asked).await.unwrap();
        assert_eq!(
            (&built["proven"], &built["group"]),
            (&json!(true), &json!(group))
        );
        assert!(
            builds::built_rows(&w.c, w.at, &w.app, &built) == *rows,
            "{built}"
        );
    }

    let built = builds::build(&ops, &w.app, json!({ "minute": 10 })).await;
    let chosen = json!({ "built": built.unwrap()["name"], "useBackupSecrets": true });
    let _restored = builds::restore(&w.c, w.at, &w.app, chosen).await.unwrap();
    w.holds("upgraded", &SINCE_UPGRADE).await;
}

/// An app of a cluster founded again is gone by that cluster's own state: its backup's secret
/// values come back without the option.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_founded_clusters_app_takes_its_backups_secrets() {
    let mut w = world(|_| {}).await;
    let node = Arc::clone(w.node(w.at));
    let (name, store) = (
        node.config.cluster.clone(),
        node.config.backup_dir.clone().unwrap(),
    );
    drop(node);
    for i in 0..3 {
        w.c.stop(i).await;
    }
    let c = Cluster::start_with(3, |config| {
        config.cluster.clone_from(&name);
        if config.node_id == 1 {
            config.restore_from = Some(store.clone());
        }
    })
    .await;
    let old = std::mem::replace(&mut w.c, c);
    w.alice = w.c.client(0);
    let _s = w.alice.sign_in(&mut w.pk).await.unwrap();
    w.at = 0;
    w.silence(true);
    let _restored = w.restore(json!({})).await.unwrap();
    w.holds("backed up", &BEFORE).await;
    drop(old);
}

/// Until its new group holds the present secret values, a restored app answers nothing and no
/// replica joins it, also where its seed stops in between and starts again.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_cut_before_its_seed_answers_nothing_and_ends_with_the_present_secrets() {
    let resume = |config: &mut calimero_node::Config| {
        calimero_node::testing::restore_resume_after(&config.data_dir, Duration::from_secs(1));
    };
    let mut w = world(resume).await;
    let (data, before) = (w.node(w.at).config.data_dir.clone(), w.group());
    calimero_node::testing::hold_seeds(&data, true);
    let ops = w.ops().await;
    let path = format!("ops/apps/{}/restore", w.app);
    let body = json!({ "backup": w.backup });
    let sent = tokio::spawn(async move { common::ops_signed(&ops, &path, body).await.is_ok() });
    crate::harness::poll::until(LONG, "the restore is logged", || w.group() != before).await;
    // A node stopped before that waits on for the new group's leader, its store open.
    let reached = || calimero_node::testing::seeds_reached(&data) > 0;
    crate::harness::poll::until(LONG, "the restore is at its seed", reached).await;
    let session = w.alice.session().await.unwrap();
    for cut in [false, true] {
        if cut {
            sent.abort();
            w.c.restart(w.at, |_| {}).await;
        }
        let client = w.c.client(w.at);
        client.use_session(session.clone()).await;
        let read = crate::harness::poll::eventually(LONG, "the node answers", || async {
            match client.apps().secrets(&w.app).await.map(wire) {
                Err(e) if e.code() == Some("APP_RESTORING") => Ok(()),
                other => Err(format!("{other:?}")),
            }
        });
        read.await;
        let entry = json!({ "key": "k" });
        let view = client
            .apps()
            .view(&w.app, "get", Some(entry), None, None)
            .await;
        assert_eq!(
            view.unwrap_err().code(),
            Some("APP_RESTORING"),
            "cut: {cut}"
        );
        let led = || {
            w.node(w.at)
                .hosted(&w.app)
                .is_some_and(|g| g.status().is_leader)
        };
        crate::harness::poll::until(LONG, "the seed leads the new group", led).await;
        let members = w.node(w.at).hosted(&w.app).unwrap().status();
        assert_eq!(members.voters, [w.at as u64 + 1], "cut: {cut}");
        assert!(members.learners.is_empty(), "cut: {cut}");
        assert_eq!(w.kept(), 1);
    }
    calimero_node::testing::hold_seeds(&data, false);
    let ended = || w.node(0).sys(|s| s.apps.records[&w.app].restore.is_none());
    crate::harness::poll::until(LONG, "the restore ended", ended).await;
    w.holds("backed up", &NOW).await;
    crate::harness::poll::until(LONG, "the kept values are dropped", || w.kept() == 0).await;
}

/// The statement and the field agree on whose secret values are used, in both directions, and what
/// a refused restore kept is dropped.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_whose_signature_says_other_secrets_is_refused() {
    let w = world(|_| {}).await;
    let group = w.group();
    let chosen = json!({ "useBackupSecrets": true });
    for (field, stated) in [(true, json!({})), (false, chosen)] {
        let proof = w.signed(stated);
        let body = json!({ "backup": w.backup, "useBackupSecrets": field, "operatorProof": proof });
        let e = w.sent(body).await.unwrap_err();
        assert_eq!(e.code(), Some("BAD_OPERATOR_SIGNATURE"), "{field}: {e}");
    }
    assert_eq!((w.group(), w.kept()), (group, 0));

    // One for the group the app left with the first: what it kept goes at once.
    let proof = w.signed(json!({}));
    let body = json!({ "backup": w.backup, "group": group, "operatorProof": proof });
    let _restored = w.sent(body.clone()).await.unwrap();
    let e = w.sent(body).await.unwrap_err();
    assert_eq!(e.code(), Some("APP_GROUP_CHANGED"), "{e}");
    assert_eq!(w.kept(), 0);
}

/// Below the cluster version that brings the choice a restore with it is refused before anything
/// is signed, never made without it; one that does not choose goes on, with the present values.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_does_not_take_the_backups_secrets_below_their_cluster_version() {
    let w = world(before_the_choice).await;
    let group = w.group();
    let chosen = json!({ "backup": w.backup, "useBackupSecrets": true });
    let e = w.sent(chosen).await.unwrap_err();
    assert_eq!(e.code(), Some("FEATURE_NOT_ACTIVE"), "{e}");
    assert_eq!(w.group(), group);
    let _restored = w.restore(json!({})).await.unwrap();
    w.holds("backed up", &NOW).await;
}

/// An undo does as such a restore.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_does_not_take_its_points_secrets_below_their_cluster_version() {
    let mut w = world(before_the_choice).await;
    w.upgraded().await;
    let group = w.group();
    let undo = w.alice.apps().undo(&w.app, None, Some(true), None);
    let e = undo.await.unwrap_err();
    assert_eq!(e.code(), Some("FEATURE_NOT_ACTIVE"), "{e}");
    assert_eq!(w.group(), group);
    let undone = (w.alice.apps()).undo(&w.app, None, None, Some(&mut w.pk));
    assert!(undone.await.unwrap().restored);
    w.holds("later", &SINCE_UPGRADE).await;
}

/// At that version a restore and an undo take the choice.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_backups_secrets_may_be_chosen_at_their_cluster_version() {
    let mut w = world(at_the_choice).await;
    let restored = w.restore(json!({ "useBackupSecrets": true })).await;
    assert_eq!(restored.unwrap()["useBackupSecrets"], true);
    w.holds("backed up", &BEFORE).await;

    let to = typed(json!({ "version": "0.2.0" }));
    let _up = (w.alice.apps().upgrade(&w.app, to, Some(&mut w.pk)).await).unwrap();
    w.set("REPLACED", "newer").await;
    let undo = (w.alice.apps()).undo(&w.app, None, Some(true), Some(&mut w.pk));
    let undone = wire(undo.await.unwrap());
    assert_eq!(
        (&undone["restored"], &undone["useBackupSecrets"]),
        (&json!(true), &json!(true))
    );
    assert_eq!(w.record().await["lastUpgrade"]["useBackupSecrets"], true);
    w.holds("backed up", &BEFORE).await;
}

/// An undo of an upgrade keeps the present secret values too, whichever node it is asked of, is
/// refused where they cannot be reached, and takes the restore point's only where chosen.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undone_app_keeps_its_present_secrets() {
    an_undo_uses(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undone_app_takes_its_points_secrets_where_chosen() {
    an_undo_uses(true).await;
}

async fn an_undo_uses(chosen: bool) {
    let mut w = world(|_| {}).await;
    // The state just before the upgrade has the secrets as they are now.
    let at_upgrade = NOW;
    w.upgraded().await;
    let session = w.alice.session().await.unwrap();
    let holder = w.node(0).sys(|s| {
        let point = s.apps.records[&w.app].restore_point.clone().unwrap();
        point.file.unwrap().node
    });
    let other = (0..3)
        .find(|i| w.node(*i).config.node_id != holder)
        .unwrap();
    let client = w.c.client(other);
    client.use_session(session).await;
    let group = w.group();
    w.silence(true);
    let refused = client.apps().undo(&w.app, None, None, Some(&mut w.pk));
    let e = refused.await.unwrap_err();
    assert_eq!(e.code(), Some("PRESENT_SECRETS_UNREACHABLE"), "{e}");
    assert_eq!(w.group(), group, "nothing was undone");
    w.silence(chosen);
    let choice = chosen.then_some(true);
    let undone = client.apps().undo(&w.app, None, choice, Some(&mut w.pk));
    assert!(undone.await.unwrap().restored);
    let expected: &[_] = if chosen { &at_upgrade } else { &SINCE_UPGRADE };
    w.holds("later", expected).await;
}

/// Who may not undo learns nothing of whether the app's secrets can be reached.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_judges_who_asks_before_the_secrets() {
    let mut w = world(|_| {}).await;
    let to = typed(json!({ "version": "0.2.0" }));
    let _up = (w.alice.apps().upgrade(&w.app, to, Some(&mut w.pk)).await).unwrap();
    let (dave, mut dave_pk) = signed_up(&w.c, 1, "dave").await;
    let org = home_org(&w.alice).await;
    common::egress::join(&w.alice, &mut w.pk, &org, "member", &dave).await;
    let _s = dave.sign_in(&mut dave_pk).await;
    w.silence(true);
    let e = dave
        .apps()
        .undo(&w.app, None, None, Some(&mut dave_pk))
        .await
        .unwrap_err();
    assert!(!e.to_string().contains("secret"), "{e}");
    assert_ne!(e.code(), Some("PRESENT_SECRETS_UNREACHABLE"), "{e}");
}

/// Where no majority of the app's group answers, an undo changes nothing and says to try again;
/// the same undo goes through once they answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_says_to_try_again_while_no_majority_answers() {
    let mut w = world(|_| {}).await;
    let leader = w.at;
    // The restore point is on the node the upgrade is asked of, which stays up.
    w.at = (leader + 1) % 3;
    let by = w.c.client(w.at);
    by.use_session(w.alice.session().await.unwrap()).await;
    let to = typed(json!({ "version": "0.2.0" }));
    let _up = (by.apps().upgrade(&w.app, to, Some(&mut w.pk)).await).unwrap();
    let group = w.group();
    // The leader is down, and the other two elect none.
    for url in &w.c.urls {
        calimero_node::testing::hold_raft(url, group, true);
    }
    w.c.stop(leader).await;
    calimero_node::testing::secrets_wait(&w.data(w.at), Duration::from_secs(1));
    for (without_state, code) in [
        (None, "NEWEST_STATE_NOT_KEPT"),
        (Some(true), "PRESENT_SECRETS_UNREACHABLE"),
    ] {
        let until = tokio::time::Instant::now() + LONG;
        let e = loop {
            let undo = (by.apps()).undo(&w.app, without_state, None, Some(&mut w.pk));
            let e = undo.await.unwrap_err();
            // The stopped node may have led the cluster's own groups too, which elect another first.
            if e.code() == Some(code) || tokio::time::Instant::now() > until {
                break e;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        };
        assert_eq!(e.code(), Some(code), "{e}");
        let why = e.to_string();
        assert!(
            why.contains("no leader") && why.contains("Try again"),
            "{why}"
        );
        assert_eq!(w.group(), group, "nothing was undone");
    }
    for url in &w.c.urls {
        calimero_node::testing::hold_raft(url, group, false);
    }
    // It answers once every replica is back, which the stopped one is not.
    let World { c, pk, app, at, .. } = &mut w;
    let node = &c.nodes[*at].as_ref().unwrap().node;
    let undone = || node.sys(|s| s.apps.records[&*app].group) != group;
    tokio::select! {
        done = by.apps().undo(app, None, None, Some(pk)) => assert!(done.unwrap().restored),
        () = crate::harness::poll::until(LONG, "the undo is made", undone) => {}
    }
}

/// A restore and an undo whose write was logged and then sent again, which the log refuses, go on
/// as the logged one, with the present secret values.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_and_an_undo_sent_again_after_they_were_logged_keep_the_present_secrets() {
    let mut w = world(|_| {}).await;
    w.node(w.at).send_next_upgrade_twice();
    let _restored = w.restore(json!({})).await.unwrap();
    w.holds("backed up", &NOW).await;
    assert_eq!(w.kept(), 0);

    w.upgraded().await;
    w.node(0).send_next_upgrade_twice();
    let undone = (w.alice.apps()).undo(&w.app, None, None, Some(&mut w.pk));
    let undone = undone.await.unwrap();
    assert!(undone.restored, "{undone:?}");
    assert_eq!(undone.groups[&w.app], Some(w.group()), "{undone:?}");
    w.holds("backed up", &SINCE_UPGRADE).await;
}

/// A restore logged with no values kept takes the backup's below the cluster version that brings
/// the choice.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_logged_with_nothing_kept_takes_the_backups_secrets_before_they_may_be_chosen() {
    let w = world(before_the_choice).await;
    calimero_node::testing::hold_no_secrets(&w.node(w.at).config.data_dir, true);
    let _restored = w.restore(json!({})).await.unwrap();
    w.holds("backed up", &BEFORE).await;
}

/// ... and from it on waits for one that chooses them.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_logged_with_nothing_kept_waits_once_the_backups_secrets_may_be_chosen() {
    let w = world(at_the_choice).await;
    let data = w.node(w.at).config.data_dir.clone();
    calimero_node::testing::hold_no_secrets(&data, true);
    let e = w.restore(json!({})).await.unwrap_err();
    assert_eq!(e.code(), Some("PRESENT_SECRETS_UNREACHABLE"), "{e}");
    let why = e.to_string();
    assert!(
        why.contains("the restore is logged") && !why.contains("nothing was restored"),
        "{why}"
    );
    assert!(w.restoring());
    calimero_node::testing::hold_no_secrets(&data, false);
    let chosen = json!({ "useBackupSecrets": true });
    let _restored = w.restore(chosen).await.unwrap();
    w.holds("backed up", &BEFORE).await;
}

/// An app upgraded and written to, where no node keeps values for an undo.
async fn with_nothing_kept(configure: impl Fn(&mut calimero_node::Config)) -> World {
    let mut w = world(configure).await;
    w.upgraded().await;
    for r in w.c.nodes.iter().flatten() {
        calimero_node::testing::hold_no_secrets(&r.node.config.data_dir, true);
    }
    w
}

/// An undo does as such a restore, on both sides of that version.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_logged_with_nothing_kept_takes_its_points_secrets_before_they_may_be_chosen() {
    let mut w = with_nothing_kept(before_the_choice).await;
    let undone = (w.alice.apps()).undo(&w.app, None, None, Some(&mut w.pk));
    assert!(undone.await.unwrap().restored);
    w.holds("later", &NOW).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_logged_with_nothing_kept_waits_once_its_points_secrets_may_be_chosen() {
    let mut w = with_nothing_kept(at_the_choice).await;
    let group = w.group();
    let node = Arc::clone(w.node(0));
    let record = || node.sys(|s| s.apps.records[&w.app].clone());
    let left_waiting = async {
        let logged = || record().group != group;
        crate::harness::poll::until(LONG, "the undo is logged", logged).await;
        // Longer than its seed takes where it holds the values.
        tokio::time::sleep(Duration::from_secs(3)).await;
    };
    tokio::select! {
        undone = w.alice.apps().undo(&w.app, None, None, Some(&mut w.pk)) => panic!("{undone:?}"),
        () = left_waiting => {}
    }
    assert!(record().restore.is_some(), "nothing seeded it");
}

/// The sweep drops old values no restore needs, keeps those one under way does, and drops nothing
/// while the app's record is not confirmed.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_sweep_keeps_what_a_restore_under_way_needs() {
    let mut w = world(|_| {}).await;
    let node = Arc::clone(w.node(w.at));
    let kept = |request: &str| {
        json!({ "before": w.group(), "replicas": [], "source": "another backup", "request": request, "at": 1,
            "secrets": { "present": {} } })
    };
    let row = |request| json!({ (w.app.clone()): [kept(request)] });
    #[allow(clippy::disallowed_methods, reason = "a test sets the row by hand")]
    let put = |row| node.engine.put_node_meta("restore-secrets", &row).unwrap();
    put(row("old"));
    node.sweep_kept_secrets(Duration::from_secs(u64::MAX / 2))
        .await;
    assert_eq!(w.kept(), 1, "too young");
    node.sweep_kept_secrets(Duration::ZERO).await;
    assert_eq!(w.kept(), 1, "one pass alone");
    node.sweep_kept_secrets(Duration::ZERO).await;
    assert_eq!(w.kept(), 0);

    calimero_node::testing::hold_seeds(&node.config.data_dir, true);
    let ops = w.ops().await;
    let (path, body) = (
        format!("ops/apps/{}/restore", w.app),
        json!({ "backup": w.backup }),
    );
    let sent = tokio::spawn(async move { common::ops_signed(&ops, &path, body).await });
    let reached = || calimero_node::testing::seeds_reached(&node.config.data_dir) > 0;
    crate::harness::poll::until(LONG, "the restore is at its seed", reached).await;
    for _ in 0..2 {
        node.sweep_kept_secrets(Duration::ZERO).await;
        assert_eq!(w.kept(), 1, "needed");
    }
    let all = node.engine.get_node_meta::<Value>("restore-secrets");
    let mut all = all.unwrap().unwrap();
    let of_app = all[&w.app].as_array_mut().unwrap();
    of_app.push(kept("another request"));
    put(all);
    calimero_node::testing::hold_seeds(&node.config.data_dir, false);
    let _restored = sent.await.unwrap().unwrap();
    w.holds("backed up", &NOW).await;
    assert_eq!(w.kept(), 1, "the end of a restore drops only its own");

    put(row("cut off"));
    for i in (0..3).filter(|i| *i != w.at) {
        w.c.stop(i).await;
    }
    for _ in 0..2 {
        node.sweep_kept_secrets(Duration::ZERO).await;
        assert_eq!(w.kept(), 1, "nobody confirms the app's record");
    }
}

/// A restore whose answer was lost keeps its values until it is taken up again.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_whose_answer_was_lost_ends_with_the_present_secrets() {
    let resume = |config: &mut calimero_node::Config| {
        calimero_node::testing::restore_resume_after(&config.data_dir, Duration::from_secs(1));
    };
    let w = world(resume).await;
    w.node(w.at).lose_next_upgrade_answer();
    let e = w.restore(json!({})).await.unwrap_err();
    assert!(e.is_unavailable(), "{e}");
    crate::harness::poll::until(LONG, "the restore ended", || !w.restoring()).await;
    w.holds("backed up", &NOW).await;
    crate::harness::poll::until(LONG, "the kept values are dropped", || w.kept() == 0).await;
}

/// Two tries to seed one group take turns, and the second ends what the first filled.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_group_seeded_twice_at_once_is_filled_once() {
    let w = world(|_| {}).await;
    let node = Arc::clone(w.node(w.at));
    let data = node.config.data_dir.clone();
    calimero_node::testing::hold_seeds(&data, true);
    calimero_node::testing::cut_next_seed_end(&data);
    let ops = w.ops().await;
    let path = format!("ops/apps/{}/restore", w.app);
    let body = json!({ "backup": w.backup });
    let first = tokio::spawn(async move { common::ops_signed(&ops, &path, body).await });
    let reached = || calimero_node::testing::seeds_reached(&data);
    crate::harness::poll::until(LONG, "the first is at its seed", || reached() == 1).await;
    let (app, backup, group) = (w.app.clone(), w.backup.clone(), w.group());
    let second = tokio::spawn(async move { node.seed_again(&app, group, &backup).await });
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(reached(), 1, "the second waits for its turn");
    calimero_node::testing::hold_seeds(&data, false);
    let first = first.await.unwrap().unwrap_err();
    assert!(first.is_unavailable(), "cut before its end: {first}");
    let _ended = second.await.unwrap().unwrap();
    assert!(!w.restoring());
    assert_eq!(reached(), 1, "the second filled nothing");
    w.holds("backed up", &NOW).await;
}

/// A try that finds the group filled ends the restore only on a confirmed record of the app.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_filled_group_is_ended_only_on_a_confirmed_record() {
    let w = world(|_| {}).await;
    let node = w.node(w.at);
    calimero_node::testing::cut_next_seed_end(&node.config.data_dir);
    let cut = w.restore(json!({})).await.unwrap_err();
    assert!(cut.is_unavailable(), "{cut}");
    let applied = || node.hosted(&w.app).unwrap().status().applied;
    let before = applied();
    node.lag_next_standing();
    let again = || node.seed_again(&w.app, w.group(), &w.backup);
    let e = again().await.unwrap_err();
    assert_eq!(e.status, 503, "{e:?}");
    assert!(w.restoring());
    assert_eq!(applied(), before, "nothing was logged");
    let _ended = again().await.unwrap();
    w.holds("backed up", &NOW).await;
}

/// An undo whose restore another try ended before this one had it seeded is answered as restored.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_that_another_try_ended_is_answered_as_restored() {
    let mut w = world(|config| {
        calimero_node::testing::restore_resume_after(&config.data_dir, Duration::from_secs(1));
    })
    .await;
    w.upgraded().await;
    let (group, node) = (w.group(), Arc::clone(w.node(0)));
    let data = &node.config.data_dir;
    calimero_node::testing::hold_undos(data, Some(calimero_node::testing::UndoStep::Seed));
    let ended = async {
        let ended = || {
            node.sys(|s| {
                let app = &s.apps.records[&w.app];
                app.group != group && app.restore.is_none()
            })
        };
        crate::harness::poll::until(LONG, "another try ended the undo", ended).await;
        calimero_node::testing::hold_undos(data, None);
    };
    let undo = (w.alice.apps()).undo(&w.app, None, None, Some(&mut w.pk));
    let (undone, ()) = tokio::join!(undo, ended);
    let undone = undone.unwrap();
    assert!(undone.restored, "{undone:?}");
    w.holds("later", &SINCE_UPGRADE).await;
}

/// A try to seed a group whose restore has ended leaves what was written since, also where the
/// app has one replica, whose state a fill may replace.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_group_seeded_again_after_its_restore_keeps_later_writes() {
    let w = world_of(1, |_| {}).await;
    let node = w.node(w.at);
    let _restored = w.restore(json!({})).await.unwrap();
    w.write("since").await;
    let applied = || node.hosted(&w.app).unwrap().status().applied;
    let before = applied();
    let _again = node.seed_again(&w.app, w.group(), &w.backup).await.unwrap();
    let key = json!({ "key": "k" });
    let holds = strong_view(&w.alice, &w.app, "get", key).await;
    assert_eq!(holds, json!("since"));
    assert_eq!(applied(), before, "nothing was logged");
}

/// A restore from a recovery file keeps the present secret values as one from a backup does.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_from_a_recovery_file_keeps_the_present_secrets() {
    let mut w = world(|config| {
        config.governance.app_upgrades = calimero_node::system::Authority::Operator;
    })
    .await;
    let (secret, public) = disk::new_keypair();
    let public = hex::encode(public);
    let ops = w.ops().await;
    let set = ops.ops();
    let set = set.set_backup_key(&public, Some(&common::operator_sign));
    let _set = set.await.unwrap();
    let node = Arc::clone(w.node(w.at));
    let operator = calimero_node::system::BackupHolder::Operator;
    let at = disk::holder_dir(node.config.recovery_dir.as_ref().unwrap(), &operator);
    let prefix = format!("app-{}.", w.app);
    let file = crate::harness::poll::eventually(LONG, "the app's recovery file", || async {
        let _pass = node.write_recovery().await.unwrap();
        let files = disk::files_of(&at, &prefix).unwrap_or_default();
        files.into_iter().next_back().ok_or("none yet")
    });
    let file = file.await;
    w.write("after the file").await;
    w.set("REPLACED", "newest").await;

    let key = disk::open_key(&disk::read(&file).unwrap().header, &secret).unwrap();
    let name = file.file_name().unwrap().to_string_lossy();
    let recovery = json!({ "file": name, "key": hex::encode(*key) });
    let restored = ops.ops();
    let sign: &calimero_client::OperatorSigner<'_> = &common::operator_sign;
    let restored = restored.restore(&w.app, typed(json!({ "recovery": recovery })), Some(sign));
    let _restored = restored.await.unwrap();
    let present = [("ADDED", "added"), ("KEPT", "kept"), ("REPLACED", "newest")];
    w.holds("later", &present).await;
    assert_eq!(w.kept(), 0);
}

/// The passkey's statement and the field agree on whose secret values an undo uses, both ways.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_whose_passkey_signed_other_secrets_is_refused() {
    let mut w = world(|_| {}).await;
    w.upgraded().await;
    let group = w.group();
    for (field, signed) in [(true, false), (false, true)] {
        let alice = &w.alice;
        let send = |body: Value| {
            let request = Request::new(Method::POST, format!("apps/{}/undo", w.app)).json(body);
            async move { alice.transport().json(request).await.unwrap_err() }
        };
        let asked = send(json!({ "useBackupSecrets": signed })).await;
        assert_eq!(asked.code(), Some("CONFIRM_REQUIRED"), "{asked}");
        let details = asked.details().unwrap();
        let challenge = details["challenge"].as_str().unwrap();
        let assertion =
            w.pk.get(&calimero_identity::from_b64url(challenge).unwrap());
        let confirm = json!({ "challengeId": details["challengeId"], "assertion": assertion });
        let e = send(json!({ "useBackupSecrets": field, "confirm": confirm })).await;
        assert_ne!(e.code(), Some("PRESENT_SECRETS_UNREACHABLE"), "{e}");
        assert_eq!(w.group(), group, "{field}: nothing was undone: {e}");
    }
    assert_eq!((0..3).map(|i| w.kept_on(i)).sum::<usize>(), 0);
}

/// An undo of a unit, whose two apps two nodes seed: refused as one of them cannot keep the
/// present values, it leaves none on the other, and once it can, both apps keep theirs.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undone_units_apps_keep_their_present_secrets() {
    let c = Cluster::start(3).await;
    let (alice, pk) = signed_up(&c, 0, "alice").await;
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[24; 32]);
    let org = alice.orgs().create("alice org", None, None).await.unwrap();
    let org = org.org_id;
    let (kv, notes) = ("com.calimero.secret-kv", "com.calimero.secret-notes");
    let uses = |v: &str| json!({ "kv": { "package": kv, "range": "^0.1", "version": v } });
    let sends = ["https://kept.outbound.test/v1/"];
    let secrets = [("KEPT", "kept.outbound.test")];
    for (package, version, uses) in [
        (kv, "0.1.0", Value::Null),
        (kv, "0.1.1", Value::Null),
        (notes, "0.1.0", uses("0.1.0")),
        (notes, "0.2.0", uses("0.1.1")),
    ] {
        let wasm = variant(&kv_wasm(), &format!("{package}{version}"));
        let mpk = mpk_full(
            package,
            version,
            &wasm,
            &publisher,
            &sends,
            Some(&secrets),
            uses,
        );
        let _ok = alice.packages().upload(mpk, Some(&org)).await.unwrap();
    }
    let made = json!({ "name": "notes", "package": notes, "version": "0.1.0", "org": org });
    let made = wire(alice.apps().create(typed(made)).await.unwrap());
    let id = |v: &Value| v.as_str().unwrap().to_owned();
    let (notes, kv) = (id(&made["appId"]), id(&made["links"]["kv"]));
    let mut w = World {
        c,
        alice,
        pk,
        app: kv.clone(),
        at: 0,
        backup: String::new(),
    };
    for app in [&notes, &kv] {
        w.app.clone_from(app);
        w.set("KEPT", "before").await;
        w.write("before").await;
    }

    // Node 0, which runs the upgrade, has no snapshot of the member in time: another node does.
    let node = Arc::clone(w.node(0));
    let data = node.config.data_dir.clone();
    let group = w.group();
    calimero_log::testing::hold_build(&data, group, calimero_log::testing::BuildPoint::Read);
    calimero_node::testing::restore_point_wait(&data, Duration::from_secs(2));
    let run = (w.alice.apps()).upgrade_unit(&notes, "0.2.0", None, Some(&mut w.pk));
    let run = run.await.unwrap().run_id;
    let status = finished_run(&w.alice, &org, &run).await;
    calimero_log::testing::release_build(&data, group);
    let seed = |app: &str| {
        let point = node.sys(|s| s.apps.records[app].restore_point.clone());
        usize::try_from(point.unwrap().file.unwrap().node).unwrap() - 1
    };
    let (of_notes, of_kv) = (seed(&notes), seed(&kv));
    assert_ne!(of_notes, of_kv, "{status}");
    for app in [&notes, &kv] {
        w.app.clone_from(app);
        w.set("KEPT", "since").await;
    }

    let silent = w.node(of_kv).config.data_dir.clone();
    calimero_node::testing::silence_secrets(&silent, true);
    let undo = (w.alice.apps()).undo(&notes, None, None, Some(&mut w.pk));
    let e = undo.await.unwrap_err();
    assert_eq!(e.code(), Some("PRESENT_SECRETS_UNREACHABLE"), "{e}");
    assert_eq!(w.group(), group, "nothing was undone");
    assert_eq!((0..3).map(|i| w.kept_on(i)).sum::<usize>(), 0);
    calimero_node::testing::silence_secrets(&silent, false);
    let undone = (w.alice.apps()).undo(&notes, None, None, Some(&mut w.pk));
    assert!(undone.await.unwrap().restored);
    for app in [&notes, &kv] {
        w.app.clone_from(app);
        w.holds("before", &[("KEPT", "since")]).await;
    }
}

/// A secret changed after a restore or an undo read the values and before it is logged keeps the
/// change.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_secret_changed_before_a_restore_is_logged_keeps_the_change() {
    let mut w = world(|_| {}).await;
    let data = w.data(w.at);
    hold_undos(&data, Some(UndoStep::Write));
    let restore = w.restore_begun(json!({})).await;
    w.read_once(w.at).await;
    w.set("REPLACED", "newest").await;
    hold_undos(&data, None);
    let restored = restore.await.unwrap().unwrap();
    assert_eq!(restored.get("secretsAsOf"), None, "{restored}");
    let expected = [("ADDED", "added"), ("KEPT", "kept"), ("REPLACED", "newest")];
    w.holds("backed up", &expected).await;

    w.upgraded().await;
    let data = w.data(0);
    hold_undos(&data, Some(UndoStep::Write));
    let undo = w.undo_begun().await;
    w.read_once(0).await;
    w.set("REPLACED", "newest").await;
    hold_undos(&data, None);
    let undone = undo.await.unwrap().unwrap();
    assert_eq!(undone["restored"], true, "{undone}");
    assert_eq!(undone.get("secretsAsOf"), None, "{undone}");
    let expected = [("KEPT", "kept"), ("REPLACED", "newest")];
    w.holds("backed up", &expected).await;
    assert_eq!(w.record().await.get("secretsAsOf"), None);
}

/// Where the group an app left does not confirm its secret values again, a restore and an undo go
/// on with those read before, and the answer and the app's record say as of when: the first such
/// time stays over later ones, until the backup's values take their place.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_says_as_of_when_its_secrets_are_where_they_are_not_read_again() {
    let mut w = world(|_| {}).await;
    let begun = calimero_node::types::now_secs();
    let data = w.data(w.at);
    hold_undos(&data, Some(UndoStep::Write));
    let restore = w.restore_begun(json!({})).await;
    w.read_once(w.at).await;
    w.silence(true);
    hold_undos(&data, None);
    let restored = restore.await.unwrap().unwrap();
    let as_of = restored["secretsAsOf"].as_u64().unwrap();
    assert!((begun..begun + 20).contains(&as_of), "{restored}");
    assert_eq!(w.record().await["secretsAsOf"], as_of);
    w.silence(false);
    w.holds("backed up", &NOW).await;

    w.upgraded().await;
    past(as_of).await;
    let data = w.data(0);
    hold_undos(&data, Some(UndoStep::Write));
    let undo = w.undo_begun().await;
    w.read_once(0).await;
    w.silence(true);
    hold_undos(&data, None);
    let undone = undo.await.unwrap().unwrap();
    assert_eq!(undone["secretsAsOf"][&w.app], as_of, "{undone}");
    let record = w.record().await;
    assert_eq!(record["secretsAsOf"], as_of);
    assert_eq!(record["lastUpgrade"].get("useBackupSecrets"), None);
    w.silence(false);
    w.holds("backed up", &SINCE_UPGRADE).await;

    let path = format!("ops/apps/{}/restore", w.app);
    let body = json!({ "backup": w.backup, "useBackupSecrets": true });
    let restored = common::egress::restore_undone(&w.ops().await, &path, body).await;
    assert_eq!(restored.unwrap().get("secretsAsOf"), None);
    assert_eq!(w.record().await.get("secretsAsOf"), None);
}

/// Below the cluster version that brings the record's field, a restore's answer says it alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restores_answer_says_as_of_when_its_secrets_are_below_the_cluster_version() {
    let w = world(before_the_choice).await;
    let data = w.data(w.at);
    hold_undos(&data, Some(UndoStep::Write));
    let restore = w.restore_begun(json!({})).await;
    w.read_once(w.at).await;
    w.silence(true);
    hold_undos(&data, None);
    let restored = restore.await.unwrap().unwrap();
    assert!(restored["secretsAsOf"].is_u64(), "{restored}");
    assert_eq!(w.record().await.get("secretsAsOf"), None);
    w.silence(false);
    w.holds("backed up", &NOW).await;
}

/// A restore whose app was restored between its read and its entry is refused, and leaves a secret
/// changed since.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_logged_after_another_one_is_refused() {
    let mut w = world(|_| {}).await;
    let (first, backup) = (w.at, w.backup.clone());
    w.at = (first + 1) % 3;
    w.backup = backed_up(&w.c, w.at, &w.app).await;
    let data = w.data(w.at);
    hold_undos(&data, Some(UndoStep::Write));
    let late = w.restore_begun(json!({})).await;
    w.read_once(w.at).await;
    (w.at, w.backup) = (first, backup);
    let _restored = w.restore(json!({})).await.unwrap();
    w.set("REPLACED", "newest").await;
    let group = w.group();
    hold_undos(&data, None);
    let e = late.await.unwrap().unwrap_err();
    assert_eq!(e.code(), Some("APP_GROUP_CHANGED"), "{e}");
    assert_eq!(w.group(), group, "nothing was restored");
    let expected = [("ADDED", "added"), ("KEPT", "kept"), ("REPLACED", "newest")];
    w.holds("backed up", &expected).await;
    w.write("since").await;
    w.holds("since", &expected).await;
}

/// ... and so is an undo beside one logged since its read, which ends with the secrets of now.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_logged_after_another_one_is_refused() {
    let mut w = world(|_| {}).await;
    w.upgraded().await;
    let (data, other) = (w.data(0), w.data(1));
    hold_undos(&data, Some(UndoStep::Write));
    let late = w.undo_begun().await;
    w.read_once(0).await;
    w.set("REPLACED", "newest").await;
    hold_undos(&other, Some(UndoStep::Seed));
    let first = w.undo_begun_on(1).await;
    w.read_once(1).await;
    let group = w.group();
    // One of the same second by the same account is taken for the late one itself.
    past(calimero_node::types::now_secs()).await;
    hold_undos(&data, None);
    let e = late.await.unwrap().unwrap_err();
    assert_eq!(e.code(), Some("APP_GROUP_CHANGED"), "{e}");
    hold_undos(&other, None);
    let first = first.await.unwrap().unwrap();
    assert_eq!(first["restored"], true, "{first}");
    assert_eq!(w.group(), group, "the first undo's");
    let expected = [("KEPT", "kept"), ("REPLACED", "newest")];
    w.holds("later", &expected).await;
}

/// A change of a secret that a restore of the app overtook is not answered as made.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_secret_changed_as_its_app_is_restored_is_not_answered_as_made() {
    let mut w = world(|_| {}).await;
    let leader = w.data(w.at);
    calimero_node::testing::hold_secret_changes(&leader, true);
    let (alice, app, mut pk) = (w.c.client(0), w.app.clone(), w.pk.clone());
    alice.use_session(w.alice.session().await.unwrap()).await;
    let change = tokio::spawn(async move {
        let set = alice
            .apps()
            .secret_set(&app, "REPLACED", "newest", Some(&mut pk));
        set.await.map(wire)
    });
    let waits = || calimero_node::testing::secret_change_waits(&leader);
    crate::harness::poll::until(LONG, "the change is committed", waits).await;
    let _restored = w.restore(json!({})).await.unwrap();
    calimero_node::testing::hold_secret_changes(&leader, false);
    let e = change.await.unwrap().unwrap_err();
    assert!(e.to_string().contains("make it again"), "{e}");
    let _counted = w.pk.get(b"the copy signed one");
    w.set("REPLACED", "again").await;
    let expected = [("ADDED", "added"), ("KEPT", "kept"), ("REPLACED", "again")];
    w.holds("backed up", &expected).await;
}

/// While the group a restored app left waits for the seed it runs no timer, takes no entry, is not
/// backed up and ends its event streams; it goes after 10 seconds at most.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_group_waiting_for_a_seed_does_nothing_else() {
    let w = world(|_| {}).await;
    let (data, old) = (w.data(w.at), w.group());
    let mut streams = Vec::new();
    for i in 0..3 {
        let client = w.c.client(i);
        client.use_session(w.alice.session().await.unwrap()).await;
        streams.push(Box::pin(client.events(&w.app, 0).await.unwrap()));
    }
    calimero_node::testing::hold_seeds(&data, true);
    let restore = w.restore_begun(json!({})).await;
    w.at_its_seed(1).await;
    let begun = std::time::Instant::now();
    let all_wait = || w.left() == [Some(old); 3];
    crate::harness::poll::until(LONG, "the group waits on every node", all_wait).await;
    let ended = async {
        for stream in &mut streams {
            while stream.next().await.is_some() {}
        }
    };
    let ended = tokio::time::timeout(Duration::from_secs(3), ended).await;
    assert!(ended.is_ok(), "an event stream goes on");

    let groups: Vec<_> = (0..3)
        .map(|i| w.node(i).left_group(&w.app).unwrap())
        .collect();
    let applied = || {
        groups
            .iter()
            .map(|g| g.status().applied)
            .collect::<Vec<_>>()
    };
    let files = || {
        let dir = (w.node(w.at).config.backup_dir.clone())
            .unwrap()
            .join(&w.app);
        std::fs::read_dir(dir).unwrap().count()
    };
    let before = (applied(), files());
    w.c.advance_all(HOUR); // the app's timer is due
    let _report = w.node(w.at).backup_everything().await.unwrap();
    for g in &groups {
        let _refused = an_entry(g, 1_000).await.unwrap_err();
    }
    assert_eq!((applied(), files()), before);
    assert_eq!(w.left(), [Some(old); 3]);
    drop(groups);

    let gone = || w.left() == [None; 3];
    crate::harness::poll::until(LONG, "the group goes", gone).await;
    let took = begun.elapsed();
    assert!((8..13).contains(&took.as_secs()), "{took:?}");
    assert!(w.restoring(), "its seed is held");
    calimero_node::testing::hold_seeds(&data, false);
    let _restored = restore.await.unwrap().unwrap();
    w.holds("backed up", &NOW).await;
}

/// Writes an entry that changes nothing to `g`, waiting `ms` for it.
async fn an_entry(g: &Group<AppMachine>, ms: u64) -> Result<u64, WriteError> {
    let soon = tokio::time::Instant::now() + Duration::from_millis(ms);
    let written = g.write(encode_entry(&ComponentCmd::Barrier), soon).await;
    written.map(|(index, _)| index)
}

/// Until the group `old` waits on each node of `on`.
async fn waits_on(w: &World, on: &[usize], old: u64) {
    let all = || on.iter().all(|i| w.left()[*i] == Some(old));
    crate::harness::poll::until(LONG, "the group waits", all).await;
}

/// The group a restored app left goes on confirming reads for its seed once its leader's lease ran
/// out.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_group_waiting_for_a_seed_confirms_after_its_leaders_lease() {
    let w = world(|_| {}).await;
    let (data, old) = (w.data(w.at), w.group());
    calimero_node::testing::hold_seeds(&data, true);
    let restore = w.restore_begun(json!({})).await;
    w.at_its_seed(1).await;
    waits_on(&w, &[0, 1, 2], old).await;
    tokio::time::sleep(Duration::from_secs(4)).await; // longer than a lease
    confirms(&w, &[0, 1, 2]).await;
    calimero_node::testing::hold_seeds(&data, false);
    let _restored = restore.await.unwrap().unwrap();
    w.holds("backed up", &NOW).await;
}

/// The leader among `on` of the group the app left confirms a read; its log's last index.
async fn confirms(w: &World, on: &[usize]) -> u64 {
    let leader = || {
        let groups = on.iter().filter_map(|i| w.node(*i).left_group(&w.app));
        groups.into_iter().find(|g| g.status().is_leader)
    };
    let leader = crate::harness::poll::found(LONG, "the group is led", leader).await;
    let read = leader.read_strong(|_, applied| applied);
    let read = tokio::time::timeout(Duration::from_secs(3), read).await;
    assert!(matches!(read, Ok(Ok(_))), "{read:?}");
    let last = leader.status().last_log.unwrap();
    let e = an_entry(&leader, 1_000).await.unwrap_err();
    assert!(
        matches!(e, WriteError::NotLeader { leader: None }),
        "it proposes nothing: {e}"
    );
    assert_eq!(leader.status().last_log, Some(last));
    last
}

/// The group a restored app left elects another leader where its own is gone, whose blank entry is
/// all it takes. The node that was gone does not take part in it again.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_group_waiting_for_a_seed_elects_and_takes_no_entry() {
    let mut w = world(|_| {}).await;
    let (leader, old) = (w.at, w.group());
    w.at = (leader + 1) % 3;
    w.backup = backed_up(&w.c, w.at, &w.app).await;
    let data = w.data(w.at);
    calimero_node::testing::hold_seeds(&data, true);
    let restore = w.restore_begun(json!({})).await;
    w.at_its_seed(1).await;
    waits_on(&w, &[0, 1, 2], old).await;
    let others = [w.at, (leader + 2) % 3];
    let last = |i: usize| w.node(i).left_group(&w.app).unwrap().status().last_log;
    let before = last(w.at).unwrap();
    w.c.stop(leader).await;
    assert_eq!(confirms(&w, &others).await, before + 1, "its blank alone");

    w.c.restart(leader, |_| {}).await;
    let e = w.asks(w.at, leader, old, a_vote).await.unwrap_err();
    assert!(e.contains("no such group"), "{e}");
    assert_eq!(w.left()[leader], None);
    calimero_node::testing::hold_seeds(&data, false);
    let _restored = restore.await.unwrap().unwrap();
    w.holds("later", &NOW).await;
}

/// A node that stops asks no voter to lead the group a restored app left: it uses up none of the
/// time for the groups in use, and the voters elect its leader.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_stopping_node_does_not_hand_on_a_group_waiting_for_a_seed() {
    let mut w = world(|_| {}).await;
    let (leader, old) = (w.at, w.group());
    w.at = (leader + 1) % 3;
    w.backup = backed_up(&w.c, w.at, &w.app).await;
    let data = w.data(w.at);
    calimero_node::testing::hold_seeds(&data, true);
    let restore = w.restore_begun(json!({})).await;
    w.at_its_seed(1).await;
    waits_on(&w, &[0, 1, 2], old).await;
    let others = [w.at, (leader + 2) % 3];
    // A voter asked to lead it would be waited for: they hear nothing of it.
    let silence = |w: &World, silent: bool| {
        for i in others {
            let group = w.node(i).left_group(&w.app).unwrap();
            group.raft().runtime_config().elect(!silent);
            calimero_node::testing::silence_raft(&w.node(i).config.public_url, old, silent);
        }
    };
    silence(&w, true);
    let led = w.node(leader).left_group(&w.app).unwrap();
    assert!(led.status().is_leader);
    drop(led);
    let url = w.node(leader).config.public_url.clone();
    w.c.stop(leader).await;
    let took = calimero_node::testing::hand_over_took(&url).unwrap_or_default();
    // Voters that hear nothing take up the 2 s that the groups beside the system's have.
    assert!(took < Duration::from_millis(1_800), "{took:?}");

    silence(&w, false);
    let _last = confirms(&w, &others).await;
    w.c.restart(leader, |_| {}).await;
    calimero_node::testing::hold_seeds(&data, false);
    let _restored = restore.await.unwrap().unwrap();
    w.holds("later", &NOW).await;
}

/// A seed that stops while it reads the secret values of the group left once more does not wait for
/// them and ends nothing. Once it runs again it reads them again, a change since the first read
/// included.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_stopping_seed_reads_the_group_left_again_once_it_runs() {
    let (mut w, changed) = seed_stopped_at_its_second_read().await;
    w.c.restart(w.at, |_| {}).await;
    let ended = || !w.restoring();
    crate::harness::poll::until(LONG, "the restore ends", ended).await;
    let in_time = changed.elapsed() < Duration::from_secs(10); // the group left waited all along
    let unsure = w.record().await.get("secretsAsOf").is_some();
    assert!(!(in_time && unsure), "the group left was there to ask");
    let value = if unsure { "new" } else { "newest" };
    let expected = [("ADDED", "added"), ("KEPT", "kept"), ("REPLACED", value)];
    w.holds("later", &expected).await;
}

/// Where the group left does not answer a seed that runs again, the values are those of the first
/// read, and the app's record says as of when.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_seed_that_runs_again_says_as_of_when_its_values_are() {
    let begun = calimero_node::types::now_secs();
    let (mut w, _changed) = seed_stopped_at_its_second_read().await;
    let stopped = calimero_node::types::now_secs();
    let all = [0, 1, 2].map(|i| w.c.configs[i].data_dir.clone());
    for data in &all {
        calimero_node::testing::silence_secrets(data, true);
    }
    w.c.restart(w.at, |_| {}).await;
    let ended = || !w.restoring();
    crate::harness::poll::until(LONG, "the restore ends", ended).await;
    let as_of = w.record().await["secretsAsOf"].as_u64().unwrap();
    assert!((begun..=stopped).contains(&as_of), "{as_of}");
    w.holds("later", &NOW).await;
}

/// A [`world`] whose restore's seed, `at`, stopped while it read the group left once more, and
/// since when that group has a change that the first read did not see.
async fn seed_stopped_at_its_second_read() -> (World, tokio::time::Instant) {
    let mut w = world(|_| {}).await;
    let (leader, old) = (w.at, w.group());
    w.at = (leader + 1) % 3; // the group left keeps its leader
    w.backup = backed_up(&w.c, w.at, &w.app).await;
    let (seed, other) = (w.at, leader);
    let all = [0, 1, 2].map(|i| w.data(i));
    hold_undos(&all[seed], Some(UndoStep::Write));
    let restore = w.restore_begun(json!({})).await;
    w.read_once(seed).await;
    w.set("REPLACED", "newest").await;
    let changed = tokio::time::Instant::now();
    for data in &all {
        calimero_node::testing::hold_left_secrets(data, true);
    }
    hold_undos(&all[seed], None);
    let asked = || calimero_node::testing::left_secrets_wait(&all[seed]);
    crate::harness::poll::until(LONG, "the group left is asked", asked).await;
    waits_on(&w, &[other], old).await;

    // It could be filled from here on.
    let leads = || {
        let new = w.node(seed).hosted_even_empty(&w.app);
        new.is_some_and(|g| g.id() != old && g.status().is_leader)
    };
    crate::harness::poll::until(LONG, "the seed leads the new group", leads).await;
    waits_on(&w, &[seed], old).await;

    let began = tokio::time::Instant::now();
    w.c.stop(seed).await;
    let took = began.elapsed();
    let reached = calimero_node::testing::seeds_reached(&all[seed]);
    assert_eq!(reached, 0, "the restore went on to fill the new group");
    // A stop that waits for the read lasts 12 s, one that does not a few milliseconds.
    assert!(took < Duration::from_secs(9), "{took:?}");
    let _cut = restore.await.unwrap().unwrap_err();
    let still = w
        .node(other)
        .sys(|s| s.apps.records[&w.app].restore.is_some());
    assert!(still, "the restore ended without its secrets");
    let waits = w.node(other).left_group(&w.app).map(|g| g.id());
    if changed.elapsed() < Duration::from_secs(10) {
        assert_eq!(waits, Some(old), "the stop let it go");
    }
    for data in &all {
        calimero_node::testing::hold_left_secrets(data, false);
    }
    calimero_node::testing::restore_resume_after(&all[seed], Duration::from_millis(500));
    (w, changed)
}

fn stores(w: &World, i: usize, group: u64) -> bool {
    let stored = w.node(i).engine.stored_groups().unwrap();
    stored.contains(&group)
}

/// Until node `i` holds neither data nor a note of `group`.
async fn gone_from(w: &World, i: usize, group: u64) {
    let gone = || !stores(w, i, group) && w.node(i).noted_groups().is_empty();
    crate::harness::poll::until(LONG, "the group left is gone", gone).await;
}

/// A node that stopped while the group a restored app left waited deletes it once it runs again,
/// also while the restore is still under way, which ends all the same. A note whose group is gone
/// already goes too.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_that_runs_again_deletes_the_group_an_app_left() {
    let (mut w, _changed) = seed_stopped_at_its_second_read().await;
    let old = w.node((w.at + 2) % 3).left_group(&w.app).unwrap().id();
    let data = w.c.configs[w.at].data_dir.clone();
    calimero_node::testing::hold_seeds(&data, true);
    w.c.restart(w.at, |_| {}).await;
    gone_from(&w, w.at, old).await;
    assert!(w.restoring());

    w.node(w.at).note_left_group(old, &w.app);
    gone_from(&w, w.at, old).await;
    calimero_node::testing::hold_seeds(&data, false);
    let ended = || !w.restoring();
    crate::harness::poll::until(LONG, "the restore ends", ended).await;
    let unsure = w.record().await.get("secretsAsOf").is_some();
    let value = if unsure { "new" } else { "newest" };
    let expected = [("ADDED", "added"), ("KEPT", "kept"), ("REPLACED", value)];
    w.holds("later", &expected).await;
}

/// A node that stops before the data of a deleted app's group is gone deletes it once it runs again,
/// and keeps a stored group that it did not note.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_that_runs_again_deletes_the_group_of_a_deleted_app() {
    let mut w = world(|_| {}).await;
    let (old, stops, goes_on) = (w.group(), (w.at + 1) % 3, (w.at + 2) % 3);
    w.node(stops).stop_move_at(Some("removing"), false);
    let _deleted = w.alice.apps().delete(&w.app).await.unwrap();
    let held = || w.node(stops).move_held_at() == Some("removing");
    crate::harness::poll::until(LONG, "its data is about to go", held).await;
    assert_eq!(w.node(stops).noted_groups(), [old]);
    let not_noted = old + 100;
    let machine = AppMachine::new(w.app.clone());
    let started = w.node(stops).engine.start_group(not_noted, machine).await;
    let alone = &w.node(stops).config;
    let alone = BTreeMap::from([(alone.node_id, alone.public_url.clone())]);
    started.unwrap().initialize(alone).await.unwrap();
    assert!(stores(&w, stops, not_noted));
    gone_from(&w, goes_on, old).await;
    w.c.stop(stops).await;
    w.c.restart(stops, |_| {}).await;
    gone_from(&w, stops, old).await;
    // Another pass over the notes, which ends the one before.
    w.node(stops).note_left_group(old, &w.app);
    gone_from(&w, stops, old).await;
    assert!(stores(&w, stops, not_noted));
}

/// A note whose app's organization does not answer keeps no group from its start, and is asked about
/// for `read_wait` at most.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_note_without_an_answer_holds_up_no_start() {
    let mut w = world(|_| {}).await;
    let (at, unused) = (w.at, w.group() + 1);
    let org = w.node(at).sys(|s| s.apps.records[&w.app].org.clone());
    let tenant = w.node(at).sys(|s| s.tenant_groups[&org]);
    w.node(at).hold_confirmed(true);
    let answer = w.node(at).group_out_of_use(unused, &w.app);
    let answer = tokio::time::timeout(LONG, answer).await;
    w.node(at).hold_confirmed(false);
    assert_eq!(answer, Ok(None));

    let urls: Vec<_> = (w.c.configs.iter()).map(|c| c.public_url.clone()).collect();
    for url in &urls {
        calimero_node::testing::silence_raft(url, tenant, true);
    }
    tokio::time::sleep(Duration::from_secs(1)).await; // longer than a lease
    w.node(at).note_left_group(unused, &w.app);
    let began = tokio::time::Instant::now();
    w.c.restart(at, |c| c.read_wait = Duration::from_secs(20))
        .await;
    let hosts = || w.node(at).hosts_tenant(&org);
    crate::harness::poll::until(LONG, "the organization's group runs", hosts).await;
    let took = began.elapsed();
    assert_eq!(w.node(at).noted_groups(), [unused]);
    assert!(took < Duration::from_secs(15), "{took:?}");
    for url in &urls {
        calimero_node::testing::silence_raft(url, tenant, false);
    }
}

/// An undo whose seed stops at its second read ends once that runs again, and says as of when its
/// values are where the group left was not there to ask. That group goes from the seed.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_whose_seed_stops_ends_once_it_runs_again() {
    let mut w = world(|_| {}).await;
    w.upgraded().await;
    let (old, all) = (w.group(), [0, 1, 2].map(|i| w.data(i)));
    let point = (w.node(0)).sys(|s| s.apps.records[&w.app].restore_point.clone());
    let seed = usize::try_from(point.unwrap().file.unwrap().node).unwrap() - 1;
    let asks = (seed + 1) % 3;
    hold_undos(&all[asks], Some(UndoStep::Write));
    let undo = w.undo_begun_on(asks).await;
    w.read_once(asks).await;
    w.set("REPLACED", "newest").await;
    for data in &all {
        calimero_node::testing::hold_left_secrets(data, true);
    }
    hold_undos(&all[asks], None);
    let asked = || calimero_node::testing::left_secrets_wait(&all[seed]);
    crate::harness::poll::until(LONG, "the group left is asked", asked).await;
    waits_on(&w, &[seed], old).await;
    w.c.stop(seed).await;
    for data in &all {
        calimero_node::testing::hold_left_secrets(data, false);
    }
    calimero_node::testing::restore_resume_after(&all[seed], Duration::from_millis(500));
    w.c.restart(seed, |_| {}).await;
    let undone = undo.await.unwrap().unwrap();
    let as_of = w.record().await["secretsAsOf"].as_u64();
    assert_eq!(undone["secretsAsOf"][&w.app].as_u64(), as_of, "{undone}");
    let value = if as_of.is_some() { "newer" } else { "newest" };
    w.holds("later", &[("KEPT", "kept"), ("REPLACED", value)])
        .await;
    gone_from(&w, seed, old).await;
}

/// A node that runs again keeps the group an app left while root does not confirm that no app uses
/// it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_group_left_stays_while_root_does_not_answer() {
    stays_while_silent(|_| SYSTEM_GROUP).await;
}

/// ... and while the app's organization does not.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_group_left_stays_while_the_organization_does_not_answer() {
    stays_while_silent(|w| {
        let any = w.node((w.at + 1) % 3);
        any.sys(|s| s.tenant_groups[&s.apps.records[&w.app].org])
    })
    .await;
}

async fn stays_while_silent(group: impl Fn(&World) -> u64) {
    let (mut w, _changed) = seed_stopped_at_its_second_read().await;
    let old = w.node((w.at + 2) % 3).left_group(&w.app).unwrap().id();
    let group = group(&w);
    let urls: Vec<_> = (w.c.configs.iter()).map(|c| c.public_url.clone()).collect();
    let silence = |silent: bool| {
        for url in &urls {
            calimero_node::testing::silence_raft(url, group, silent);
        }
    };
    silence(true);
    tokio::time::sleep(Duration::from_secs(1)).await; // longer than a lease
    w.c.restart(w.at, |_| {}).await;
    tokio::time::sleep(Duration::from_secs(5)).await; // several passes
    assert!(stores(&w, w.at, old), "deleted unconfirmed");
    assert_eq!(w.node(w.at).noted_groups(), [old]);
    silence(false);
    gone_from(&w, w.at, old).await;
}

/// Of an app restored twice, a node that runs again deletes the group it noted, and keeps the one
/// the app is in.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn only_the_group_left_goes_from_a_node_that_runs_again() {
    let mut w = world(|_| {}).await;
    let first = w.at;
    let other = backed_up(&w.c, (first + 1) % 3, &w.app).await;
    calimero_node::testing::hold_seeds(&w.data(first), true);
    let overtaken = w.restore_begun(json!({})).await;
    w.at_its_seed(1).await;
    let between = w.group();
    (w.at, w.backup) = ((first + 1) % 3, other);
    let seed = w.data(w.at);
    calimero_node::testing::hold_seeds(&seed, true);
    let second = w.restore_begun(json!({ "useBackupSecrets": true })).await;
    w.at_its_seed(1).await;
    waits_on(&w, &[first], between).await;
    let present = w.group();
    let there = || stores(&w, first, present) && w.node(first).noted_groups() == [between];
    crate::harness::poll::until(LONG, "both are there", there).await;
    w.c.restart(first, |_| {}).await;
    gone_from(&w, first, between).await;
    assert!(stores(&w, first, present));

    calimero_node::testing::hold_seeds(&seed, false);
    let _restored = second.await.unwrap().unwrap();
    assert!(overtaken.await.unwrap().is_err());
    w.holds("later", &NOW).await;
}

/// A group that an app is in, as root or its own organization says, is in use, and so is each that
/// is no app's.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_group_in_use_is_not_one_an_app_left() {
    let w = world_of(1, |_| {}).await;
    let (on, now) = (Arc::clone(w.node(w.at)), w.group());
    let next = now + 1; // what a restore gives the app
    assert_eq!(on.group_out_of_use(next, &w.app).await, Some(true));
    assert_eq!(on.group_out_of_use(now, &w.app).await, Some(false));
    assert_eq!(on.group_out_of_use(now, "gone").await, Some(false));
    let tenant = on.sys(|s| s.tenant_groups[&s.apps.records[&w.app].org]);
    for group in [SYSTEM_GROUP, tenant, shard::SESSION_GROUP_BASE] {
        let unused = on.group_out_of_use(group, "gone").await;
        assert_eq!(unused, Some(false), "group {group}");
    }

    common::egress::hold_mirrors(&w.c, true);
    let restore = w.restore_begun(json!({})).await;
    let logged = crate::harness::poll::eventually(LONG, "the app is in it", || async {
        let unused = on.group_out_of_use(next, &w.app).await;
        (unused == Some(false)).then_some(()).ok_or(unused)
    });
    logged.await;
    assert_eq!(w.group(), now, "root's record is behind");
    common::egress::hold_mirrors(&w.c, false);
    let _restored = restore.await.unwrap().unwrap();
}

/// A leader that has yet to learn of a restore gets no call confirmed by the nodes where its group
/// waits.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_group_waiting_for_a_seed_confirms_no_call_of_a_leader_behind() {
    let mut w = world(|_| {}).await;
    let (leader, old) = (w.at, w.group());
    let group = w.node(leader).hosted(&w.app).unwrap();
    let applied = group.applied();
    w.at = (leader + 1) % 3;
    w.backup = backed_up(&w.c, w.at, &w.app).await;
    calimero_node::testing::keep_app_groups(&w.data(leader), true);
    calimero_node::testing::hold_seeds(&w.data(w.at), true);
    let restore = w.restore_begun(json!({})).await;
    w.at_its_seed(1).await;
    waits_on(&w, &[w.at, (leader + 2) % 3], old).await;
    let e = an_entry(&group, 2_000).await.unwrap_err();
    assert!(matches!(e, WriteError::TimedOut { .. }), "{e}");
    assert_eq!(group.applied(), applied);

    calimero_node::testing::hold_seeds(&w.data(w.at), false);
    let restored = restore.await.unwrap().unwrap();
    assert_eq!(restored.get("secretsAsOf"), None, "{restored}");
    calimero_node::testing::keep_app_groups(&w.data(leader), false);
    w.holds("later", &NOW).await;
}

/// A node that does not take the group a restored app left out of its app groups lets its voters
/// reach it for 10 seconds at most.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_group_left_and_not_taken_out_hears_its_voters_for_a_moment() {
    let w = world(|_| {}).await;
    let (old, other) = (w.group(), (w.at + 1) % 3);
    calimero_node::testing::keep_app_groups(&w.data(other), true);
    calimero_node::testing::hold_seeds(&w.data(w.at), true);
    let restore = w.restore_begun(json!({})).await;
    w.at_its_seed(1).await;
    let knows = || w.node(other).sys(|s| s.apps.records[&w.app].group != old);
    crate::harness::poll::until(LONG, "the node knows of the restore", knows).await;
    let _heard = w.asks(w.at, other, old, a_vote).await.unwrap();
    tokio::time::sleep(Duration::from_millis(10_500)).await;
    let e = w.asks(w.at, other, old, a_vote).await.unwrap_err();
    assert!(e.contains("no such group"), "{e}");
    calimero_node::testing::hold_seeds(&w.data(w.at), false);
    let _restored = restore.await.unwrap().unwrap();
    calimero_node::testing::keep_app_groups(&w.data(other), false);
}

/// A call on its way as a restore is logged does not keep the seed from reading the values again.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_reads_the_secrets_again_past_a_call_on_its_way() {
    let mut w = world(|_| {}).await;
    let (leader, old) = (w.at, w.group());
    let group = w.node(leader).hosted(&w.app).unwrap();
    w.at = (leader + 1) % 3;
    w.backup = backed_up(&w.c, w.at, &w.app).await;
    let data = w.data(w.at);
    hold_undos(&data, Some(UndoStep::Write));
    let restore = w.restore_begun(json!({})).await;
    w.read_once(w.at).await;
    w.set("REPLACED", "newest").await;
    let hold = |on| {
        for i in (0..3).filter(|i| *i != leader) {
            calimero_node::testing::hold_raft(&w.c.urls[i], old, on);
        }
    };
    hold(true);
    let on_its_way = tokio::spawn({
        let group = Arc::clone(&group);
        async move { an_entry(&group, 15_000).await }
    });
    let sent = || group.status().last_log > Some(group.applied());
    crate::harness::poll::until(LONG, "the call is on its way", sent).await;
    calimero_node::testing::hold_seeds(&data, true);
    hold_undos(&data, None);
    w.at_its_seed(1).await;
    waits_on(&w, &[0, 1, 2], old).await;
    hold(false);
    calimero_node::testing::hold_seeds(&data, false);
    let restored = restore.await.unwrap().unwrap();
    assert_eq!(restored.get("secretsAsOf"), None, "{restored}");
    let answer = on_its_way.await.unwrap();
    assert!(answer.is_err(), "{answer:?}");
    let expected = [("ADDED", "added"), ("KEPT", "kept"), ("REPLACED", "newest")];
    w.holds("later", &expected).await;
}

/// Where the group an app left by an undo elects a leader with a call in its log that no majority
/// has, the values are those read before, and the answer says as of when.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_says_as_of_when_where_the_new_leader_has_an_unconfirmed_call() {
    let mut w = world(|_| {}).await;
    w.upgraded().await;
    let old = w.group();
    let point = (w.node(0)).sys(|s| s.apps.records[&w.app].restore_point.clone());
    let seed = usize::try_from(point.unwrap().file.unwrap().node).unwrap() - 1;
    let leader = (1..3).find(|i| *i != seed).unwrap();
    let next = (0..3).find(|i| ![leader, seed].contains(i)).unwrap();
    let to = w.node(leader).config.node_id;
    let led = || async {
        let at = w.c.app_leader(&w.app).ok_or("no leader")?;
        if at == leader {
            return Ok(());
        }
        let group = w.node(at).hosted(&w.app).unwrap();
        (group.hand_lead_to(to).await).map_err(|_| "not handed on")?;
        Err("asked")
    };
    crate::harness::poll::eventually(LONG, "the node to stop leads", led).await;
    let group = w.node(leader).hosted(&w.app).unwrap();
    let data = w.data(0);
    hold_undos(&data, Some(UndoStep::Write));
    let undo = w.undo_begun().await;
    w.read_once(0).await;

    let has = w.node(next).hosted(&w.app).unwrap();
    assert!(has.wait_applied(group.applied(), LONG).await);
    let now = group.metrics();
    let (vote, last) = (json!(now.vote), json!(now.last_applied));
    let mut id = last.clone();
    id["index"] = json!(group.applied() + 1);
    let call = json!(calimero_log::Bytes(encode_entry(&ComponentCmd::Barrier)));
    let append = |_| {
        json!({ "Append": {
            "vote": vote,
            "prev_log_id": last,
            "entries": [{ "log_id": id, "payload": { "Normal": call } }],
            "leader_commit": last,
        } })
    };
    let _taken = w.asks(leader, next, old, append).await.unwrap();
    let there = || has.status().last_log == Some(group.applied() + 1);
    crate::harness::poll::until(LONG, "the call is in its log", there).await;

    hold_undos(&data, Some(UndoStep::Seed));
    w.read_once(0).await; // it is logged, and its seed is not asked yet
    waits_on(&w, &[0, 1, 2], old).await;
    drop(group);
    w.c.stop(leader).await;
    let leads = || has.status().is_leader;
    crate::harness::poll::until(LONG, "the node with the call leads", leads).await;
    let applied = has.applied();
    // The new group is filled on every replica.
    w.c.restart(leader, |_| {}).await;
    assert_eq!(w.left()[seed], Some(old), "it waits on");
    hold_undos(&data, None);
    let undone = undo.await.unwrap().unwrap();
    assert!(undone["secretsAsOf"][&w.app].is_u64(), "{undone}");
    assert_eq!(has.applied(), applied, "the call was confirmed");
    w.holds("later", &SINCE_UPGRADE).await;
}

/// [`World`] whose app left group `old` by a restore of another node that waits at its seed, which
/// the group's leader, `leader`, has yet to learn: until [`Behind::learns`].
struct Behind {
    w: World,
    leader: usize,
    old: Arc<Group<AppMachine>>,
    restore: JoinHandle<calimero_client::Result<Value>>,
    groups: [u64; 2],
}

impl Behind {
    async fn begin() -> Self {
        let mut w = world(|_| {}).await;
        let leader = w.at;
        w.at = (leader + 1) % 3;
        w.backup = backed_up(&w.c, w.at, &w.app).await;
        w.write("not restored").await;
        let org = w.record().await["org"].as_str().unwrap().to_owned();
        let of = |i: usize| {
            let node = w.node(i);
            let tenant = node.tenant_replica(&org).unwrap();
            [Arc::clone(&node.system), tenant]
        };
        let to = w.node(w.at).config.node_id;
        for (i, g) in of(leader).into_iter().enumerate() {
            let led = || async {
                let on = of(w.at)[i].status();
                if on
                    .leader
                    .is_some_and(|l| l != w.node(leader).config.node_id)
                {
                    return Ok(());
                }
                g.hand_lead_to(to).await.map_err(|e| e.to_string())?;
                Err("asked".to_owned())
            };
            crate::harness::poll::eventually(LONG, "another node leads", led).await;
        }
        let groups = of(leader).map(|g| g.id());
        assert_eq!(groups[0], SYSTEM_GROUP);
        for i in 0..3 {
            calimero_node::testing::keep_app_groups(&w.data(i), true);
        }
        for group in groups {
            calimero_log::testing::hold_apply(&w.data(leader), group);
        }
        let old = w.node(leader).hosted(&w.app).unwrap();
        calimero_node::testing::hold_seeds(&w.data(w.at), true);
        let restore = w.restore_begun(json!({})).await;
        w.at_its_seed(1).await;
        assert_ne!(w.group(), old.id());
        Self {
            w,
            leader,
            old,
            restore,
            groups,
        }
    }

    fn learns(&self) {
        for group in self.groups {
            calimero_log::testing::release_apply(&self.w.data(self.leader), group);
        }
    }

    async fn ends(self) -> World {
        let data = self.w.data(self.w.at);
        calimero_node::testing::hold_seeds(&data, false);
        let _restored = self.restore.await.unwrap().unwrap();
        for i in 0..3 {
            calimero_node::testing::keep_app_groups(&self.w.data(i), false);
        }
        self.w
    }

    async fn asked(&self, path: &str, body: &Value) -> Result<Value, String> {
        let from = self.w.node(self.w.at);
        let answer = from.peer_post(&self.w.c.urls[self.leader], path, body);
        answer.await.map_err(|e| format!("{e:#}"))
    }
}

/// A call sent to the leader of the group an app left, which learns of the restore as the call
/// waits, is not made there: the node that sent it makes it in the app's new group.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_call_after_a_restore_is_not_made_in_the_group_the_app_left() {
    let b = Behind::begin().await;
    let account = (b.w.node(b.w.at)).sys(|s| s.apps.records[&b.w.app].owner.clone());
    let caller = calimero_node::types::Caller::Account { account };
    let as_caller = caller.clone();
    let entry = json!({ "key": "k", "value": "lost" });
    let call = CallRequest::new(b.w.app.clone(), "set".into(), entry, caller.clone());
    let off = json!({ "on": false, "by": "account:a", "epoch": 0 });
    let switch = CallRequest::host(b.w.app.clone(), "__bytes_egress", off, caller);
    let (call, switched) = (json!(call), json!(switch));
    let applied = b.old.applied();
    let here = tokio::spawn({
        let node = Arc::clone(b.w.node(b.leader));
        async move { node.call(&switch).await }
    });
    let get = ViewRequest {
        own_round: true,
        ..ViewRequest::new(
            b.w.app.clone(),
            "get".into(),
            json!({ "key": "k" }),
            as_caller,
        )
    };
    let seen = tokio::spawn({
        let node = Arc::clone(b.w.node(b.leader));
        async move { node.view(&get).await }
    });
    // Root alone may not show it yet: the organization's own group says where the app is.
    calimero_log::testing::release_apply(&b.w.data(b.leader), b.groups[0]);
    let later = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        b.learns();
    };
    let (call, switched, ()) = tokio::join!(
        b.asked("internal/call", &call),
        b.asked("internal/call", &switched),
        later
    );
    for answer in [call, switched] {
        let e = answer.unwrap_err();
        assert!(e.contains("moves the app to a new group"), "{e}");
    }
    assert_eq!(b.old.applied(), applied, "nothing was written there");
    let w = b.ends().await;
    let made = here.await.unwrap().unwrap();
    // It may give up while the app is restored; what it reads is not of the group left.
    let seen = seen.await.unwrap().map(|a| a.result);
    assert!(
        !seen.as_ref().is_ok_and(|v| *v != json!("later")),
        "{seen:?}"
    );
    let new = w.node(w.at).hosted(&w.app).unwrap();
    assert!(new.wait_applied(made.index, LONG).await);
    w.holds("later", &NOW).await;
}

/// The leader of the group an app left answers its secret values to the seed only once it learned
/// of the restore, and then reads and calls the app in its new group.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_group_an_app_left_is_read_by_a_node_that_knows_it_left() {
    let b = Behind::begin().await;
    let asks = |left| json!({ "app": b.w.app, "op": "secrets", "group": b.old.id(), "left": left });
    let _first = (b.asked("internal/restore-point", &asks(false)).await).unwrap();
    let e = (b.asked("internal/restore-point", &asks(true)).await).unwrap_err();
    assert!(e.contains("cannot say"), "{e}");
    b.learns();
    let _again = (b.asked("internal/restore-point", &asks(true)).await).unwrap();
    let names = |i: usize| b.w.node(i).sys(|s| s.apps.records[&b.w.app].group);
    assert_eq!(names(b.leader), names(b.w.at));
    let w = b.ends().await;
    w.holds("later", &NOW).await;
}

/// An app whose old group waits for the seed moves to no other nodes until its restore ended.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_whose_old_group_waits_moves_only_after_its_restore() {
    let w = world_of(4, |_| {}).await;
    let old = w.group();
    let on = (w.node(0)).sys(|s| s.apps.records[&w.app].replicas.clone());
    let out = (1..=4).find(|n| !on.contains(n)).unwrap();
    let target: Vec<u64> = on.iter().skip(1).copied().chain([out]).collect();
    let ops = w.ops().await;
    let moves = || (ops.ops()).set_replicas(&w.app, target.clone(), Some(&common::operator_sign));
    let data = w.data(w.at);
    calimero_node::testing::hold_seeds(&data, true);
    let restore = w.restore_begun(json!({})).await;
    w.at_its_seed(1).await;
    let e = moves().await.map(wire).unwrap_err();
    assert_eq!(common::code(&e).0, 409, "{e}");
    assert!(w.left().contains(&Some(old)), "it waits on");
    calimero_node::testing::hold_seeds(&data, false);
    let restored = restore.await.unwrap().unwrap();
    assert_eq!(restored.get("secretsAsOf"), None, "{restored}");
}

/// A vote of node `from` for a term long past, which changes nothing.
fn a_vote(from: u64) -> Value {
    json!({ "Vote": {
        "vote": { "leader_id": { "term": 0, "node_id": from }, "committed": false },
        "last_log_id": null,
    } })
}

/// The group a restored app left takes appends and votes of its voters alone, and nothing once the
/// restore ended.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_group_waiting_for_a_seed_hears_its_voters_alone() {
    let w = world_of(4, |_| {}).await;
    let (data, old) = (w.data(w.at), w.group());
    let replicas = (w.node(0)).sys(|s| s.apps.records[&w.app].replicas.clone());
    let hosts = |i: &usize| replicas.contains(&w.node(*i).config.node_id);
    let (on, out): (Vec<_>, Vec<_>) = (0..4).partition(hosts);
    calimero_node::testing::hold_seeds(&data, true);
    let restore = w.restore_begun(json!({})).await;
    w.at_its_seed(1).await;
    waits_on(&w, &on, old).await;

    let answer = w.asks(on[0], on[1], old, a_vote).await.unwrap();
    assert!(answer.get("Vote").is_some(), "{answer}");
    let e = w.asks(out[0], on[1], old, a_vote).await.unwrap_err();
    assert!(e.contains("not a member of that group"), "{e}");
    let snapshot = |from: u64| {
        let vote = json!({ "leader_id": { "term": 0, "node_id": from }, "committed": true });
        let meta = serde_json::to_value(calimero_log::types::SnapshotMeta::default()).unwrap();
        json!({ "Snapshot": { "vote": vote, "meta": meta, "id": "", "offset": 0, "data": "", "done": false } })
    };
    let e = w.asks(on[0], on[1], old, snapshot).await.unwrap_err();
    assert!(e.contains("no such group"), "{e}");
    assert_eq!(w.left()[on[1]], Some(old), "it waited all along");

    calimero_node::testing::hold_seeds(&data, false);
    let _restored = restore.await.unwrap().unwrap();
    let gone = || w.left() == [None; 4];
    crate::harness::poll::until(LONG, "the group goes", gone).await;
    let e = w.asks(on[0], on[1], old, a_vote).await.unwrap_err();
    assert!(e.contains("no such group"), "{e}");
    assert!(w.node(on[1]).hosted_even_empty(&w.app).unwrap().id() != old);
}

/// A node whose release the app's organization approves no more is not heard by the group left.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_group_waiting_for_a_seed_hears_no_node_on_a_release_not_approved() {
    let mut w = world(|cfg| cfg.tee_release = Some("1.0.0".into())).await;
    let (data, old) = (w.data(w.at), w.group());
    let org = w.record().await["org"].as_str().unwrap().to_owned();
    let approved = (w.alice.orgs()).release_approval(&org, "2.0.0", Some(true), Some(&mut w.pk));
    let _approved = approved.await.unwrap();
    calimero_node::testing::hold_seeds(&data, true);
    let _restore = w.restore_begun(json!({})).await;
    w.at_its_seed(1).await;
    waits_on(&w, &[0, 1, 2], old).await;
    let _heard = w.asks(0, 1, old, a_vote).await.unwrap();
    let withdrawn = (w.alice.orgs()).release_approval(&org, "1.0.0", Some(false), Some(&mut w.pk));
    let _withdrawn = withdrawn.await.unwrap();
    let e = crate::harness::poll::eventually(LONG, "it is known", || async {
        match w.asks(0, 1, old, a_vote).await {
            Ok(heard) => Err(heard),
            Err(e) => Ok(e),
        }
    });
    let e = e.await;
    assert!(e.contains("release is not approved"), "{e}");
    assert_eq!(w.left()[1], Some(old));
}

/// A restore puts no app on a node whose release its organization approves no more.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn no_state_is_restored_to_a_node_on_a_release_not_approved() {
    let mut w = world(|cfg| cfg.tee_release = Some("1.0.0".into())).await;
    let org = w.record().await["org"].as_str().unwrap().to_owned();
    for (release, approve) in [("2.0.0", true), ("1.0.0", false)] {
        let orgs = w.alice.orgs();
        let sent = orgs.release_approval(&org, release, Some(approve), Some(&mut w.pk));
        let _done = sent.await.unwrap();
    }
    let group = w.group();
    let refused = "runs release 1.0.0, which is not approved for this app";
    let e = w.restore(json!({})).await.unwrap_err();
    assert!(e.to_string().contains(refused), "{e}");
    assert_eq!(w.group(), group);
}

/// A node that was removed from the cluster is not heard, though the group left names it a voter.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_group_waiting_for_a_seed_hears_no_removed_node() {
    let mut w = world_of(4, |_| {}).await;
    let old = w.group();
    let of = |w: &World| w.node(0).sys(|s| s.apps.records[&w.app].replicas.clone());
    let id = |w: &World, i: usize| w.node(i).config.node_id;
    let before = of(&w);
    let out = (0..4).find(|i| !before.contains(&id(&w, *i))).unwrap();
    let dir = |w: &World, i: usize| {
        let dir = w.node(i).config.backup_dir.clone().unwrap();
        dir.join(&w.app)
    };
    std::fs::create_dir_all(dir(&w, out)).unwrap();
    let (from, to) = (dir(&w, w.at), dir(&w, out));
    let _bytes = std::fs::copy(from.join(&w.backup), to.join(&w.backup)).unwrap();
    w.at = out;
    calimero_node::testing::hold_seeds(&w.data(out), true);
    let _restore = w.restore_begun(json!({})).await;
    w.at_its_seed(1).await;
    let after = of(&w);
    let voters: Vec<_> = (0..4).filter(|i| before.contains(&id(&w, *i))).collect();
    let gone = *voters
        .iter()
        .find(|i| !after.contains(&id(&w, **i)))
        .unwrap();
    let to = *voters.iter().find(|i| **i != gone).unwrap();
    waits_on(&w, &voters, old).await;
    let _heard = w.asks(gone, to, old, a_vote).await.unwrap();
    let leader = w.node(to).system.status().leader.unwrap();
    w.at = (0..4).find(|i| id(&w, *i) == leader).unwrap();
    // The other groups it votes in go to other nodes first.
    let (ops, number) = (w.ops().await, id(&w, gone).to_string());
    crate::harness::poll::eventually(LONG, "the node is removed", || async {
        let removed = (ops.ops()).remove_node(&number, Some(&common::operator_sign));
        removed.await.map(drop)
    })
    .await;
    let e = crate::harness::poll::eventually(LONG, "it is known", || async {
        match w.asks(gone, to, old, a_vote).await {
            Ok(heard) => Err(heard),
            Err(e) => Ok(e),
        }
    });
    let e = e.await;
    let left = w.node(to).left_group(&w.app).expect("it waits");
    assert!(left.status().voters.contains(&id(&w, gone)));
    // On its way out of the cluster, or out.
    let refused = ["removed from the cluster", "leaving the cluster"];
    assert!(refused.iter().any(|why| e.contains(why)), "{e}");
}

/// One group waits per app: a second restore's takes the place of the first's, which stops.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_second_restore_leaves_one_group_waiting() {
    let mut w = world(|_| {}).await;
    let (first, old) = (w.at, w.group());
    let held = w.data(first);
    let other = backed_up(&w.c, (first + 1) % 3, &w.app).await;
    calimero_node::testing::hold_seeds(&held, true);
    let overtaken = w.restore_begun(json!({})).await;
    w.at_its_seed(1).await;
    let between = w.group();
    (w.at, w.backup) = ((first + 1) % 3, other);
    calimero_node::testing::hold_seeds(&w.data(w.at), true);
    let second = w.restore_begun(json!({ "useBackupSecrets": true })).await;
    w.at_its_seed(1).await;
    let only_newest = || {
        let mut left = w.left().into_iter().flatten();
        let stored = w.node(w.at).engine.stored_groups().unwrap();
        left.all(|g| g == between) && !stored.contains(&old)
    };
    crate::harness::poll::until(Duration::from_secs(5), "the first goes", only_newest).await;
    let e = w.asks(first, w.at, old, a_vote).await.unwrap_err();
    assert!(e.contains("no such group"), "{e}");
    calimero_node::testing::hold_seeds(&w.data(w.at), false);
    let _restored = second.await.unwrap().unwrap();
    calimero_node::testing::hold_seeds(&held, false);
    assert!(overtaken.await.unwrap().is_err());
    assert!(!w.restoring());
}

/// An undo that waited while another try filled the app's new group and ended leaves what the app
/// wrote and the secret it set since, though the end is not in root's records yet. On one node, the
/// group's one voter.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_that_waited_leaves_the_writes_since_another_try_ended() {
    an_undo_waits_for_another_try(at_the_choice).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_that_waited_leaves_the_writes_below_the_cluster_version_too() {
    an_undo_waits_for_another_try(before_the_choice).await;
}

async fn an_undo_waits_for_another_try(configure: impl Fn(&mut calimero_node::Config)) {
    let mut w = world_of(1, configure).await;
    w.upgraded().await;
    let (on, old) = (Arc::clone(w.node(0)), w.group());
    let held = on.begin_move(&w.app).unwrap();
    let undo = w.undo_begun().await;
    let formed = || {
        let group = on.hosted_even_empty(&w.app);
        group.is_some_and(|g| g.id() != old && g.status().is_leader)
    };
    crate::harness::poll::until(LONG, "the undo's group is formed", formed).await;
    common::egress::hold_mirrors(&w.c, true);
    drop(held);
    on.resume_restore_now(&w.app).await.unwrap();
    let free = || on.begin_move(&w.app);
    let held = crate::harness::poll::found(LONG, "the app is free", free).await;
    let written = crate::harness::poll::eventually(LONG, "the app takes a write", || async {
        let entry = json!({ "key": "k", "value": "since" });
        let set = (w.alice.apps()).call(&w.app, "set", Some(entry), None, None, None);
        set.await.map(drop).map_err(|e| e.to_string())
    });
    written.await;
    w.set("KEPT", "since").await;
    assert!(w.restoring(), "root's records do not say it ended");
    drop(held);
    // The undo that waited goes on by now.
    tokio::time::sleep(Duration::from_secs(1)).await;
    common::egress::hold_mirrors(&w.c, false);
    assert_eq!(undo.await.unwrap().unwrap()["restored"], true);
    w.holds("since", &[("KEPT", "since"), ("REPLACED", "newer")])
        .await;
}

/// A restore that takes the place of one that did not end, with a secret changed that neither has,
/// says as of when the first read the values.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_sent_again_says_as_of_when_the_first_read_its_secrets() {
    sent_again(true, false).await;
}

/// ... also where the first stopped before its second read.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_sent_again_before_the_firsts_second_read_says_as_of_when_too() {
    sent_again(false, false).await;
}

/// ... and where another node seeds the second.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_sent_again_to_another_node_says_as_of_when_too() {
    sent_again(true, true).await;
}

async fn sent_again(filled: bool, to_another: bool) {
    let mut w = world(|_| {}).await;
    let next = (w.at + 1) % 3;
    let of_another = backed_up(&w.c, next, &w.app).await;
    let data = w.data(w.at);
    let begun = calimero_node::types::now_secs();
    hold_undos(&data, Some(UndoStep::Write));
    if filled {
        calimero_node::testing::cut_next_seed_end(&data);
    } else {
        w.node(w.at).lose_next_upgrade_answer();
    }
    let first = w.restore_begun(json!({})).await;
    w.read_once(w.at).await;
    let read = calimero_node::types::now_secs();
    w.set("REPLACED", "newest").await;
    w.silence(true);
    hold_undos(&data, None);
    let cut = first.await.unwrap().unwrap_err();
    assert!(cut.is_unavailable() && w.restoring(), "{cut}");
    w.silence(false);
    past(read).await;
    let mut holds = "backed up";
    if to_another {
        (w.at, w.backup) = (next, of_another);
        holds = "later";
    }
    let again = w.restore(json!({})).await.unwrap();
    let as_of = again["secretsAsOf"].as_u64();
    assert!(
        as_of.is_some_and(|at| (begun..=read).contains(&at)),
        "{again}, read in {begun}..={read}"
    );
    assert_eq!(w.record().await["secretsAsOf"].as_u64(), as_of);
    w.holds(holds, &NOW).await;
}

/// An undo sent again says so too.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_sent_again_says_as_of_when_the_first_read_its_secrets() {
    let mut w = world(|_| {}).await;
    w.upgraded().await;
    let point = (w.node(0)).sys(|s| s.apps.records[&w.app].restore_point.clone());
    let seed = usize::try_from(point.unwrap().file.unwrap().node).unwrap() - 1;
    let data = w.data(0);
    let begun = calimero_node::types::now_secs();
    hold_undos(&data, Some(UndoStep::Write));
    calimero_node::testing::cut_next_seed_end(&w.data(seed));
    let first = w.undo_begun().await;
    w.read_once(0).await;
    let read = calimero_node::types::now_secs();
    w.set("REPLACED", "newest").await;
    w.silence(true);
    hold_undos(&data, None);
    // Only there has it asked in vain: the node may host the new group before.
    let reached = || calimero_node::testing::seeds_reached(&w.data(seed)) > 0;
    crate::harness::poll::until(LONG, "the first is at its seed", reached).await;
    w.silence(false);
    past(read).await;
    let again = w.undo_begun().await.await.unwrap().unwrap();
    first.abort();
    let as_of = again["secretsAsOf"][&w.app].as_u64();
    assert!(
        as_of.is_some_and(|at| (begun..=read).contains(&at)),
        "{again}, read in {begun}..={read}"
    );
    assert_eq!(w.record().await["secretsAsOf"].as_u64(), as_of);
    w.holds("later", &SINCE_UPGRADE).await;
}

/// A restore that found another one under way, which ends before it is logged, keeps a secret
/// changed in between.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_keeps_a_secret_changed_since_the_one_before_it_ended() {
    let mut w = world(|_| {}).await;
    let data = w.data(w.at);
    calimero_node::testing::cut_next_seed_end(&data);
    let cut = w.restore(json!({})).await.unwrap_err();
    assert!(cut.is_unavailable() && w.restoring(), "{cut}");
    hold_undos(&data, Some(UndoStep::Write));
    let second = w.restore_begun(json!({})).await;
    w.read_once(w.at).await;
    // Its end, which the node logged late.
    let end = json!(SystemCmd::FinishRestore {
        app_id: w.app.clone(),
        group: w.group(),
        secrets_confirmed: true,
    });
    let end = calimero_node::stored::entry(&end).unwrap();
    let logged = || async {
        for r in w.c.nodes.iter().flatten() {
            if r.node.write_routed(end.clone()).await.is_ok() {
                return Ok(());
            }
        }
        Err("no node leads the organization's group")
    };
    crate::harness::poll::eventually(LONG, "its end is logged", logged).await;
    crate::harness::poll::until(LONG, "the first ended", || !w.restoring()).await;
    w.set("REPLACED", "newest").await;
    hold_undos(&data, None);
    let restored = second.await.unwrap().unwrap();
    assert_eq!(restored.get("secretsAsOf"), None, "{restored}");
    let expected = [("ADDED", "added"), ("KEPT", "kept"), ("REPLACED", "newest")];
    w.holds("backed up", &expected).await;
}

/// A restore sent again after one that confirmed its secrets and stopped before it filled its group
/// has none to name.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_sent_again_after_one_that_filled_nothing_confirms_its_secrets() {
    let mut w = world(|_| {}).await;
    let data = w.data(w.at);
    calimero_node::testing::hold_seeds(&data, true);
    let first = w.restore_begun(json!({})).await;
    w.at_its_seed(1).await;
    first.abort();
    w.c.restart(w.at, |_| {}).await;
    calimero_node::testing::hold_seeds(&data, false);
    let again = crate::harness::poll::eventually(LONG, "it is sent again", || async {
        assert!(w.restoring(), "the first is not taken up");
        w.restore(json!({})).await.map_err(|e| e.to_string())
    });
    let again = again.await;
    assert_eq!(again.get("secretsAsOf"), None, "{again}");
    w.holds("backed up", &NOW).await;
}

/// A call and a command of the node that wait as their app is restored go on to its new group: the
/// call is told that the app is restored, and the command made there.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn what_waits_as_its_app_is_restored_goes_on_to_the_new_group() {
    let w = world_of(1, |_| {}).await;
    let node = Arc::clone(w.node(0));
    let (data, old) = (w.data(0), node.hosted(&w.app).unwrap());
    let account = node.sys(|s| s.apps.records[&w.app].owner.clone());
    let caller = calimero_node::types::Caller::Account { account };
    let entry = json!({ "key": "k", "value": "lost" });
    let call = CallRequest::new(w.app.clone(), "set".into(), entry, caller.clone());
    let off = json!({ "on": false, "by": "account:a", "epoch": 0 });
    let switch = CallRequest::host(w.app.clone(), "__bytes_egress", off, caller);
    let held = old.hold_proposals(tokio::time::Instant::now() + LONG).await;
    let held = held.unwrap();
    calimero_node::testing::hold_seeds(&data, true);
    let called = tokio::spawn({
        let node = Arc::clone(&node);
        async move { node.call_component(&call).await }
    });
    let switched = tokio::spawn({
        let node = Arc::clone(&node);
        async move { node.call(&switch).await }
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    let restore = w.restore_begun(json!({})).await;
    w.at_its_seed(1).await;
    let e = called.await.unwrap().unwrap_err();
    assert_eq!(e.code, "APP_RESTORING", "{e}");
    calimero_node::testing::hold_seeds(&data, false);
    let _restored = restore.await.unwrap().unwrap();
    let made = switched.await.unwrap().unwrap();
    let new = node.hosted(&w.app).unwrap();
    assert!(new.id() != old.id() && made.index <= new.applied());
    drop(held);
    w.holds("backed up", &NOW).await;
}
