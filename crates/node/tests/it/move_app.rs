//! Moving an app instance to another organization (`POST /apps/{app}/move`,
//! `SystemCmd::MoveApp`): its data stays on its replicas; its organization,
//! payer, access and, with `bringMembers`, the people who reach it go to the
//! target. Who may move it is judged on the state of the moment: a member
//! removed from the source, one who left it, and an admin of the target
//! demoted are each refused, as are a mover who is not the target's admin and
//! a move past the target's quota. An instance in an organization of its own
//! (made with it, `newOrg`) moves out of it into an organization its owner
//! administers.
//!
//! Builds the component kv fixture `apps/fixture-kv` from this checkout
//! (see `harness/cluster.rs`).

#![allow(
    clippy::result_large_err,
    reason = "the helpers pass on calimero_client::Error as the client returns it"
)]
use std::sync::Arc;
use std::time::Duration;

use calimero_client::types::{AppCreateRequest, AppCreateRequestNewOrg, ViewsRequestConsistency};
use calimero_client::{Client, Error};
use calimero_identity::testing::SoftAuthenticator;
use calimero_node::system::tenant_sync::TenantRecord;
use calimero_node::system::SystemCmd;
use calimero_node::testing;
use serde_json::{json, Value};

use crate::harness;

use crate::common::egress::raise_to_this_build;
use harness::{kv_wasm, signed_up, typed, wire, Cluster};

const CHAT: &str = "com.test.chat";
const BLOCKS: &str = "com.test.blocks";

/// A signed single-service `.mpk` of `package@1.0.0`, its WASM tagged so each
/// package ships its own.
/// Installs `mpk` as the operator: the cluster's catalog, which every account here uses.
async fn catalog(c: &Cluster, mpk: Vec<u8>) {
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let _ok = ops.ops().package_upload(mpk).await.unwrap();
}

fn release(package: &str) -> Vec<u8> {
    use sha2::Digest;
    let artifact = |path: &str, bytes: &[u8]| calimero_bundle::BundleArtifact {
        path: path.to_owned(),
        hash: hex::encode(sha2::Sha256::digest(bytes)),
        size: bytes.len() as u64,
    };
    let key = ed25519_dalek::SigningKey::from_bytes(&[5; 32]);
    let mut wasm = kv_wasm();
    let tag = package.as_bytes();
    wasm.extend([
        0,
        u8::try_from(1 + tag.len()).unwrap(),
        u8::try_from(tag.len()).unwrap(),
    ]);
    wasm.extend_from_slice(tag);
    let manifest = calimero_bundle::BundleManifest {
        version: "1.0".to_owned(),
        package: package.to_owned(),
        app_version: "1.0.0".to_owned(),
        signer_id: Some(calimero_bundle::derive_signer_id_did_key(
            key.verifying_key().as_bytes(),
        )),
        min_runtime_version: "0.1.0".to_owned(),
        metadata: None,
        handlers: None,
        build_info: None,
        interfaces: None,
        wasm: Some(artifact("app.wasm", wasm.as_slice())),
        compute: None,
        abi: None,
        links: None,
        frontend: None,
        frontend_aliases: Vec::new(),
        upgrades: None,
        instance_org: None,
        guests: None,
        lineage: None,
        outbound: Vec::new(),
        secrets: None,
        uses: None,
        services: None,
        files: None,
        bytes: None,
        visitors: None,
        recipes: Vec::new(),
        signature: None,
    };
    let mut manifest = serde_json::to_value(&manifest).unwrap();
    calimero_bundle::sign_manifest_json(&mut manifest, &key).unwrap();
    let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
        Vec::new(),
        flate2::Compression::default(),
    ));
    for (name, bytes) in [
        ("manifest.json", serde_json::to_vec(&manifest).unwrap()),
        ("app.wasm", wasm),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_path(name).unwrap();
        header.set_size(bytes.len() as u64);
        header.set_cksum();
        tar.append(&header, bytes.as_slice()).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap()
}

fn s(v: &Value) -> String {
    v.as_str()
        .unwrap_or_else(|| panic!("not a string: {v}"))
        .to_owned()
}

async fn id(c: &Client) -> String {
    s(&c.auth().me().await.map(wire).unwrap()["accountId"])
}

fn refused(e: &Error, why: &str) {
    let e = e.to_string();
    assert!(e.contains(why), "{e}");
}

async fn new_org(owner: &Client, name: &str) -> String {
    s(&owner
        .orgs()
        .create(name, None, None)
        .await
        .map(wire)
        .unwrap()["orgId"])
}

/// `who` joins `org` at `role`, invited by `by` (its owner) with `pk`.
async fn join(by: &Client, pk: &mut SoftAuthenticator, org: &str, who: &Client, role: &str) {
    let token = invite(by, pk, org, role, &[]).await;
    let _r = who.orgs().invite_redeem(&token).await.unwrap();
}

async fn invite(
    by: &Client,
    pk: &mut SoftAuthenticator,
    org: &str,
    role: &str,
    teams: &[&str],
) -> String {
    let v = by
        .orgs()
        .invite_create(
            org,
            typed(json!({ "role": role, "teams": teams })),
            Some(&mut *pk),
        )
        .await
        .map(wire)
        .unwrap();
    s(&v["token"])
}

async fn set_role(by: &Client, pk: &mut SoftAuthenticator, org: &str, account: &str, role: &str) {
    let _ok = by
        .orgs()
        .set_member(org, account, typed(json!(role)), Some(&mut *pk))
        .await
        .unwrap();
}

/// An instance of `package` in `org` (organization access), or, naming none,
/// in an organization of its own, made with it (`newOrg`).
async fn instance(c: &Client, org: Option<&str>, package: &str) -> String {
    c.apps()
        .create(AppCreateRequest {
            name: Some(package.to_owned()),
            package: Some(package.to_owned()),
            org: org.map(str::to_owned),
            new_org: org.is_none().then(|| AppCreateRequestNewOrg {
                name: "Mine".to_owned(),
            }),
            ..AppCreateRequest::default()
        })
        .await
        .map(|a| a.app_id)
        .unwrap()
}

async fn move_app(
    c: &Client,
    pk: &mut SoftAuthenticator,
    app: &str,
    to: &str,
    bring: bool,
) -> Result<Value, Error> {
    c.apps()
        .app_move(app, to, Some(bring), Some(&mut *pk))
        .await
        .map(wire)
}

/// The apps of `org` that `c` reaches, as `GET /orgs/{org}/apps` lists them.
async fn reaches(c: &Client, org: &str) -> Vec<String> {
    let Ok(v) = c.orgs().apps(org, None, None).await.map(wire) else {
        return Vec::new();
    };
    v["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| s(&a["app"]))
        .collect()
}

async fn invites_of(c: &Client, org: &str) -> Vec<Value> {
    c.orgs()
        .invite_list(org, None, None)
        .await
        .map(wire)
        .unwrap()["items"]
        .as_array()
        .unwrap()
        .clone()
}

/// An admin of both organizations moves an app with its people: they join
/// the target (capped at member) with rows on a new open app team there, the
/// app's data is where it was, and the invites into the team it left are
/// revoked while an organization-wide one stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_admin_moves_an_app_with_its_people_and_its_data() {
    let c = Cluster::start(3).await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let (bob, _b) = signed_up(&c, 1, "bob").await;
    let (carol, _c) = signed_up(&c, 2, "carol").await;
    for p in [CHAT, BLOCKS] {
        catalog(&c, release(p)).await;
    }
    let src = new_org(&alice, "Source").await;
    join(&alice, &mut a, &src, &bob, "member").await;
    join(&alice, &mut a, &src, &carol, "admin").await;
    let (bob_id, carol_id) = (id(&bob).await, id(&carol).await);
    let app = instance(&alice, Some(&src), CHAT).await;
    let _set = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "k", "value": "v" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    // The source gives its app an app team; invites name it, and one doesn't.
    let _scoped = alice
        .orgs()
        .app_teams_scope(&src, None, None, Some(&mut a))
        .await
        .map(wire)
        .unwrap();
    let team = s(&alice.apps().get(&app).await.map(wire).unwrap()["grants"][0]["team"]);
    let _into_team = invite(&alice, &mut a, &src, "member", &[&team]).await;
    let _org_wide = invite(&alice, &mut a, &src, "member", &[]).await;
    // The target holds another app on an open app team: standalone.
    let dst = new_org(&alice, "Target").await;
    let _other = instance(&alice, Some(&dst), BLOCKS).await;
    let _scoped = alice
        .orgs()
        .app_teams_scope(&dst, None, None, Some(&mut a))
        .await
        .unwrap();

    let out = move_app(&alice, &mut a, &app, &dst, true).await.unwrap();
    assert_eq!(out["org"], json!(dst), "{out}");
    assert_eq!(out["from"], json!(src), "{out}");
    assert_eq!(out["created"], true, "{out}");
    assert_eq!(out["revokedInvites"], 1, "{out}");
    let mut added: Vec<String> = out["added"].as_array().unwrap().iter().map(s).collect();
    added.sort();
    let mut expected = vec![bob_id.clone(), carol_id.clone()];
    expected.sort();
    assert_eq!(added, expected, "{out}");

    let record = alice.apps().get(&app).await.map(wire).unwrap();
    assert_eq!(record["org"], json!(dst), "{record}");
    assert_eq!(record["grants"][0]["kind"], "team", "{record}");
    let members = alice.orgs().get(&dst, None, None).await.map(wire).unwrap()["members"].clone();
    assert_eq!(members[&bob_id], "member", "{members}");
    assert_eq!(
        members[&carol_id], "member",
        "an admin comes in as a member: {members}"
    );
    // Its people reach it in the target, not in the source, and its data stayed.
    for p in [&alice, &bob, &carol] {
        assert!(reaches(p, &dst).await.contains(&app));
        assert!(!reaches(p, &src).await.contains(&app));
    }
    let got = bob
        .apps()
        .view(
            &app,
            "get",
            Some(json!({ "key": "k" })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap()
        .result;
    assert_eq!(got, json!("v"));
    let left = invites_of(&alice, &src).await;
    assert_eq!(left.len(), 1, "{left:?}");
    assert_eq!(left[0]["teams"], json!([]), "{left:?}");
}

/// A DM (an `accounts` instance) moved with its people into an organization
/// whose app team of its package is closed: its people join the target and
/// get a row on that app team, so they still reach it there; someone the DM
/// does not list gets neither.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_dm_moved_into_a_closed_app_team_keeps_its_people() {
    let c = Cluster::start(3).await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let (bob, _b) = signed_up(&c, 1, "bob").await;
    let (carol, _c) = signed_up(&c, 2, "carol").await;
    let (dave, _d) = signed_up(&c, 0, "dave").await;
    catalog(&c, release(CHAT)).await;
    let src = new_org(&alice, "Source").await;
    for p in [&bob, &carol, &dave] {
        join(&alice, &mut a, &src, p, "member").await;
    }
    let (bob_id, carol_id, dave_id) = (id(&bob).await, id(&carol).await, id(&dave).await);
    let dm = alice
        .apps().create(typed(json!({ "name": CHAT, "package": CHAT, "org": src, "grants": [{ "kind": "account", "account": bob_id }, { "kind": "account", "account": carol_id }] })))
        .await.map(|a| a.app_id)
        .unwrap();
    // The target keeps Chat apart: its app team is closed, alice alone in it.
    let dst = new_org(&alice, "Target").await;
    let _chat = instance(&alice, Some(&dst), CHAT).await;
    let _scoped = alice
        .orgs()
        .app_teams_scope(
            &dst,
            Some(typed(json!([{ "package": CHAT, "join": "invite" }]))),
            None,
            Some(&mut a),
        )
        .await
        .unwrap();

    let out = move_app(&alice, &mut a, &dm, &dst, true).await.unwrap();
    assert_eq!(out["grants"][0]["kind"], "account", "{out}");
    let mut added: Vec<String> = out["added"].as_array().unwrap().iter().map(s).collect();
    added.sort();
    let mut expected = vec![bob_id.clone(), carol_id.clone()];
    expected.sort();
    assert_eq!(added, expected, "{out}");
    for p in [&bob, &carol] {
        let _set = p
            .apps()
            .call(
                &dm,
                "set",
                Some(json!({ "key": "k", "value": "v" })),
                None,
                None,
                None,
            )
            .await
            .unwrap();
        assert!(reaches(p, &dst).await.contains(&dm));
    }
    let members = alice.orgs().get(&dst, None, None).await.map(wire).unwrap()["members"].clone();
    assert!(members.get(&dave_id).is_none(), "{members}");
    assert!(reaches(&dave, &dst).await.is_empty());
}

/// A move without members leaves the people outside the target out; the
/// wrong movers are refused on the state of the moment (a member of the
/// target, a demoted admin of it, a member removed from the source, one who
/// left it, and someone who manages no app), as is a move past the target's
/// file quota; an app in an organization of its own moves into an organization
/// its owner administers, and no other.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn wrong_movers_and_quotas_are_refused_and_an_app_of_its_own_org_moves_in() {
    let c = Cluster::start(3).await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let (bob, _b) = signed_up(&c, 1, "bob").await;
    let (carol, mut cpk) = signed_up(&c, 2, "carol").await;
    let (dave, mut d) = signed_up(&c, 0, "dave").await;
    catalog(&c, release(CHAT)).await;
    let src = new_org(&alice, "Source").await;
    let dst = new_org(&alice, "Target").await;
    join(&alice, &mut a, &src, &bob, "admin").await;
    join(&alice, &mut a, &src, &carol, "admin").await;
    join(&alice, &mut a, &src, &dave, "member").await;
    join(&alice, &mut a, &dst, &bob, "member").await;
    join(&alice, &mut a, &dst, &carol, "admin").await;
    let (bob_id, carol_id) = (id(&bob).await, id(&carol).await);
    let app = instance(&alice, Some(&src), CHAT).await;

    // Bob administers the source but is a member of the target.
    refused(
        &bob.apps()
            .app_move(&app, &dst, Some(false), None)
            .await
            .unwrap_err(),
        "only an admin or the owner of the target",
    );
    // Made its admin, then demoted again.
    set_role(&alice, &mut a, &dst, &bob_id, "admin").await;
    set_role(&alice, &mut a, &dst, &bob_id, "member").await;
    refused(
        &bob.apps()
            .app_move(&app, &dst, Some(false), None)
            .await
            .unwrap_err(),
        "only an admin or the owner of the target",
    );
    // Its admin again, but removed from the source.
    set_role(&alice, &mut a, &dst, &bob_id, "admin").await;
    let _gone = alice
        .orgs()
        .remove_member(&src, &bob_id, Some(&mut a))
        .await
        .unwrap();
    // Out of the source, the app is not theirs to see: as if missing.
    refused(
        &bob.apps()
            .app_move(&app, &dst, Some(false), None)
            .await
            .unwrap_err(),
        "404 NOT_FOUND: no such app",
    );
    // Carol administers both, then leaves the source.
    let _left = carol
        .orgs()
        .remove_member(&src, &carol_id, Some(&mut cpk))
        .await
        .map(wire)
        .unwrap();
    refused(
        &carol
            .apps()
            .app_move(&app, &dst, Some(false), None)
            .await
            .unwrap_err(),
        "404 NOT_FOUND: no such app",
    );
    // Dave, a member who manages nothing.
    refused(
        &dave
            .apps()
            .app_move(&app, &dst, Some(false), None)
            .await
            .unwrap_err(),
        "only the app's owner",
    );
    assert_eq!(
        alice.apps().get(&app).await.map(wire).unwrap()["org"],
        json!(src)
    );

    // Without members: dave, outside the target, stops reaching it.
    assert!(reaches(&dave, &src).await.contains(&app));
    let out = move_app(&alice, &mut a, &app, &dst, false).await.unwrap();
    assert_eq!(out["added"], json!([]), "{out}");
    assert_eq!(
        out["grants"],
        json!([{ "kind": "org" }]),
        "a legacy target: {out}"
    );
    assert!(!reaches(&dave, &src).await.contains(&app));
    assert!(reaches(&carol, &dst).await.contains(&app));

    // Over the target's file quota: refused, and the app stays.
    let second = instance(&alice, Some(&src), CHAT).await;
    let node = &c.nodes[0].as_ref().unwrap().node;
    for (app, bytes) in [(&second, 100), (&app, 60)] {
        let _ok = node
            .sys_write(&SystemCmd::ChargeFileBytes {
                app_id: app.clone(),
                delta: bytes,
            })
            .await
            .unwrap();
    }
    let ops = c.client(1);
    ops.use_api_key("ops-secret").await;
    let _ok = ops
        .ops()
        .quotas_set(
            typed(json!({ "maxFileBytesPerOrg": 150 })),
            Some(&harness::operator_sign),
        )
        .await
        .unwrap();
    let e = move_app(&alice, &mut a, &second, &dst, false)
        .await
        .unwrap_err();
    refused(&e, "QUOTA_EXCEEDED");
    assert_eq!(
        alice.apps().get(&second).await.map(wire).unwrap()["org"],
        json!(src)
    );

    // An instance in an organization of its own (made with it): into an
    // organization its owner administers, and not into one they are only a
    // member of, or outside.
    let mine = instance(&alice, None, CHAT).await;
    let personal = s(&alice.apps().get(&mine).await.map(wire).unwrap()["org"]);
    let out = move_app(&alice, &mut a, &mine, &dst, false).await.unwrap();
    assert_eq!(out["org"], json!(dst), "{out}");
    assert_eq!(out["from"], json!(personal), "{out}");
    let daves = instance(&dave, None, CHAT).await;
    refused(
        &move_app(&dave, &mut d, &daves, &src, false)
            .await
            .unwrap_err(),
        "only an admin or the owner of the target",
    );
    refused(
        &move_app(&dave, &mut d, &daves, &dst, false)
            .await
            .unwrap_err(),
        "only an admin or the owner of the target",
    );
}

/// How long a test waits for the cluster to settle.
const SETTLED: Duration = Duration::from_secs(8);

/// Hold every node's moves to another organization at `step` (`testing::hold_org_moves`), or let
/// them go.
fn hold_moves(c: &Cluster, step: usize, hold: bool) {
    for n in c.nodes.iter().flatten() {
        testing::hold_org_moves(&n.node.config.data_dir, step, hold);
    }
}

/// Every node reports nothing of its organizations to root, or does again.
fn hold_mirrors(c: &Cluster, hold: bool) {
    for n in c.nodes.iter().flatten() {
        testing::hold_mirror(&n.node.config.public_url, hold);
    }
}

/// Every organization ends a move its request left once it saw it this long.
fn end_moves_after(c: &Cluster, after: Duration) {
    for n in c.nodes.iter().flatten() {
        testing::end_org_moves_after(&n.node.config.data_dir, after);
    }
}

/// Waits until `moves` moves were held at `step`.
async fn held(c: &Cluster, step: usize, moves: u32) {
    harness::poll::until(SETTLED, "the moves are held", || {
        let nodes = c.nodes.iter().flatten();
        let held = nodes.map(|n| testing::parked_org_moves(&n.node.config.data_dir, step));
        held.sum::<u32>() == moves
    })
    .await;
}

/// The organizations of `orgs` whose own group holds `app`, and the one root names.
fn held_by(c: &Cluster, app: &str, orgs: &[&str]) -> (Vec<usize>, Option<usize>) {
    let node = &c.nodes[0].as_ref().unwrap().node;
    let own = (0..orgs.len())
        .filter(|i| node.tenant_app_org(orgs[*i], app).as_deref() == Some(orgs[*i]))
        .collect();
    let root = node.sys(|s| s.apps.records.get(app).map(|a| a.org.clone()));
    (own, root.and_then(|r| orgs.iter().position(|o| *o == r)))
}

/// An app of `org` holding `k = v`.
async fn with_data(by: &Client, org: &str) -> String {
    let app = instance(by, Some(org), CHAT).await;
    let args = Some(json!({ "key": "k", "value": "v" }));
    let _set = (by.apps().call(&app, "set", args, None, None, None).await).unwrap();
    app
}

/// What `by` reads of the app's data.
async fn data(by: &Client, app: &str) -> Result<Value, Error> {
    let strong = Some(ViewsRequestConsistency::Strong);
    let read = by
        .apps()
        .view(app, "get", Some(json!({ "key": "k" })), strong, None);
    read.await.map(|v| v.result)
}

/// Alice, with an app `k = v` in an organization of hers and another one to move it to.
struct Mover {
    alice: Arc<Client>,
    pk: SoftAuthenticator,
    src: String,
    dst: String,
    app: String,
}

async fn mover(c: &Cluster) -> Mover {
    let (alice, pk) = signed_up(c, 0, "alice").await;
    catalog(c, release(CHAT)).await;
    let src = new_org(&alice, "Source").await;
    let dst = new_org(&alice, "Target").await;
    let app = with_data(&alice, &src).await;
    Mover {
        alice: Arc::new(alice),
        pk,
        src,
        dst,
        app,
    }
}

type Moving = tokio::task::JoinHandle<Result<Value, Error>>;

impl Mover {
    /// Starts a move of the app to `to` beside the test.
    fn start(&mut self, to: &str, bring: bool) -> Moving {
        let (alice, mut pk) = (Arc::clone(&self.alice), self.pk.split());
        let (app, to) = (self.app.clone(), to.to_owned());
        tokio::spawn(async move { move_app(&alice, &mut pk, &app, &to, bring).await })
    }

    fn held_by(&self, c: &Cluster) -> (Vec<usize>, Option<usize>) {
        held_by(c, &self.app, &[&self.src, &self.dst])
    }

    /// Waits until the app is in the source (0) or the target (1) alone, for root too, its data
    /// with it.
    async fn is_whole_in(&self, c: &Cluster, org: usize) {
        harness::poll::until(SETTLED, "the app is in one organization", || {
            self.held_by(c) == (vec![org], Some(org))
        })
        .await;
        let read = harness::poll::eventually(SETTLED, "its data", || data(&self.alice, &self.app));
        assert_eq!(read.await, json!("v"));
    }

    /// The app, deleted, is in neither organization, over several passes of their leaders.
    async fn stays_deleted(&self, c: &Cluster) {
        for _ in 0..12 {
            tokio::time::sleep(Duration::from_millis(250)).await;
            assert_eq!(self.held_by(c), (vec![], None));
        }
    }
}

/// Outbound calls are not turned off between the two organizations, where the app is in neither;
/// they are once it landed.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn outbound_calls_are_turned_off_once_an_app_let_go_landed() {
    let c = Cluster::start(3).await;
    let mut m = mover(&c).await;
    let node = &c.nodes[0].as_ref().unwrap().node;
    let (dst, app) = (m.dst.clone(), m.app.clone());
    let off = || node.sys(|s| s.apps.records[&app].egress_off);
    hold_moves(&c, 2, true);
    let moving = m.start(&dst, false);
    held(&c, 2, 1).await;
    let turned = m
        .alice
        .apps()
        .set_egress(&app, false, Some(&mut m.pk))
        .await;
    refused(&turned.unwrap_err(), "503");
    hold_moves(&c, 2, false);
    let _moved = moving.await.unwrap().unwrap();
    m.is_whole_in(&c, 1).await;
    assert!(!off());
    let turned = m.alice.apps().set_egress(&app, false, Some(&mut m.pk));
    let _ok = turned.await.unwrap();
    harness::poll::until(SETTLED, "they are off", off).await;
    m.is_whole_in(&c, 1).await;
}

/// A move goes on when its caller leaves.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_move_ends_though_its_caller_left() {
    let c = Cluster::start(3).await;
    let mut m = mover(&c).await;
    hold_moves(&c, 1, true);
    let dst = m.dst.clone();
    let moving = m.start(&dst, false);
    held(&c, 1, 1).await;
    moving.abort();
    let _left = moving.await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    hold_moves(&c, 1, false);
    m.is_whole_in(&c, 1).await;
}

/// The node that runs a move stops once `step` was reached. The app is never gone for root, and the
/// target ends the move: in the source before it let the app go, in the target after.
async fn a_node_stops_while_it_moves_an_app(step: usize, ends_in: usize) {
    let mut c = Cluster::start(3).await;
    let mut m = mover(&c).await;
    end_moves_after(&c, Duration::from_secs(4));
    hold_moves(&c, step, true);
    let dst = m.dst.clone();
    let moving = m.start(&dst, false);
    held(&c, step, 1).await;
    let runs =
        |n: &calimero_node::Running| testing::parked_org_moves(&n.node.config.data_dir, step) == 1;
    let on = c
        .nodes
        .iter()
        .position(|n| n.as_ref().is_some_and(runs))
        .unwrap();
    // Root is brought level with both organizations a few times meanwhile.
    for _ in 0..8 {
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert_eq!(
            m.held_by(&c),
            (
                (step == 1).then_some(0).into_iter().collect(),
                Some(ends_in)
            )
        );
    }
    c.stop(on).await;
    moving.abort();
    let up = (0..3).find(|i| *i != on).unwrap();
    let alice = c.client(up);
    let _session = alice.sign_in(&mut m.pk).await.unwrap();
    m.alice = Arc::new(alice);
    let node = &c.nodes[up].as_ref().unwrap().node;
    let orgs = [&m.src, &m.dst];
    harness::poll::until(Duration::from_secs(15), "the target ends the move", || {
        assert!(
            node.sys(|s| s.apps.records.contains_key(&m.app)),
            "root keeps the app"
        );
        let holds = |org: &String| node.tenant_app_org(org, &m.app).is_some();
        holds(orgs[ends_in]) && !holds(orgs[1 - ends_in])
    })
    .await;
    let read = harness::poll::eventually(SETTLED, "its data", || data(&m.alice, &m.app));
    assert_eq!(read.await, json!("v"));
    let _ok = m.alice.apps().delete(&m.app).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_stays_when_its_node_stops_before_the_source_let_it_go() {
    a_node_stops_while_it_moves_an_app(1, 0).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_lands_when_its_node_stops_after_the_source_let_it_go() {
    a_node_stops_while_it_moves_an_app(2, 1).await;
}

/// Another node leads `org`'s own group, for every node.
async fn change_leader(c: &Cluster, org: &str) {
    let node = |i: usize| &c.nodes[i].as_ref().unwrap().node;
    let leader = |i: usize| node(i).tenant_status(org).and_then(|s| s.leader);
    harness::poll::until(SETTLED, "a leader", || leader(0).is_some()).await;
    let old = leader(0).unwrap();
    let group = node(usize::try_from(old - 1).unwrap()).tenant_replica(org);
    let group = group.unwrap();
    let next = || {
        let now = leader(0);
        now.is_some_and(|n| n != old) && (1..3).all(|i| leader(i) == now)
    };
    // A voter slow to take the lead may lose it to an election, which the old leader can win.
    harness::poll::eventually(SETTLED, "the next leader", || async {
        if !next() {
            let soon = calimero_log::testing::soon();
            let term = group.transfer_leader(old % 3 + 1, soon).await;
            let term = term.map_err(|e| e.to_string())?;
            let led = group.led_by_another(term, soon).await;
            let _by = led.map_err(|e| e.to_string())?;
        }
        next().then_some(()).ok_or_else(|| "not yet".to_owned())
    })
    .await;
}

/// A new leader of the source or of the target, at any step, changes nothing of a move.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_move_goes_on_under_new_leaders() {
    let c = Cluster::start(3).await;
    let mut m = mover(&c).await;
    for step in 0..3 {
        for of_target in [false, true] {
            hold_moves(&c, step, true);
            let dst = m.dst.clone();
            let moving = m.start(&dst, false);
            held(&c, step, 1).await;
            change_leader(&c, if of_target { &m.dst } else { &m.src }).await;
            hold_moves(&c, step, false);
            assert_eq!(moving.await.unwrap().unwrap()["org"], json!(dst));
            m.is_whole_in(&c, 1).await;
            std::mem::swap(&mut m.src, &mut m.dst);
        }
    }
}

/// A slow move the target ends beside its request ends once, under a new leader of either
/// organization too, and the request answers what happened; a move of the app sent meanwhile is
/// told that one is under way.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_slow_move_ended_beside_its_request_ends_once() {
    let c = Cluster::start(3).await;
    let mut m = mover(&c).await;
    for new_leader_of in [None, Some(0), Some(1)] {
        for (step, ends_in) in [(1, 0), (2, 1)] {
            let dst = m.dst.clone();
            end_moves_after(&c, Duration::from_secs(60));
            hold_moves(&c, step, true);
            let moving = m.start(&dst, false);
            held(&c, step, 1).await;
            refused(
                &m.start(&dst, false).await.unwrap().unwrap_err(),
                "still under way",
            );
            if let Some(org) = new_leader_of {
                change_leader(&c, [&m.src, &m.dst][org]).await;
            }
            let node = &c.nodes[0].as_ref().unwrap().node;
            let epoch = || node.sys(|s| s.apps.records[&m.app].replicas_epoch);
            let before = epoch();
            end_moves_after(&c, Duration::ZERO);
            // Raised as the source keeps the app, and as it lands.
            harness::poll::until(SETTLED, "the move ended", || epoch() != before).await;
            m.is_whole_in(&c, ends_in).await;
            hold_moves(&c, step, false);
            let answer = moving.await.unwrap();
            if ends_in == 0 {
                refused(&answer.unwrap_err(), "send the move again");
            } else {
                assert_eq!(answer.unwrap()["org"], json!(dst));
            }
            m.is_whole_in(&c, ends_in).await;
            if ends_in == 1 {
                std::mem::swap(&mut m.src, &mut m.dst);
            }
        }
    }
}

/// Neither organization is deleted under a move that waits, and the app lands. Once the app is the
/// target's, the source may go, and the app stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn neither_side_of_a_move_is_deleted_under_it() {
    let c = Cluster::start(3).await;
    let mut m = mover(&c).await;
    end_moves_after(&c, Duration::from_secs(60));
    hold_moves(&c, 1, true);
    hold_moves(&c, 2, true);
    let dst = m.dst.clone();
    let moving = m.start(&dst, false);
    held(&c, 1, 1).await;
    for org in [&m.src, &m.dst] {
        let deleted = m.alice.orgs().delete(org, Some(&mut m.pk)).await;
        refused(&deleted.unwrap_err(), "moving into or out of");
    }
    hold_moves(&c, 1, false);
    held(&c, 2, 1).await;
    let deleted = m.alice.orgs().delete(&m.dst, Some(&mut m.pk)).await;
    refused(&deleted.unwrap_err(), "moving into or out of");
    let gone = m.alice.orgs().delete(&m.src, Some(&mut m.pk));
    let _gone = gone.await.unwrap();
    // The target ends it with nobody left to ask but root.
    end_moves_after(&c, Duration::ZERO);
    m.is_whole_in(&c, 1).await;
    hold_moves(&c, 2, false);
    assert_eq!(moving.await.unwrap().unwrap()["org"], json!(dst));
    m.is_whole_in(&c, 1).await;
}

/// A move root does not name yet is not let go by its source: the app stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_stays_while_root_does_not_name_its_move() {
    let c = Cluster::start(3).await;
    let mut m = mover(&c).await;
    hold_mirrors(&c, true);
    let dst = m.dst.clone();
    let moving = m.start(&dst, false).await.unwrap();
    refused(&moving.unwrap_err(), "did not complete");
    hold_mirrors(&c, false);
    m.is_whole_in(&c, 0).await;
    let _moved = m.start(&dst, false).await.unwrap().unwrap();
    m.is_whole_in(&c, 1).await;
}

/// An app its source let go lands only once root names the target for it: until then the source's
/// deletion would take it along.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_lands_once_root_names_its_target() {
    let c = Cluster::start(3).await;
    let mut m = mover(&c).await;
    hold_moves(&c, 1, true);
    let dst = m.dst.clone();
    let moving = m.start(&dst, false);
    held(&c, 1, 1).await;
    hold_mirrors(&c, true);
    hold_moves(&c, 1, false);
    let waits = moving.await.unwrap().unwrap_err();
    assert_eq!(waits.code(), Some("UNAVAILABLE"), "{waits}");
    assert_eq!(m.held_by(&c), (vec![], Some(0)));
    let deleted = m.alice.orgs().delete(&m.src, Some(&mut m.pk)).await;
    refused(&deleted.unwrap_err(), "moving into or out of");
    end_moves_after(&c, Duration::ZERO);
    hold_mirrors(&c, false);
    m.is_whole_in(&c, 1).await;
}

/// A node whose copy of the target's group is behind, or that cannot ask its leader, reports none
/// of its apps as gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_behind_reports_no_app_as_gone() {
    let c = Cluster::start(3).await;
    let mut m = mover(&c).await;
    let node = |i: usize| &c.nodes[i].as_ref().unwrap().node;
    let leads = |i: &usize| node(*i).leads_org(&m.dst);
    harness::poll::until(SETTLED, "the target leads", || (0..3).any(|i| leads(&i))).await;
    // Alice's requests go to node 0.
    let behind = (1..3).find(|i| !leads(i)).unwrap();
    let group = node(behind).sys(|s| s.tenant_groups[&m.dst]);
    testing::hold_raft(&c.urls[behind], group, true);
    hold_moves(&c, 2, true);
    let dst = m.dst.clone();
    let moving = m.start(&dst, false);
    held(&c, 2, 1).await;
    harness::poll::until(SETTLED, "the node behind sees root name the target", || {
        node(behind).sys(|s| s.apps.records[&m.app].org == m.dst)
    })
    .await;
    // Its copy stays behind; then no leader answers; then it catches up.
    for hold in [Some(false), Some(true), None] {
        for (i, url) in c.urls.iter().enumerate() {
            let held = hold.is_some_and(|others| others || i == behind);
            testing::hold_raft(url, group, held);
        }
        node(behind).report_org(&m.dst).await;
        assert!(node(behind).sys(|s| s.apps.records.contains_key(&m.app)));
    }
    hold_moves(&c, 2, false);
    let _moved = moving.await.unwrap().unwrap();
    m.is_whole_in(&c, 1).await;
}

/// An app that moved away and came back is gone once it is deleted.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_that_came_back_stays_deleted() {
    let c = Cluster::start(3).await;
    let mut m = mover(&c).await;
    for to in [m.dst.clone(), m.src.clone()] {
        let _moved = m.start(&to, false).await.unwrap().unwrap();
    }
    m.is_whole_in(&c, 0).await;
    let _ok = m.alice.apps().delete(&m.app).await.unwrap();
    m.stays_deleted(&c).await;
}

/// A node whose copy of the target stopped after it was confirmed reports nothing once another
/// report came between, however long it took: the app that landed meanwhile stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_report_confirmed_before_another_one_removes_no_app() {
    let c = Cluster::start(3).await;
    let mut m = mover(&c).await;
    let node = |i: usize| &c.nodes[i].as_ref().unwrap().node;
    change_leader(&c, &m.dst).await;
    let behind = (1..3).find(|i| !node(*i).leads_org(&m.dst)).unwrap();
    let group = node(behind).sys(|s| s.tenant_groups[&m.dst]);
    let dir = node(behind).config.data_dir.clone();
    // It has something to report, and is held with its copy confirmed.
    hold_mirrors(&c, true);
    let named = |s: &calimero_node::system::SystemState| s.orgs.records[&m.dst].name.clone();
    let _ok = (m
        .alice
        .orgs()
        .rename(&m.dst, "Renamed", Some(&mut m.pk))
        .await)
        .unwrap();
    harness::poll::until(SETTLED, "its copy has it", || {
        (node(behind).org_of(&m.dst)).is_some_and(|o| o.name == "Renamed")
    })
    .await;
    testing::hold_confirmed_mirrors(&dir, &m.dst, true);
    testing::hold_mirror(&c.urls[behind], false);
    let started = tokio::time::Instant::now();
    let reporting = tokio::spawn({
        let (n, org) = (Arc::clone(node(behind)), m.dst.clone());
        async move { n.report_org(&org).await }
    });
    harness::poll::until(SETTLED, "the report is held", || {
        testing::parked_mirrors(&dir, &m.dst) > 0
    })
    .await;
    hold_mirrors(&c, false);
    harness::poll::until(SETTLED, "another node reports it", || {
        node(0).sys(named) == "Renamed"
    })
    .await;
    calimero_log::testing::hold_apply(&dir, group);
    let dst = m.dst.clone();
    let _moved = m.start(&dst, false).await.unwrap().unwrap();
    assert_eq!(node(behind).tenant_app_org(&dst, &m.app), None);
    tokio::time::sleep_until(started + calimero_node::node::SYSTEM_WRITE_TIMEOUT).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    testing::hold_confirmed_mirrors(&dir, &m.dst, false);
    reporting.await.unwrap();
    for n in c.nodes.iter().flatten() {
        assert!(n.node.sys(|s| s.apps.records.contains_key(&m.app)));
    }
    calimero_log::testing::release_apply(&dir, group);
    m.is_whole_in(&c, 1).await;
}

/// A source without a majority holds up no other move into the same target.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_source_that_does_not_answer_holds_up_no_other_move() {
    let c = Cluster::start(3).await;
    let mut m = mover(&c).await;
    end_moves_after(&c, Duration::from_secs(60));
    let mut other = new_org(&m.alice, "Other").await;
    let mut second = with_data(&m.alice, &other).await;
    // The silent source's app comes first in the target's order.
    if second < m.app {
        std::mem::swap(&mut second, &mut m.app);
        std::mem::swap(&mut other, &mut m.src);
    }
    hold_moves(&c, 1, true);
    let dst = m.dst.clone();
    let first = m.start(&dst, false);
    held(&c, 1, 1).await;
    let app = std::mem::replace(&mut m.app, second.clone());
    let next = m.start(&dst, false);
    held(&c, 1, 2).await;
    let node = &c.nodes[0].as_ref().unwrap().node;
    let waits = |app: &str| {
        node.sys(|s| {
            let target = &s.orgs.records[&dst];
            target.arriving.values().any(|waiting| waiting == app)
        })
    };
    harness::poll::until(SETTLED, "root names both", || waits(&app) && waits(&second)).await;
    let silent = node.sys(|s| s.tenant_groups[&m.src]);
    for url in &c.urls {
        testing::hold_raft(url, silent, true);
    }
    end_moves_after(&c, Duration::ZERO);
    harness::poll::until(Duration::from_secs(30), "the other move ended", || {
        !waits(&second)
    })
    .await;
    assert!(waits(&app));
    for url in &c.urls {
        testing::hold_raft(url, silent, false);
    }
    harness::poll::until(Duration::from_secs(30), "the first ends too", || {
        !waits(&app)
    })
    .await;
    hold_moves(&c, 1, false);
    for moving in [first, next] {
        refused(&moving.await.unwrap().unwrap_err(), "send the move again");
    }
}

/// An app root was handed lands whatever became of its source since, here one that does not answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_root_was_handed_lands_without_asking_its_source() {
    let c = Cluster::start(3).await;
    let mut m = mover(&c).await;
    let node = &c.nodes[0].as_ref().unwrap().node;
    hold_moves(&c, 2, true);
    let dst = m.dst.clone();
    let moving = m.start(&dst, false);
    held(&c, 2, 1).await;
    harness::poll::until(SETTLED, "root names the target", || {
        m.held_by(&c) == (vec![], Some(1))
    })
    .await;
    let silent = node.sys(|s| s.tenant_groups[&m.src]);
    for url in &c.urls {
        testing::hold_raft(url, silent, true);
    }
    end_moves_after(&c, Duration::ZERO);
    m.is_whole_in(&c, 1).await;
    for url in &c.urls {
        testing::hold_raft(url, silent, false);
    }
    hold_moves(&c, 2, false);
    let _moved = moving.await.unwrap().unwrap();
}

/// An app root holds no record of is not let go: root could hand it to nobody. It stays, and the
/// target is not held up.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_root_does_not_know_stays() {
    let c = Cluster::start(3).await;
    let mut m = mover(&c).await;
    let node = &c.nodes[0].as_ref().unwrap().node;
    testing::hold_mirror(&m.src, true);
    let unheard = node.sys(|s| SystemCmd::MirrorTenant {
        org: m.src.clone(),
        group: s.tenant_groups[&m.src],
        base: s.mirrored[&m.src],
        through: s.mirrored[&m.src],
        records: vec![TenantRecord::App {
            id: m.app.clone(),
            record: None,
            moved_to: None,
        }],
    });
    let _ok = node.sys_write(&unheard).await.unwrap();
    assert_eq!(m.held_by(&c), (vec![0], None));
    let dst = m.dst.clone();
    let moving = m.start(&dst, false).await.unwrap();
    refused(&moving.unwrap_err(), "did not complete");
    assert_eq!(m.held_by(&c), (vec![0], None));
    let waits = || node.sys(|s| !s.orgs.records[&dst].arriving.is_empty());
    harness::poll::until(SETTLED, "the move ended", || !waits()).await;
    let _ok = (m.alice.orgs().delete(&dst, Some(&mut m.pk)).await).unwrap();
    testing::hold_mirror(&m.src, false);
    harness::poll::until(SETTLED, "root knows it", || {
        m.held_by(&c) == (vec![0], Some(0))
    })
    .await;
}

/// Between its source and its target an app answers nobody, on any node, before root names the
/// target and after; it answers again once it landed.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_on_its_way_answers_nobody() {
    let c = Cluster::start(3).await;
    let mut m = mover(&c).await;
    end_moves_after(&c, Duration::from_secs(60));
    let mut clients = Vec::new();
    for i in 0..3 {
        let alice = c.client(i);
        let _session = alice.sign_in(&mut m.pk).await.unwrap();
        clients.push(alice);
    }
    hold_moves(&c, 1, true);
    hold_moves(&c, 2, true);
    let dst = m.dst.clone();
    let moving = m.start(&dst, false);
    held(&c, 1, 1).await;
    let arriving = |s: &calimero_node::system::SystemState| {
        s.orgs.records[&dst].arriving.values().any(|a| *a == m.app)
    };
    let node = &c.nodes[0].as_ref().unwrap().node;
    harness::poll::until(SETTLED, "root names the move", || node.sys(arriving)).await;
    testing::hold_mirror(&m.src, true);
    hold_moves(&c, 1, false);
    held(&c, 2, 1).await;
    for named in [0, 1] {
        testing::hold_mirror(&m.src, named == 0);
        harness::poll::until(SETTLED, "it is on its way", || {
            m.held_by(&c) == (vec![], Some(named))
        })
        .await;
        // Side by side: the client repeats what is refused for now.
        let asked = clients.iter().map(|alice| async {
            let args = Some(json!({ "key": "k", "value": "w" }));
            let apps = alice.apps();
            let set = apps.call(&m.app, "set", args, None, None, None);
            let (read, set) = tokio::join!(data(alice, &m.app), set);
            read.is_err() && set.is_err()
        });
        let refused = futures_util::future::join_all(asked).await;
        assert_eq!(refused, [true; 3], "root names {named}");
    }
    hold_moves(&c, 2, false);
    let _moved = moving.await.unwrap().unwrap();
    m.is_whole_in(&c, 1).await;
}

/// While a node of an earlier release runs, whose log takes an app as it was read before the move,
/// this release moves none: the app stays as it is, and moves once the cluster is raised.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_moves_once_every_node_makes_its_source_decide() {
    let c = Cluster::start_with(3, |cfg| {
        testing::advertise_cluster_version(&cfg.public_url, Some("1.0.13"));
    })
    .await;
    let mut m = mover(&c).await;
    let dst = m.dst.clone();
    let moved = m.start(&dst, false).await.unwrap();
    refused(&moved.unwrap_err(), "FEATURE_NOT_ACTIVE");
    m.is_whole_in(&c, 0).await;
    let nodes = c.nodes.iter().flatten().map(|n| Arc::clone(&n.node));
    raise_to_this_build(&nodes.collect::<Vec<_>>(), 0).await;
    let _moved = m.start(&dst, false).await.unwrap().unwrap();
    m.is_whole_in(&c, 1).await;
}
