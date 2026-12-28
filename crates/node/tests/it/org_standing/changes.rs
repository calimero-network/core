//! Changes and upgrade runs that rest on an organization, made while something else about it
//! changes: each is judged on it as it is then, and what could not be judged leaves nothing done.

use calimero_client::Passkey;
use calimero_node::node::ViewRequest;
use calimero_node::system::tenant_sync::RootRecord;
use calimero_node::system::{encode_cmd, output, SystemCmd};

use super::*;

/// The cluster version before [`Feature::CarriedStandings`].
const NO_STANDINGS: Option<&str> = Some(BEFORE_STANDINGS);
const BEFORE_STANDINGS: &str = "1.0.13"; // the last one before it

/// The three releases: 0.3.0 runs the code of 0.2.0, as a release that changes only its
/// frontend or its declarations does.
fn same_code_release(version: &str) -> Vec<u8> {
    let of = if version == "0.3.0" { "0.2.0" } else { version };
    let mut wasm = crate::common::component("fixture-kv");
    wasm.extend([0, 1 + of.len() as u8, of.len() as u8]);
    wasm.extend(of.as_bytes());
    crate::cluster::mpk("com.test.kv", version, &wasm, &publisher_key())
}

fn status_of(e: Error) -> u16 {
    match e {
        Error::Api { status, .. } => status,
        other => panic!("not an API refusal: {other}"),
    }
}

impl Placed {
    /// A change of the organization that concerns nobody here: a node held before it is behind.
    pub(super) async fn unrelated_change(&self, name: &str) {
        let invite = calimero_client::types::TeamJoin::Invite;
        let made = self.alice.orgs().team_create(&self.org, name, invite, None);
        let _made = made.await.unwrap();
    }

    /// Alice through node `i`.
    pub(super) async fn alice_at(&self, i: usize) -> Client {
        let at = self.c.client(i);
        at.use_session(self.alice.session().await.unwrap()).await;
        at
    }

    /// `versions` published in the app's organization, and 0.2.0, which a run of `runs_in` moves
    /// its apps to, in that one.
    async fn publish_for_run(&self, runs_in: &str, versions: &[&str]) {
        let theirs = (runs_in != self.org).then_some(("0.2.0", runs_in));
        let own = versions.iter().map(|v| (*v, self.org.as_str()));
        for (version, org) in own.chain(theirs) {
            let up = self.alice.packages().upload(release(version), Some(org));
            let _package = up.await.unwrap();
        }
    }

    pub(super) async fn app_of(&self, version: &str, org: &str) -> String {
        let app = json!({
            "name": "a", "package": "com.test.kv", "version": version, "org": org,
        });
        self.alice.apps().create(typed(app)).await.unwrap().app_id
    }

    /// The code app `app`'s own group runs, whatever the directory names: as the copy that applied
    /// the most has it, which holds every answered upgrade.
    fn runs_code(&self, app: &str) -> Option<String> {
        let copies = (0..3).filter_map(|i| self.node(i).hosted(app));
        let latest = copies.max_by_key(|g| g.status().applied).unwrap();
        latest.read_local(|m, _| m.state.bundle.clone())
    }
}

/// Somebody signed up beside Alice and Bob, through node `i`.
async fn carol(p: &Placed, i: usize) -> (Client, SoftAuthenticator, String) {
    let (carol, pk) = signed_up(&p.c, i, "carol").await;
    let id = id_of(&carol.auth().me().await.map(wire).unwrap(), "accountId");
    (carol, pk, id)
}

/// A run judges each app as it is when its turn comes, not as it was when the run began: below
/// the cluster version of whole undos one undone meanwhile runs the release's code again.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_run_moves_an_app_undone_before_its_turn_again() {
    run_over_an_app_undone_before_its_turn("1.0.13", true).await;
}

/// ... and from it one undone meanwhile stays on its old code, and failed in the run.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_run_leaves_an_app_undone_before_its_turn() {
    run_over_an_app_undone_before_its_turn(Feature::WholeUndos.since(), false).await;
}

async fn run_over_an_app_undone_before_its_turn(version: &str, moves: bool) {
    let brief = |cfg: &mut calimero_node::Config| {
        calimero_node::testing::advertise_cluster_version(&cfg.public_url, Some(version));
        cfg.read_wait = Duration::from_secs(1);
    };
    let mut p = Placed::start_with(brief, 0, "fixture-kv", Reach::Org, "member").await;
    let publisher = shared_org(&p.alice, &mut p.a, &p.bob).await;
    for (version, org) in [
        ("0.1.0", &p.org),
        ("0.2.0", &p.org),
        ("0.3.0", &p.org),
        ("0.3.0", &publisher),
    ] {
        let up = p.alice.packages();
        let up = up.upload(same_code_release(version), Some(org));
        let _package = up.await.unwrap();
    }
    let undone = p.app_of("0.1.0", &p.org).await;
    let old = p.runs_code(&undone);
    let to = typed(json!({ "version": "0.2.0" }));
    let up = p.alice.apps().upgrade(&undone, to, Some(&mut p.a)).await;
    let _up = up.unwrap();
    let new = p.runs_code(&undone);
    assert_ne!(old, new);
    bind_publisher(&p.alice, &mut p.a, &publisher).await;

    let at = p.alice_at(p.behind).await;
    let held = p.hold_org(p.behind);
    p.unrelated_change("Late").await;
    let orgs = at.orgs();
    let run = orgs.publisher_upgrade(
        &publisher,
        "com.test.kv",
        "0.3.0",
        None,
        None,
        Some(&mut p.a),
    );
    let run = id_of(&run.await.map(wire).unwrap(), "runId");
    until(EVENTUALLY, "a pass found this node behind", || {
        p.node(p.behind).run_passes() > 0
    })
    .await;
    let _undo = p
        .alice
        .apps()
        .undo(&undone, None, None, Some(&mut p.a))
        .await
        .unwrap();
    until(EVENTUALLY, "the app is back on its old code", || {
        p.runs_code(&undone) == old
    })
    .await;
    drop(held);
    let run = run_when(&p, &publisher, &run, "the run finished", |r| r.finished).await;
    assert_eq!(run.done.contains(&undone), moves, "{run:?}");
    assert_eq!(run.failed.contains_key(&undone), !moves, "{run:?}");
    assert_eq!(p.runs_code(&undone), if moves { new } else { old });
}

/// The same of an app given away meanwhile: one whose new owner may not use the release never
/// runs it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_run_leaves_an_app_given_away_before_its_turn() {
    let brief = |cfg: &mut calimero_node::Config| cfg.read_wait = Duration::from_secs(1);
    let mut p = Placed::start_with(brief, 0, "fixture-kv", Reach::Org, "member").await;
    let (carol, _pk, carol_id) = carol(&p, p.entry).await;
    let elsewhere = shared_org(&p.alice, &mut p.a, &carol).await;
    let (apps, publisher, run, held) = run_behind(&mut p, 1, Duration::from_secs(60)).await;
    let given_away = &apps[0];
    until(EVENTUALLY, "a pass found this node behind", || {
        p.node(p.behind).run_passes() > 0
    })
    .await;
    let old = p.runs_code(given_away);
    let at = p.alice.apps();
    let _moved = at
        .app_move(given_away, &elsewhere, Some(false), Some(&mut p.a))
        .await
        .unwrap();
    at.transfer(given_away, &carol_id, None, Some(&mut p.a))
        .await
        .unwrap();
    drop(held);
    let run = run_when(&p, &publisher, &run, "the run finished", |r| r.finished).await;
    assert!(run.failed.contains_key(given_away), "{run:?}");
    assert_eq!(p.runs_code(given_away), old, "ran before it was refused");
}

/// Whoever installed a package first manages its origins only while an organization the package
/// serves still has them: removed there, they manage and install nothing more, whatever root's
/// mirror of it says.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_removed_first_installer_manages_and_installs_nothing() {
    let mut p = Placed::start(0, "fixture-kv", Reach::Org, "admin").await;
    let mut b = SoftAuthenticator::new("localhost", crate::harness::ORIGIN);
    std::mem::swap(&mut b, &mut p.b);
    let (kv, on) = ("com.test.kv", "https://kv.example.com");
    let up = p.bob.packages().upload(release("0.1.0"), Some(&p.org));
    let _package = up.await.unwrap();
    let packages = p.bob.packages();
    let added = packages.origins_add(kv, on, None, None, Some(&mut b)).await;
    assert!(added.is_ok(), "in the organization: {:?}", added.err());

    p.hold_mirrors(true);
    p.remove().await;
    let bob = || p.bob.packages();
    let answers = [
        bob()
            .origins_list(kv, None, None)
            .await
            .err()
            .map(status_of),
        bob()
            .origins_add(kv, "https://other.example.com", None, None, Some(&mut b))
            .await
            .err()
            .map(status_of),
        bob()
            .origins_remove(kv, on, Some(&mut b))
            .await
            .err()
            .map(status_of),
        bob()
            .upload(release("0.2.0"), Some(&p.org))
            .await
            .err()
            .map(status_of),
        bob()
            .version_uninstall(kv, "0.1.0")
            .await
            .err()
            .map(status_of),
        bob().uninstall(kv).await.err().map(status_of),
    ];
    let root = p.node(p.c.system_leader());
    let mirrored = root.sys(|s| s.orgs.records[&p.org].role(&p.bob_id).is_some());
    p.hold_mirrors(false);
    assert!(mirrored, "root still has Bob in it");
    let refused = [403, 403, 403, 404, 400, 400].map(Some);
    assert_eq!(answers, refused);
}

/// An uninstall of a whole package takes no release its installer may no longer use: it waits
/// until root's mirror shows that, and for an organization its node is behind.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_uninstall_leaves_the_release_of_an_organization_left() {
    let mut p = Placed::start(0, "fixture-kv", Reach::Org, "admin").await;
    let other = shared_org(&p.alice, &mut p.a, &p.bob).await;
    let kv = "com.test.kv";
    for (version, org) in [("0.1.0", &p.org), ("0.2.0", &other)] {
        let up = p.bob.packages().upload(release(version), Some(org)).await;
        let _package = up.unwrap();
    }
    let root = Arc::clone(p.node(p.c.system_leader()));
    let kept = || -> Vec<String> {
        root.sys(|s| {
            let package = s.packages.records.get(kv).unwrap();
            package.versions.keys().cloned().collect()
        })
    };
    let held = p.hold_org(p.entry);
    p.unrelated_change("Late").await;
    let behind = p.bob.packages().uninstall(kv).await;
    drop(held);
    assert_eq!(behind.err().map(status_of), Some(503));

    p.hold_mirrors(true);
    p.remove().await;
    let early = p.bob.packages().uninstall(kv).await;
    let left = kept();
    p.hold_mirrors(false);
    assert_eq!(early.err().map(status_of), Some(503));
    assert_eq!(left, ["0.1.0", "0.2.0"]);
    until(EVENTUALLY, "root shows the removal", || {
        (0..3).all(|i| {
            p.node(i)
                .sys(|s| s.orgs.records[&p.org].role(&p.bob_id).is_none())
        })
    })
    .await;
    let _gone = p.bob.packages().uninstall(kv).await.unwrap();
    assert_eq!(kept(), ["0.1.0"]);
}

/// A change refused because its node is behind leaves the person's approval as it was: sent
/// again with the same one, it is made.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_change_refused_for_a_node_behind_leaves_its_approval_unused() {
    let mut p = Placed::start(0, "fixture-kv", Reach::Org, "admin").await;
    publish(&mut p).await;
    let app = p.app_of("0.1.0", &p.org).await;
    let at = p.c.client(p.behind);
    let _s = at.sign_in(&mut p.b).await.unwrap();
    let path = format!("apps/{app}/origins");
    let add = |confirm: Value| {
        let mut body = json!({ "origin": "https://app.example.com" });
        if !confirm.is_null() {
            body["confirm"] = confirm;
        }
        let req = Request::new(Method::POST, path.clone()).json(body);
        let at = &at;
        async move {
            let made: Result<Value, Error> = at.transport().json(req).await;
            made
        }
    };
    let asked = add(Value::Null).await.unwrap_err();
    assert_eq!(asked.code(), Some("CONFIRM_REQUIRED"), "{asked}");
    let details = asked.details().unwrap();
    let challenge = details["challenge"].as_str().unwrap();
    let signed = p.b.get(&calimero_identity::from_b64url(challenge).unwrap());
    let confirm = json!({ "challengeId": details["challengeId"], "assertion": signed });

    let node = Arc::clone(p.node(p.behind));
    // Behind from the standing on: the route itself is judged before that.
    node.lag_next_standing();
    let behind = add(confirm.clone()).await.unwrap_err();
    assert_eq!(status_of(behind), 503);
    let made = add(confirm).await;
    assert!(made.is_ok(), "with the same approval: {:?}", made.err());
}

/// A stranger is told nothing of an app or a package: what they may not reach answers as what
/// does not exist, on a node that is behind too.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn what_a_stranger_may_not_reach_answers_as_missing() {
    let mut p = Placed::start(0, "fixture-kv", Reach::Org, "member").await;
    publish(&mut p).await;
    let (carol, mut pk, _id) = carol(&p, p.behind).await;
    let mut ask = async |app: &str, package: &str| {
        let key = json!({ "label": "ci", "upgrades": { "app": app } });
        let key = carol.auth().apikey_create(typed(key), Some(&mut pk)).await;
        let origins = carol.packages().origins_list(package, None, None).await;
        [
            key.map(drop).unwrap_err().to_string(),
            origins.map(drop).unwrap_err().to_string(),
        ]
    };
    let missing = ask(&"0".repeat(64), "com.test.missing").await;
    assert!(missing.iter().all(|e| e.starts_with("404")), "{missing:?}");
    assert_eq!(ask(&p.app, "com.test.kv").await, missing);
    let held = p.hold_org(p.behind);
    p.unrelated_change("Late").await;
    assert_eq!(ask(&p.app, "com.test.kv").await, missing, "behind");
    drop(held);
}

/// An app gone from this node's own copy of its organization is not judged by that organization
/// while root's mirror still names it: not by a gate, not by the leader of its group.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_gone_from_this_nodes_copy_waits_for_roots_mirror() {
    let mut p = Placed::start(0, "fixture-kv", Reach::Anyone, "admin").await;
    let target = shared_org(&p.alice, &mut p.a, &p.bob).await;
    let node = Arc::clone(p.node(p.behind));
    let at = p.c.client(p.behind);
    let _s = at.sign_in(&mut p.b).await.unwrap();
    let set = || json!({ "key": "k", "value": "v" });
    let wrote = call(&at, &p.app, "set", set()).await;
    assert!(wrote.is_ok(), "before the move: {:?}", wrote.err());
    // The organization the app leaves is the only one of the two it holds.
    node.read_org_remotely(&target, true);
    let moving = p.lagging(&target, Lag::LetGo).await;
    let now = node.app_now_for_test(&p.app, &p.bob_id).await;
    let read = at.apps().get(&p.app).await.map(drop);
    let gated = at.events(&p.app, 0).await.map(drop);
    // Its gate holds the target: the leader is the one that cannot tell.
    let led = call_once(&p.bob, &p.app, "set", set()).await.map(drop);
    let stale = node.sys(|s| s.apps.records[&p.app].org == p.org);
    moving.ends().await;
    assert!(stale, "root still has it there");
    assert_eq!(now, Err(503));
    let refused = [read, gated, led].map(|r| r.err().map(status_of));
    assert_eq!(refused, [Some(503); 3]);
}

/// What `by` is answered where it names an app, a package and an organization: an alias, an
/// upgrade key, the package's origins and an install.
async fn naming(by: &Client, (app, package, org): (&str, &str, &str)) -> [Option<u16>; 4] {
    let (auth, packages) = (|| by.auth(), || by.packages());
    let key = typed(json!({ "label": "ci", "upgrades": { "app": app } }));
    let (alias, key, origins, install) = tokio::join!(
        async { auth().alias_set("mine", app).await.map(drop) },
        async { auth().apikey_create(key, None).await.map(drop) },
        async { packages().origins_list(package, None, None).await.map(drop) },
        async {
            packages()
                .upload(release("0.2.0"), Some(org))
                .await
                .map(drop)
        },
    );
    [alias, key, origins, install].map(|r| r.err().map(status_of))
}

/// A node behind root says so to anybody, whatever they name: a `404` would be final to a
/// member, and only what is missing answering one would tell a stranger what exists.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_behind_root_says_so_of_any_name() {
    let mut p = Placed::start(500, "fixture-kv", Reach::Org, "member").await;
    publish(&mut p).await;
    let (carol, _pk, _id) = carol(&p, p.behind).await;
    let bob = p.c.client(p.behind);
    bob.use_session(p.bob.session().await.unwrap()).await;
    // A lease of now, under which its callers are let in while it is behind.
    tokio::time::sleep(Duration::from_millis(600)).await;
    let (bobs, carols) = (bob.auth(), carol.auth());
    let warm = tokio::join!(bobs.me(), carols.me());
    assert!(warm.0.is_ok() && warm.1.is_ok());
    let held = Held::new(p.node(p.behind), calimero_node::node::SYSTEM_GROUP);
    // One small write, so the lease has not run out yet.
    let _late = p.alice.auth().alias_set("late", &p.app).await.unwrap();
    let nothing = "0".repeat(64);
    let missing = (nothing.as_str(), "com.test.missing", "missing");
    let known = (p.app.as_str(), "com.test.kv", p.org.as_str());
    let uninstall = async |package: &str| {
        let gone = bob.packages().uninstall(package).await;
        gone.err().map(status_of)
    };
    let (let_in, answers, uninstalls) = tokio::join!(
        async { tokio::join!(bobs.me(), carols.me()) },
        // Boxed: a test's future lies on its thread's stack.
        async {
            tokio::join!(
                Box::pin(naming(&bob, known)),
                Box::pin(naming(&bob, missing)),
                Box::pin(naming(&carol, known)),
                Box::pin(naming(&carol, missing)),
            )
        },
        async { tokio::join!(uninstall(known.1), uninstall(missing.1)) },
    );
    drop(held);
    assert!(let_in.0.is_ok() && let_in.1.is_ok(), "the lease holds");
    let behind = [Some(503); 4];
    assert_eq!(answers, (behind, behind, behind, behind));
    assert_eq!(uninstalls, (Some(503), Some(503)));
}

/// A node behind one organization says so to its members alone: to anybody else what they may
/// not reach there stays missing.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_behind_an_organization_says_so_to_its_members() {
    let mut p = Placed::start(0, "fixture-kv", Reach::Nobody, "member").await;
    publish(&mut p).await;
    let (carol, _pk, _id) = carol(&p, p.behind).await;
    let bob = p.c.client(p.behind);
    bob.use_session(p.bob.session().await.unwrap()).await;
    let held = p.hold_org(p.behind);
    p.unrelated_change("Late").await;
    let known = (p.app.as_str(), "com.test.missing", p.org.as_str());
    let answers = tokio::join!(naming(&bob, known), naming(&carol, known));
    drop(held);
    let (member, stranger) = ([503, 503, 404, 503], [404; 4]);
    assert_eq!(answers, (member.map(Some), stranger.map(Some)));
}

/// An app its organization's leader no longer names moved where root's mirror does not show yet:
/// it is not judged by the organization it left.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_gone_from_its_organization_waits_for_roots_mirror() {
    let mut p = Placed::start(0, "fixture-kv", Reach::Org, "admin").await;
    let target = shared_org(&p.alice, &mut p.a, &p.bob).await;
    let node = Arc::clone(p.node(p.behind));
    let features = node.require_features(&[Feature::CarriedStandings]);
    features.await.unwrap();
    // A copy of either organization would show it the move.
    for org in [&p.org, &target] {
        node.read_org_remotely(org, true);
    }
    let moving = p.lagging(&target, Lag::LetGo).await;
    let stale = node.sys(|s| s.apps.records[&p.app].org == p.org);
    let now = node.app_now_for_test(&p.app, &p.bob_id).await;
    moving.ends().await;
    assert!(stale, "root still has it there");
    assert_eq!(now, Err(503));
}

/// `com.test.kv` handed by `by` from its key to another: the refusal's status, none when done.
async fn hand_over(p: &Placed, by: &Client) -> Option<u16> {
    use ed25519_dalek::Signer as _;
    let did = |key: &ed25519_dalek::SigningKey| {
        calimero_bundle::derive_signer_id_did_key(key.verifying_key().as_bytes())
    };
    let (from, to) = (
        publisher_key(),
        ed25519_dalek::SigningKey::from_bytes(&[5; 32]),
    );
    let state = by.packages().handover_state("com.test.kv").await;
    let message = calimero_node::system::package_handover_message(
        &p.node(0).config.cluster,
        "com.test.kv",
        &did(&from),
        &did(&to),
        state.map(wire).unwrap()["generation"].as_u64().unwrap(),
    );
    let text = |bytes: &[u8]| calimero_identity::b64url(bytes);
    let done = by
        .packages()
        .handover(
            "com.test.kv",
            &did(&to),
            &text(from.verifying_key().as_bytes()),
            &text(&from.sign(&message).to_bytes()),
            &text(to.verifying_key().as_bytes()),
            &text(&to.sign(&message).to_bytes()),
        )
        .await;
    done.err().map(status_of)
}

/// Binding a publisher key and handing a package over are judged on the organization's own
/// group, before every node applies the standing they carry and after, never on a copy behind.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_publisher_key_changes_hands_as_the_organizations_own_group_allows() {
    let mut p = Placed::start_at(NO_STANDINGS, 0, "fixture-kv", Reach::Org, "admin").await;
    let mut b = SoftAuthenticator::new("localhost", crate::harness::ORIGIN);
    std::mem::swap(&mut b, &mut p.b);
    publish(&mut p).await;
    let root = Arc::clone(p.node(p.c.system_leader()));
    let roots_role = |p: &Placed| root.sys(|s| s.orgs.records[&p.org].role(&p.bob_id));

    let node = p.node(p.entry);
    node.require_features(&[Feature::PackageHandover])
        .await
        .unwrap();
    let at = p.c.client(p.behind);
    at.use_session(p.bob.session().await.unwrap()).await;
    let held = p.hold_org(p.behind);
    p.unrelated_change("Late").await;
    assert_eq!(hand_over(&p, &at).await, Some(503), "on a copy behind");
    drop(held);

    p.hold_mirrors(true);
    p.role("member").await;
    assert_eq!(hand_over(&p, &p.bob).await, Some(400), "a member's");
    assert_eq!(roots_role(&p), Some(OrgRole::Admin), "root is behind");

    p.hold_mirrors(false);
    until(EVENTUALLY, "root's mirror has the change", || {
        roots_role(&p) == Some(OrgRole::Member)
    })
    .await;
    for n in &p.c.nodes {
        calimero_node::testing::advertise_cluster_version(&n.node.config.public_url, None);
    }
    let node = p.node(p.entry);
    eventually(EVENTUALLY, "every node carries standings", || async {
        let _pass = p
            .node(p.c.system_leader())
            .raise_cluster_version_once()
            .await;
        node.require_features(&[Feature::CarriedStandings]).await
    })
    .await;
    p.hold_mirrors(true);
    p.role("admin").await;
    let another = ed25519_dalek::SigningKey::from_bytes(&[6; 32]);
    let binding = crate::cluster::publisher_binding(&p.bob, &another, &p.org).await;
    let bind = Request::new(Method::POST, format!("orgs/{}/publishers", p.org)).json(binding);
    let bound = p.bob.transport().confirmed(bind, &mut b).await;
    let handed = hand_over(&p, &p.bob).await;
    assert_eq!(roots_role(&p), Some(OrgRole::Member), "root is behind");
    p.hold_mirrors(false);
    assert!(bound.is_ok(), "an admin's: {:?}", bound.err());
    assert_eq!(handed, None, "an admin's");
}

/// An alias of an app one was just given is set on a node that has not applied that yet.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_alias_waits_for_the_grant_it_rests_on() {
    let mut p = Placed::start(0, "fixture-kv", Reach::Nobody, "member").await;
    let at = p.c.client(p.behind);
    let _s = at.sign_in(&mut p.b).await.unwrap();
    let refused = at.auth().alias_set("mine", &p.app).await.unwrap_err();
    assert_eq!(status_of(refused), 404, "without a grant");
    p.hold_mirrors(true);
    let held = p.hold_org(p.behind);
    let grant = typed(json!({ "kind": "account", "account": p.bob_id }));
    let _ok = p.alice.apps().access(&p.app, vec![grant]).await.unwrap();
    let release = held.release_soon();
    let set = at.auth().alias_set("mine", &p.app).await;
    p.hold_mirrors(false);
    assert!(set.is_ok(), "{:?}", set.err());
    release.await.unwrap();
}

/// An app that moves while its organization is asked about is answered with the one it is in
/// now, and who holds what there.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_that_moves_meanwhile_is_judged_where_it_is() {
    let mut p = Placed::start(0, "fixture-kv", Reach::Org, "admin").await;
    let target = shared_org(&p.alice, &mut p.a, &p.bob).await;
    let node = Arc::clone(p.node(p.behind));
    let held = p.hold_org(p.behind);
    p.unrelated_change("Late").await;
    let asked = tokio::spawn({
        let (node, app, bob) = (Arc::clone(&node), p.app.clone(), p.bob_id.clone());
        async move { node.app_now_for_test(&app, &bob).await }
    });
    tokio::time::sleep(HELD).await;
    p.move_to(&target).await;
    until(EVENTUALLY, "its root names the target", || {
        node.sys(|s| s.apps.records[&p.app].org == target)
    })
    .await;
    drop(held);
    let now = asked.await.unwrap();
    assert_eq!(now, Ok((target, Some(OrgRole::Member))));
}

/// A leader that cannot be reached says nothing of a group: it is asked with the others again.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_unreachable_leader_sets_no_group_apart() {
    let p = Placed::start(0, "fixture-kv", Reach::Org, "member").await;
    let node = p.node(p.entry);
    // Nothing listens there.
    let addr = format!("http://127.0.0.1:{}/", crate::harness::free_port());
    assert!(!node.asked_apart_after(&addr, &p.org).await);
}

/// One wait to catch up counts once, however many rounds it tried.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_wait_that_fails_is_counted_once() {
    let p = Placed::start(0, "fixture-kv", Reach::Org, "member").await;
    let node = p.node(p.entry);
    let failures = || calimero_node::metrics::catch_up_failures_of("root");
    node.set_system_outage(true);
    // The fewest of several: another test's node may count meanwhile.
    let mut fewest = u64::MAX;
    for _ in 0..3 {
        let before = failures();
        assert!(!node.sys_caught_up().await);
        fewest = fewest.min(failures() - before);
    }
    node.set_system_outage(false);
    assert_eq!(fewest, 1);
}

/// A wait for an index the request brought counts too, and so does a question the organization's
/// leader does not answer, on a node that holds no copy of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn every_wait_that_fails_is_counted() {
    let p = Placed::start(0, "fixture-kv", Reach::Org, "member").await;
    let node = p.node(p.entry);
    let failures = calimero_node::metrics::catch_up_failures_of;
    let before = failures("root");
    assert!(!node.sys_fresh_from(Some(u64::MAX)).await);
    assert!(failures("root") > before, "an index root never reaches");

    node.read_org_remotely(&p.org, true);
    // Whichever node leads, it has not applied what its group committed, so it names no index.
    let group = node.sys(|s| s.tenant_groups[&p.org]);
    let held = [0, 1, 2].map(|i| Held::new(p.node(i), group));
    let (alice, org) = (p.alice_at(p.c.system_leader()).await, p.org.clone());
    let change = tokio::spawn(async move {
        let _late = alice.orgs().metadata(&org, json!({ "after": 1 })).await;
    });
    until(EVENTUALLY, "the group committed the change", || {
        let dirs = (0..3).map(|i| &p.node(i).config.data_dir);
        let mut waits = dirs.map(|dir| calimero_log::testing::apply_waiting(dir, group));
        waits.any(|waits| waits)
    })
    .await;
    let before = failures("tenant");
    assert!(node.standing_for_test(&p.org, &[&p.bob_id]).await.is_none());
    let after = failures("tenant");
    drop(held);
    assert!(after > before, "a question without an answer");
    change.await.unwrap();
}

/// What an action views is judged where the view runs, on a round of its own: no index of the
/// node the action runs on goes with it, which may have stopped keeping up since it started.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_view_of_an_action_is_sent_no_index_of_its_node() {
    let p = Placed::start(0, "fixture-kv", Reach::Org, "member").await;
    let sent = async |own_round: bool| {
        let args = json!({ "account": p.bob_id });
        let req = ViewRequest {
            own_round,
            ..ViewRequest::new(p.app.clone(), "roleSeen".into(), args, p.caller())
        };
        let v = p.node(p.entry).forwarded_view_for_test(&req).await;
        ["sysIndex", "orgIndex"].map(|k| v.get(k).is_some_and(|i| !i.is_null()))
    };
    assert_eq!(sent(false).await, [true, true], "a person's");
    assert_eq!(sent(true).await, [false, false], "an action's");
}

/// An action whose node lost the app's leadership while it waited to catch up starts on the new
/// leader alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_action_does_not_start_on_a_node_that_leads_no_more() {
    let p = Placed::start(0, "fixture-kv", Reach::Org, "member").await;
    let (target, _) = p.app_led_by(|n| n == p.entry, Reach::Org).await;
    let (was, asked) = (p.node(p.behind), p.node(p.entry));
    // Its question stays open, so the action is still pending when the old leader catches up.
    let open = Held::new(asked, asked.sys(|s| s.apps.records[&target].group));
    let held = p.hold_org(p.behind);
    p.unrelated_change("Late").await;
    let ask = json!({ "app": target, "account": p.bob_id, "key": "k", "viewed": false });
    let start = CallRequest {
        sys_index: Some(0),
        org_index: Some(OrgIndex {
            group: was.sys(|s| s.tenant_groups[&p.org]),
            index: 0,
        }),
        ..p.as_app("startAskRoleTwice", ask)
    };
    let started = was.call_component(&start).await.unwrap();
    assert!(started.error.is_null(), "{:?}", started.error);
    let next = p.c.system_leader();
    let g = p.node(next).hosted(&p.app).unwrap();
    let old = was.hosted(&p.app).unwrap();
    eventually(EVENTUALLY, "another node leads the app", || async {
        if g.status().is_leader && !old.status().is_leader {
            return Ok(());
        }
        // Refused while the old leader's lease lasts.
        let _r = g.raft().trigger().elect(false).await;
        Err("not yet")
    })
    .await;
    // Within the wait the old leader's action began before it lost the app.
    drop(held);
    let began = Instant::now();
    while began.elapsed() < Duration::from_secs(3) {
        assert!(!was.runs_an_action(&p.app), "started on both");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(p.node(next).runs_an_action(&p.app), "on the new leader");
    drop(open);
}

/// A unit moves in order: while the first of its apps waits for the organization, no later one
/// goes before it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_units_run_moves_no_later_app_first() {
    let mut p = Placed::start(0, "fixture-kv", Reach::Org, "member").await;
    let (notes, kv) = ("com.test.unit-notes", "com.test.unit-kv");
    let bundle = |package: &str, version: &str, uses: Value| {
        let mut wasm = crate::common::component("fixture-kv");
        let tag = format!("{package}@{version}");
        wasm.extend([0, 1 + tag.len() as u8, tag.len() as u8]);
        wasm.extend(tag.as_bytes());
        crate::deployments::mpk_using(package, version, &wasm, &[], uses)
    };
    let uses = |v: &str| json!({ "kv": { "package": kv, "range": "^0.1", "version": v } });
    for bytes in [
        bundle(kv, "0.1.0", json!({})),
        bundle(kv, "0.1.1", json!({})),
        bundle(notes, "1.0.0", uses("0.1.0")),
        bundle(notes, "1.1.0", uses("0.1.1")),
    ] {
        let up = p.alice.packages().upload(bytes, Some(&p.org));
        let _package = up.await.unwrap();
    }
    let app = json!({ "name": "notes", "package": notes, "version": "1.0.0", "org": p.org });
    let made = p.alice.apps().create(typed(app)).await;
    let made = made.map(wire).unwrap();
    let (app, member) = (id_of(&made, "appId"), id_of(&made["links"], "kv"));

    let at = p.alice_at(p.behind).await;
    p.node(p.behind).lag_next_standing();
    let run = at
        .apps()
        .upgrade_unit(&app, "1.1.0", None, Some(&mut p.a))
        .await;
    let run = id_of(&run.map(wire).unwrap(), "runId");
    let org = p.org.clone();
    let done = run_when(&p, &org, &run, "the run finished", |r| r.finished).await;
    assert!(done.failed.is_empty(), "{done:?}");
    assert_eq!(done.done, [app, member], "{done:?}");
}

/// An upgrade whose answer was lost is not made again by the run's next pass: what an undo goes
/// back to stays the code from before the run.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_run_moves_an_app_once_though_the_answer_was_lost() {
    let mut p = Placed::start(0, "fixture-kv", Reach::Org, "member").await;
    let publisher = shared_org(&p.alice, &mut p.a, &p.bob).await;
    p.publish_for_run(&publisher, &["0.1.0", "0.2.0"]).await;
    let app = p.app_of("0.1.0", &p.org).await;
    let old = p.runs_code(&app);
    bind_publisher(&p.alice, &mut p.a, &publisher).await;
    let at = p.alice_at(p.behind).await;
    p.node(p.behind).lose_next_upgrade_answer();
    let orgs = at.orgs();
    let run = orgs.publisher_upgrade(
        &publisher,
        "com.test.kv",
        "0.2.0",
        None,
        None,
        Some(&mut p.a),
    );
    let run = id_of(&run.await.map(wire).unwrap(), "runId");
    let run = run_when(&p, &publisher, &run, "the run finished", |r| r.finished).await;
    assert_eq!(run.done, std::slice::from_ref(&app), "{run:?}");
    let _undo = p
        .alice
        .apps()
        .undo(&app, None, None, Some(&mut p.a))
        .await
        .unwrap();
    until(EVENTUALLY, "the app runs its old code", || {
        p.runs_code(&app) == old
    })
    .await;
}

/// A publisher's run upgrades the apps of an organization that the node it runs on holds no copy
/// of, each with an undo.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_run_upgrades_apps_of_an_organization_its_node_does_not_hold() {
    let mut p = Placed::start(0, "fixture-kv", Reach::Org, "member").await;
    let publisher = shared_org(&p.alice, &mut p.a, &p.bob).await;
    for version in ["0.1.0", "0.2.0"] {
        for org in [&publisher, &p.org] {
            let up = p.alice.packages().upload(release(version), Some(org));
            let _package = up.await.unwrap();
        }
    }
    let app = p.app_of("0.1.0", &p.org).await;
    bind_publisher(&p.alice, &mut p.a, &publisher).await;
    let at = p.alice_at(p.behind).await;
    let _held = p.hold_org(p.behind);
    p.node(p.behind).read_org_remotely(&p.org, true);
    let orgs = at.orgs();
    let run = orgs.publisher_upgrade(
        &publisher,
        "com.test.kv",
        "0.2.0",
        None,
        None,
        Some(&mut p.a),
    );
    let run = id_of(&run.await.map(wire).unwrap(), "runId");
    let run = run_when(&p, &publisher, &run, "the run finished", |r| r.finished).await;
    assert_eq!(run.done, std::slice::from_ref(&app), "{run:?}");
    let view = p.alice.apps().undo_view(&app).await.map(wire).unwrap();
    assert_eq!(view["available"], true, "{view}");
}

/// A release that shares the code is an upgrade of its own; sent again, or by a run after it, it
/// changes nothing, and an undo still goes back to the release before.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_repeated_upgrade_to_a_release_of_the_same_code_keeps_its_undo() {
    let mut p = Placed::start(0, "fixture-kv", Reach::Org, "member").await;
    for version in ["0.2.0", "0.3.0"] {
        let up = p.alice.packages();
        let up = up.upload(same_code_release(version), Some(&p.org));
        let _package = up.await.unwrap();
    }
    let app = p.app_of("0.2.0", &p.org).await;
    let to = || typed(json!({ "version": "0.3.0" }));
    for _ in 0..2 {
        let _up = (p.alice.apps().upgrade(&app, to(), Some(&mut p.a)).await).unwrap();
    }
    let body = typed(json!({ "package": "com.test.kv", "version": "0.3.0" }));
    let run = p.alice.orgs().upgrade(&p.org, body, Some(&mut p.a)).await;
    let run = id_of(&run.map(wire).unwrap(), "runId");
    let org = p.org.clone();
    let run = run_when(&p, &org, &run, "the run finished", |r| r.finished).await;
    assert_eq!(run.done, std::slice::from_ref(&app), "{run:?}");
    let root = p.node(p.c.system_leader());
    let (now, undo) = root.sys(|s| {
        let a = &s.apps.records[&app];
        (a.release.clone(), a.restore_point.clone().unwrap())
    });
    assert_eq!(now.unwrap().version, "0.3.0");
    assert_eq!(undo.from_release.unwrap().version, "0.2.0");
}

/// `count` apps of the organization on release 0.1.0, upgraded to 0.2.0 by a publisher's run on a
/// node that does not apply the organization, which goes back to them for `limit`: the apps, the
/// publisher, the run and what holds the node back.
async fn run_behind(
    p: &mut Placed,
    count: usize,
    limit: Duration,
) -> (Vec<String>, String, String, Held) {
    let publisher = shared_org(&p.alice, &mut p.a, &p.bob).await;
    p.publish_for_run(&publisher, &["0.1.0", "0.2.0"]).await;
    let mut apps = Vec::new();
    for _ in 0..count {
        apps.push(p.app_of("0.1.0", &p.org).await);
    }
    bind_publisher(&p.alice, &mut p.a, &publisher).await;
    let at = p.alice_at(p.behind).await;
    p.node(p.behind).retry_runs_for(limit);
    let held = p.hold_org(p.behind);
    p.unrelated_change("Late").await;
    let orgs = at.orgs();
    let run = orgs.publisher_upgrade(
        &publisher,
        "com.test.kv",
        "0.2.0",
        None,
        None,
        Some(&mut p.a),
    );
    let run = id_of(&run.await.map(wire).unwrap(), "runId");
    (apps, publisher, run, held)
}

/// An organization that does not answer is asked once in a pass, not again for each of its apps.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_pass_asks_a_silent_organization_once() {
    let mut p = Placed::start(0, "fixture-kv", Reach::Org, "member").await;
    let (apps, publisher, run, held) = run_behind(&mut p, 3, Duration::ZERO).await;
    let _first = run_when(&p, &publisher, &run, "an app failed", |r| {
        !r.failed.is_empty()
    })
    .await;
    drop(held);
    let run = run_when(&p, &publisher, &run, "the run finished", |r| r.finished).await;
    assert!(run.done.is_empty(), "asked again: {run:?}");
    assert_eq!(run.failed.len(), apps.len(), "{run:?}");
}

/// A run's time to go back to its apps begins after its first pass, however long that took.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_slow_first_pass_takes_nothing_from_the_retries() {
    let shorter = |cfg: &mut calimero_node::Config| cfg.read_wait = Duration::from_millis(1_500);
    let mut p = Placed::start_with(shorter, 0, "fixture-kv", Reach::Org, "member").await;
    // Shorter than the first pass, which waits for the organization, and longer than the pause
    // after it.
    let (apps, publisher, run, held) = run_behind(&mut p, 1, Duration::from_secs(1)).await;
    until(EVENTUALLY, "a second pass left the app for a third", || {
        p.node(p.behind).run_passes() > 1
    })
    .await;
    drop(held);
    let run = run_when(&p, &publisher, &run, "the run finished", |r| r.finished).await;
    assert_eq!(run.done, apps, "{run:?}");
}

/// What a person does to an app between two passes of a run to 0.2.0.
#[derive(Clone, Copy, PartialEq)]
enum Meanwhile {
    Undo,
    Upgrade,
    /// Undone, then moved to a release before the run's, so its record names the run no more.
    UndoThenOlder,
}

/// What a person does to an app between two passes of a run stays, when the first pass moved the
/// app and its answer was lost. The run is the organization's own, or its `publisher`'s, whose node
/// may hold no `copy` of the organization.
async fn a_persons_change_between_passes_stays(does: Meanwhile, publisher: bool, copy: bool) {
    let mut p = Placed::start(0, "fixture-kv", Reach::Org, "member").await;
    let runs_in = match publisher {
        true => shared_org(&p.alice, &mut p.a, &p.bob).await,
        false => p.org.clone(),
    };
    let versions: &[&str] = match does {
        Meanwhile::Undo => &["0.1.0", "0.2.0"],
        Meanwhile::Upgrade => &["0.1.0", "0.2.0", "0.3.0"],
        Meanwhile::UndoThenOlder => &["0.1.0", "0.1.1", "0.2.0"],
    };
    p.publish_for_run(&runs_in, versions).await;
    let app = p.app_of("0.1.0", &p.org).await;
    let old = p.runs_code(&app);
    let at = p.alice_at(p.behind).await;
    let node = Arc::clone(p.node(p.behind));
    node.read_org_remotely(&p.org, !copy);
    node.lose_next_upgrade_answer();
    node.hold_runs(true);
    let run = if publisher {
        bind_publisher(&p.alice, &mut p.a, &runs_in).await;
        let orgs = at.orgs();
        let run =
            orgs.publisher_upgrade(&runs_in, "com.test.kv", "0.2.0", None, None, Some(&mut p.a));
        run.await.map(wire).unwrap()
    } else {
        let body = typed(json!({ "package": "com.test.kv", "version": "0.2.0" }));
        let run = at.orgs().upgrade(&p.org, body, Some(&mut p.a)).await;
        run.map(wire).unwrap()
    };
    let run = id_of(&run, "runId");
    let moved_in = || {
        node.sys_org(&p.org, |s| {
            let last = s.apps.records[&app].last_upgrade.as_ref();
            last.is_some_and(|l| l.ok && l.run.as_deref() == Some(&run))
        })
    };
    until(EVENTUALLY, "the run moved the app", moved_in).await;
    let moved = p.runs_code(&app);
    if does != Meanwhile::Upgrade {
        let _undo = p
            .alice
            .apps()
            .undo(&app, None, None, Some(&mut p.a))
            .await
            .unwrap();
    }
    if does != Meanwhile::Undo {
        let version = if does == Meanwhile::Upgrade {
            "0.3.0"
        } else {
            "0.1.1"
        };
        let to = typed(json!({ "version": version }));
        let _up = (p.alice.apps().upgrade(&app, to, Some(&mut p.a)).await).unwrap();
    }
    let left = p.runs_code(&app);
    assert_eq!(left == old, does == Meanwhile::Undo);
    assert_ne!(left, moved);
    // A write of the organization brings it root's records first.
    p.unrelated_change("Late").await;
    let late = || {
        node.org_of(&p.org)
            .is_some_and(|o| o.teams.values().any(|t| t.name == "Late"))
    };
    until(EVENTUALLY, "the node has both changes", late).await;
    node.hold_runs(false);
    let run = run_when(&p, &runs_in, &run, "the run finished", |r| r.finished).await;
    assert_eq!(p.runs_code(&app), left, "{run:?}");
    assert!(run.failed.is_empty(), "{run:?}");
    let last = p.node(p.c.system_leader());
    let last = last
        .sys(|s| s.apps.records[&app].last_upgrade.clone())
        .unwrap();
    assert!(last.ok, "a failure over the person's own change: {last:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_between_two_passes_of_a_run_stays() {
    a_persons_change_between_passes_stays(Meanwhile::Undo, false, true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_upgrade_between_two_passes_of_a_run_stays() {
    a_persons_change_between_passes_stays(Meanwhile::Upgrade, false, true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_between_two_passes_of_a_publishers_run_stays() {
    a_persons_change_between_passes_stays(Meanwhile::Undo, true, true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_upgrade_between_two_passes_of_a_publishers_run_stays() {
    a_persons_change_between_passes_stays(Meanwhile::Upgrade, true, true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_older_release_after_a_publishers_run_without_a_copy_stays() {
    a_persons_change_between_passes_stays(Meanwhile::UndoThenOlder, true, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_upgrade_after_a_publishers_run_without_a_copy_stays() {
    a_persons_change_between_passes_stays(Meanwhile::Upgrade, true, false).await;
}

/// An upgrade of a run sent again after its answer was lost is refused the second time, which the
/// run notes as done, no failure: the organization's own run or its `publisher`'s, on a cluster at
/// `version`.
async fn a_runs_upgrade_sent_again_is_done(version: &str, publisher: bool) {
    let mut p = Placed::start_at(Some(version), 0, "fixture-kv", Reach::Org, "member").await;
    let node = Arc::clone(p.node(p.behind));
    let carried = node.require_features(&[Feature::CarriedStandings]).await;
    assert_eq!(carried.is_ok(), version != BEFORE_STANDINGS);
    let runs_in = match publisher {
        true => shared_org(&p.alice, &mut p.a, &p.bob).await,
        false => p.org.clone(),
    };
    p.publish_for_run(&runs_in, &["0.1.0", "0.2.0"]).await;
    let app = p.app_of("0.1.0", &p.org).await;
    let at = p.alice_at(p.behind).await;
    node.send_next_upgrade_twice();
    let run = if publisher {
        bind_publisher(&p.alice, &mut p.a, &runs_in).await;
        let orgs = at.orgs();
        let run =
            orgs.publisher_upgrade(&runs_in, "com.test.kv", "0.2.0", None, None, Some(&mut p.a));
        run.await.map(wire).unwrap()
    } else {
        let body = typed(json!({ "package": "com.test.kv", "version": "0.2.0" }));
        let run = at.orgs().upgrade(&p.org, body, Some(&mut p.a)).await;
        run.map(wire).unwrap()
    };
    let run = id_of(&run, "runId");
    let run = run_when(&p, &runs_in, &run, "the run finished", |r| r.finished).await;
    assert!(run.failed.is_empty(), "{run:?}");
    assert_eq!(run.done, std::slice::from_ref(&app), "{run:?}");
    let last = node.sys_org(&p.org, |s| s.apps.records[&app].last_upgrade.clone());
    assert!(last.as_ref().is_some_and(|l| l.ok), "{last:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_runs_upgrade_sent_again_is_done_before_carried_standings() {
    a_runs_upgrade_sent_again_is_done(BEFORE_STANDINGS, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_publishers_upgrade_sent_again_is_done_before_carried_standings() {
    a_runs_upgrade_sent_again_is_done(BEFORE_STANDINGS, true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_runs_upgrade_sent_again_is_done_with_carried_standings() {
    a_runs_upgrade_sent_again_is_done(Feature::CarriedStandings.since(), false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_publishers_upgrade_sent_again_is_done_with_carried_standings() {
    a_runs_upgrade_sent_again_is_done(Feature::CarriedStandings.since(), true).await;
}

/// Root's record of `publisher` as `before`, written to organization `org`'s group by its `leader`
/// as a sync worked out then: whether it applied.
async fn sync_as_before(leader: &Node, org: &str, publisher: &str, before: &Org) -> bool {
    let base = leader.sys_org(org, |s| *s.root_through);
    let sync = SystemCmd::SyncTenantRoot {
        org: org.to_owned(),
        base,
        through: base,
        records: vec![RootRecord::Org {
            id: publisher.to_owned(),
            record: Some(Box::new(before.clone())),
        }],
        session: None,
    };
    let written = leader.write_routed(encode_cmd(&sync).unwrap()).await;
    output(&written.unwrap().1).is_ok()
}

/// A sync of root's records worked out before a publisher's run moved an app, and written after it,
/// leaves the app noted as moved.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_sync_worked_out_before_a_move_keeps_it() {
    let mut p = Placed::start(0, "fixture-kv", Reach::Org, "member").await;
    let publisher = shared_org(&p.alice, &mut p.a, &p.bob).await;
    p.publish_for_run(&publisher, &["0.1.0", "0.2.0"]).await;
    let app = p.app_of("0.1.0", &p.org).await;
    bind_publisher(&p.alice, &mut p.a, &publisher).await;
    let at = p.alice_at(p.behind).await;
    // Root is not told of the move: the run's node lost its answer and is held after its pass.
    p.node(p.behind).lose_next_upgrade_answer();
    p.node(p.behind).hold_runs(true);
    let orgs = at.orgs();
    let run = orgs.publisher_upgrade(
        &publisher,
        "com.test.kv",
        "0.2.0",
        None,
        None,
        Some(&mut p.a),
    );
    let run = id_of(&run.await.map(wire).unwrap(), "runId");
    let mut nodes = p.c.nodes.iter().map(|r| &r.node);
    let leader = nodes.find(|n| n.leads_org(&p.org)).unwrap();
    let done = || {
        leader.sys_org(&p.org, |s| {
            let of = s.orgs.records.get(&publisher);
            of.and_then(|o| o.upgrade_runs.get(&run))
                .is_some_and(|r| r.done.contains(&app))
        })
    };
    until(EVENTUALLY, "the run moved the app", done).await;
    let before = leader.sys(|s| s.orgs.records[&publisher].clone());
    assert!(before.upgrade_runs[&run].done.is_empty(), "{before:?}");
    let mut written = false;
    // Refused as stale when another sync is written first.
    for _ in 0..20 {
        written = sync_as_before(leader, &p.org, &publisher, &before).await;
        if written {
            break;
        }
    }
    assert!(written);
    assert!(done(), "the sync replaced what the run moved");
    p.node(p.behind).hold_runs(false);
}

/// The same while the move is in the group's log and not applied yet: the sync waits its turn.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_sync_written_while_a_move_is_not_applied_keeps_it() {
    let mut p = Placed::start(0, "fixture-kv", Reach::Org, "member").await;
    let (apps, publisher, run, held) = run_behind(&mut p, 1, Duration::from_secs(60)).await;
    let app = apps[0].clone();
    let mut nodes = p.c.nodes.iter().map(|r| &r.node);
    let leader = Arc::clone(nodes.find(|n| n.leads_org(&p.org)).unwrap());
    // A write of the organization brings its group the run.
    p.unrelated_change("Synced").await;
    let named = |of: fn(&calimero_node::types::UpgradeRun) -> &Vec<String>| {
        leader.sys_org(&p.org, |s| {
            let publisher = s.orgs.records.get(&publisher);
            let run = publisher.and_then(|o| o.upgrade_runs.get(&run));
            run.is_some_and(|r| of(r).contains(&app))
        })
    };
    until(EVENTUALLY, "the group has the run", || named(|r| &r.apps)).await;
    let before = leader.sys(|s| s.orgs.records[&publisher].clone());
    let moved = leader.sys(|s| {
        let version = &s.packages.records["com.test.kv"].versions["0.2.0"];
        SystemCmd::UpgradeApp {
            app_id: app.clone(),
            bundle: version.app_parts().values().next().unwrap().clone(),
            compute_bundle: None,
            by_operator: false,
            actor: before.upgrade_runs[&run].by.clone(),
            at: calimero_node::types::now_secs(),
            run: Some(run.clone()),
            consent: Value::Null,
            release: Some(calimero_node::system::PackageRef {
                package: "com.test.kv".into(),
                version: "0.2.0".into(),
                service: None,
                compute: false,
            }),
            class: None,
            auto: false,
            restore_point: None,
            group: None,
        }
    });

    let unapplied = Held::new(&leader, leader.sys(|s| s.tenant_groups[&p.org]));
    let (by, move_entry) = (Arc::clone(&leader), encode_cmd(&moved).unwrap());
    let moving = tokio::spawn(async move { by.write_routed(move_entry).await });
    until(EVENTUALLY, "the move is in the log", || {
        let s = leader.tenant_status(&p.org).unwrap();
        s.last_log.unwrap_or(0) > s.applied
    })
    .await;
    let (by, org, of) = (Arc::clone(&leader), p.org.clone(), publisher.clone());
    let syncing = tokio::spawn(async move { sync_as_before(&by, &org, &of, &before).await });
    until(EVENTUALLY, "both are at the group", || {
        leader.routed_writes() == 2
    })
    .await;
    assert!(!named(|r| &r.done), "the move is not applied yet");
    assert!(!moving.is_finished() && !syncing.is_finished());
    drop(unapplied);
    let (_, out) = moving.await.unwrap().unwrap();
    assert!(output(&out).is_ok(), "{:?}", output(&out));
    assert!(syncing.await.unwrap(), "the sync applied");
    assert!(named(|r| &r.done), "the sync replaced what the run moved");
    drop(held);
}

/// A run's app that moved stays done though its answer was lost, whatever the run is answered of
/// it later: here its starter was removed since. On a cluster that does not keep it so by itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_moved_app_stays_done_when_its_runs_starter_is_removed() {
    let mut p = Placed::start_at(NO_STANDINGS, 0, "fixture-kv", Reach::Org, "admin").await;
    p.node(p.behind).hold_runs(true);
    let (app, run) = moved_with_its_answer_lost(&mut p).await;
    p.remove().await;
    p.node(p.behind).hold_runs(false);
    let run = run_when(&p, &p.org, &run, "the run finished", |r| r.finished).await;
    assert!(run.failed.is_empty(), "{run:?}");
    assert_eq!(run.done, [app], "{run:?}");
}

/// The same where the lost answer was the run's last pass.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_moved_app_stays_done_when_the_last_answer_is_lost() {
    let mut p = Placed::start(0, "fixture-kv", Reach::Org, "admin").await;
    let node = Arc::clone(p.node(p.behind));
    let features = node.require_features(&[Feature::CarriedStandings]);
    features.await.unwrap();
    node.retry_runs_for(Duration::ZERO);
    let (app, run) = moved_with_its_answer_lost(&mut p).await;
    let run = run_when(&p, &p.org, &run, "the run finished", |r| r.finished).await;
    assert!(run.failed.is_empty(), "{run:?}");
    assert_eq!(run.done, [app], "{run:?}");
}

/// An app of the organization a run of Bob's moved, and the run, which was not told so.
async fn moved_with_its_answer_lost(p: &mut Placed) -> (String, String) {
    for version in ["0.1.0", "0.2.0"] {
        let up = p.alice.packages().upload(release(version), Some(&p.org));
        let _package = up.await.unwrap();
    }
    let app = p.app_of("0.1.0", &p.org).await;
    let at = p.c.client(p.behind);
    let _s = at.sign_in(&mut p.b).await.unwrap();
    p.node(p.behind).lose_next_upgrade_answer();
    let body = typed(json!({ "package": "com.test.kv", "version": "0.2.0" }));
    let run = at.orgs().upgrade(&p.org, body, Some(&mut p.b)).await;
    let run = id_of(&run.map(wire).unwrap(), "runId");
    until(EVENTUALLY, "the app moved", || {
        p.node(p.c.system_leader()).sys(|s| {
            let last = s.apps.records[&app].last_upgrade.as_ref();
            last.is_some_and(|l| l.run.as_deref() == Some(&run))
        })
    })
    .await;
    (app, run)
}

/// An app this node cannot place holds up no other app of the organization root has it in: that
/// organization answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_on_the_move_holds_up_no_other_of_its_organization() {
    let mut p = Placed::start(0, "fixture-kv", Reach::Org, "member").await;
    let publisher = shared_org(&p.alice, &mut p.a, &p.bob).await;
    let target = shared_org(&p.alice, &mut p.a, &p.bob).await;
    p.publish_for_run(&publisher, &["0.1.0", "0.2.0"]).await;
    let mut apps = [
        p.app_of("0.1.0", &p.org).await,
        p.app_of("0.1.0", &p.org).await,
    ];
    // A run takes its apps in the order of their ids.
    apps.sort();
    let [first, second] = apps;
    bind_publisher(&p.alice, &mut p.a, &publisher).await;
    let at = p.alice_at(p.behind).await;
    let node = Arc::clone(p.node(p.behind));
    node.read_org_remotely(&target, true);
    let held = p.hold_org(p.behind);
    node.hold_runs(true);
    p.unrelated_change("Late").await;
    let orgs = at.orgs();
    let run = orgs.publisher_upgrade(
        &publisher,
        "com.test.kv",
        "0.2.0",
        None,
        None,
        Some(&mut p.a),
    );
    let run = id_of(&run.await.map(wire).unwrap(), "runId");
    let _started = run_when(&p, &publisher, &run, "root has the run", |_| true).await;
    p.app.clone_from(&first);
    let moving = p.lagging(&target, Lag::LetGo).await;
    drop(held);
    // Its next pass, begun after the move, is its last.
    node.retry_runs_for(Duration::ZERO);
    node.hold_runs(false);
    let ended = found(Duration::from_secs(90), "the run ended", || {
        (0..3).find_map(|i| {
            let o = p.node(i).org_of(&publisher)?;
            o.upgrade_runs.get(&run).filter(|r| r.finished).cloned()
        })
    })
    .await;
    moving.ends().await;
    assert!(ended.failed.contains_key(&first), "{ended:?}");
    assert_eq!(ended.done, [second], "{ended:?}");
}

/// An app that left the organization a node holds for one it does not is moved on by nobody there
/// until root's mirror shows where it is: one organization has it at any time.
async fn an_app_is_moved_on_only_from_the_organization_that_has_it_in(lag: Lag) {
    let mut p = Placed::start_with(
        |cfg| lag.configure(cfg),
        0,
        "fixture-kv",
        Reach::Org,
        "member",
    )
    .await;
    let target = shared_org(&p.alice, &mut p.a, &p.bob).await;
    let third = shared_org(&p.alice, &mut p.a, &p.bob).await;
    let orgs = [p.org.clone(), target.clone(), third.clone()];
    let has = |p: &Placed| {
        orgs.each_ref().map(|org| {
            let mut nodes = p.c.nodes.iter().map(|r| &r.node);
            let leader = nodes.find(|n| n.leads_org(org)).unwrap();
            leader.tenant_app_org(org, &p.app).is_some()
        })
    };
    let at = p.alice_at(p.behind).await;
    p.node(p.behind).read_org_remotely(&target, true);
    let moving = p.lagging(&target, lag).await;
    let app = p.app.clone();
    let on = at
        .apps()
        .app_move(&app, &third, Some(false), Some(&mut p.a));
    let on = on.await.err().map(status_of);
    let held_by = has(&p);
    moving.ends().await;
    assert_eq!(
        held_by,
        [false, lag == Lag::Landed, false],
        "answered {on:?}"
    );
    assert_eq!(on, Some(503));
    until(EVENTUALLY, "root shows the move", || {
        p.node(p.behind).sys(|s| s.apps.records[&app].org == target)
    })
    .await;
    let on = at
        .apps()
        .app_move(&app, &third, Some(false), Some(&mut p.a));
    let _moved = on.await.unwrap();
    assert_eq!(has(&p), [false, false, true]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_is_moved_on_only_from_the_organization_that_has_it() {
    an_app_is_moved_on_only_from_the_organization_that_has_it_in(Lag::Landed).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_is_moved_on_only_from_the_organization_that_has_it_while_it_moves() {
    an_app_is_moved_on_only_from_the_organization_that_has_it_in(Lag::LetGo).await;
}
