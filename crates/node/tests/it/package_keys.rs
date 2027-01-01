//! Package keys: an API key held to one package, with `org` in one organization
//! (`POST /auth/apikeys { package, org? }`).
//!
//! Builds the component kv fixture `apps/fixture-kv` from this checkout
//! (see `harness/cluster.rs`).

#![allow(
    clippy::result_large_err,
    reason = "the helpers pass on calimero_client::Error as the client returns it"
)]
use std::time::Duration;

use calimero_client::types::ViewsRequestConsistency;
use calimero_client::{Client, Error, Request};
use calimero_identity::testing::SoftAuthenticator;
use futures_util::StreamExt;
use reqwest::Method;
use serde_json::{json, Value};

use calimero_node::system::Deployers;

use crate::common::{mpk_with, mpk_with_bytes_egress, ops_signed, with_key, PUBLISHER};
use crate::harness;

use harness::{kv_wasm, signed_up, typed, wire, Cluster};

const CHAT: &str = "com.test.chat";
const DOCS: &str = "com.test.docs";

/// Alice with an organization `home`, an instance of chat and one of docs in it.
struct World {
    c: Cluster,
    alice: Client,
    pk: SoftAuthenticator,
    home: String,
    chat: String,
    docs: String,
}

impl World {
    async fn start() -> Self {
        Self::on(Cluster::start(3).await).await
    }

    async fn on(c: Cluster) -> Self {
        let (alice, pk) = signed_up(&c, 0, "alice").await;
        let key = ed25519_dalek::SigningKey::from_bytes(&PUBLISHER);
        for package in [CHAT, DOCS] {
            let mpk = mpk_with(package, "1.0.0", &kv_wasm(), None, &key);
            let _ok = alice.packages().upload(mpk, None).await.unwrap();
        }
        let home = new_org(&alice, "Home").await;
        let chat = make(
            &alice,
            json!({ "name": "chat", "package": CHAT, "org": home }),
        )
        .await;
        let docs = make(
            &alice,
            json!({ "name": "docs", "package": DOCS, "org": home }),
        )
        .await;
        Self {
            c,
            alice,
            pk,
            home,
            chat: chat.unwrap(),
            docs: docs.unwrap(),
        }
    }

    /// Two people approve an update of `app`, unless it changes nothing they must see.
    async fn two_approvers(&mut self, app: &str) {
        let policy = Request::new(Method::POST, format!("apps/{app}/upgrade-policy"))
            .json(json!({ "policy": { "secondApprover": true } }));
        let set = self.alice.transport().confirmed(policy, &mut self.pk).await;
        let _set: Value = set.unwrap();
    }

    /// The key `body` asks for, approved with Alice's passkey, on a client of another node.
    async fn key(&mut self, body: Value) -> Client {
        with_key(self.c.client(1), &self.alice, &mut self.pk, body).await
    }
}

async fn ask(client: &Client, body: &Value, pk: &mut SoftAuthenticator) -> Result<Value, Error> {
    let req = Request::new(Method::POST, "auth/apikeys").json(body.clone());
    client.transport().confirmed(req, pk).await
}

async fn new_org(client: &Client, name: &str) -> String {
    let made = client.orgs().create(name, None, None).await.map(wire);
    made.unwrap()["orgId"].as_str().unwrap().to_owned()
}

async fn make(client: &Client, body: Value) -> Result<String, Error> {
    client.apps().create(typed(body)).await.map(|a| a.app_id)
}

async fn read(client: &Client, path: &str) -> Result<Value, Error> {
    client
        .transport()
        .json(Request::new(Method::GET, path))
        .await
}

async fn set(client: &Client, app: &str) -> Result<(), Error> {
    let args = json!({ "key": "k", "value": "v" });
    let called = client.apps().call(app, "set", Some(args), None, None, None);
    called.await.map(drop)
}

async fn get(client: &Client, app: &str) -> Result<Value, Error> {
    let strong = Some(ViewsRequestConsistency::Strong);
    let args = Some(json!({ "key": "k" }));
    let read = client.apps().view(app, "get", args, strong, None).await;
    read.map(|v| v.result)
}

/// The ids of the apps `client` lists.
async fn listed(client: &Client) -> Vec<String> {
    let page = client.apps().list(None, None, None, None).await.map(wire);
    let mut ids: Vec<String> = page.unwrap()["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["appId"].as_str().unwrap().to_owned())
        .collect();
    ids.sort();
    ids
}

fn sorted(ids: &[&str]) -> Vec<String> {
    let mut ids: Vec<String> = ids.iter().map(|id| (*id).to_owned()).collect();
    ids.sort();
    ids
}

fn refused<T: std::fmt::Debug>(answer: Result<T, Error>, code: &str, what: &str) {
    let e = answer.expect_err(what);
    assert_eq!(e.code(), Some(code), "{what}: {e}");
}

/// The key reads, writes and makes instances of its package, one made after it included, and
/// reaches nothing of any other package.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_package_key_reaches_and_makes_its_packages_instances_only() {
    let mut w = World::start().await;
    let key = w.key(json!({ "label": "backend", "package": CHAT })).await;

    set(&key, &w.chat).await.unwrap();
    assert_eq!(get(&key, &w.chat).await.unwrap(), json!("v"));
    let later = make(
        &w.alice,
        json!({ "name": "later", "package": CHAT, "org": w.home }),
    );
    let later = later.await.unwrap();
    set(&key, &later).await.unwrap();
    let own = make(
        &key,
        json!({ "name": "own", "package": CHAT, "org": w.home }),
    );
    let own = own.await.unwrap();
    set(&key, &own).await.unwrap();
    assert_eq!(listed(&key).await, sorted(&[&w.chat, &later, &own]));

    refused(get(&key, &w.docs).await, "FORBIDDEN", "read another app");
    refused(set(&key, &w.docs).await, "FORBIDDEN", "call another app");
    refused(
        key.apps().get(&w.docs).await,
        "FORBIDDEN",
        "another app's record",
    );
    let other = make(&key, json!({ "name": "x", "package": DOCS, "org": w.home }));
    refused(other.await, "FORBIDDEN", "make another app");
    let signer = ed25519_dalek::SigningKey::from_bytes(&PUBLISHER);
    let release = mpk_with(CHAT, "2.0.0", &kv_wasm(), None, &signer);
    let install = key.packages().upload(release, None);
    refused(install.await, "FORBIDDEN", "install a release");
    let bundle = key.packages().bundle_put(kv_wasm());
    refused(bundle.await, "FORBIDDEN", "upload a bundle");
    let metadata = key.orgs().metadata(&w.home, json!({ "a": 1 }));
    refused(metadata.await, "FORBIDDEN", "change its organization");
    let empty = new_org(&w.alice, "Empty").await;
    let usage = key.auth().usage().await.map(wire).unwrap();
    assert!(
        usage["fileBytes"].get(&empty).is_none(),
        "an organization without its app: {usage}"
    );
    refused(
        key.orgs().usage(&empty).await,
        "NOT_FOUND",
        "the usage of an organization without its app",
    );
    let report = key
        .orgs()
        .apps(&w.home, None, None)
        .await
        .map(wire)
        .unwrap();
    let reported = report["items"].as_array().unwrap();
    assert_eq!(reported.len(), 3, "{report}");
    assert!(
        reported.iter().all(|a| a["app"] != json!(w.docs)),
        "{report}"
    );
}

/// Held to an organization too, the key reaches its package's instances there and in no other,
/// makes them there, and learns nothing of another organization.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_package_key_held_to_an_organization_stays_in_it() {
    let mut w = World::start().await;
    let other = new_org(&w.alice, "Other").await;
    let elsewhere = make(
        &w.alice,
        json!({ "name": "prod", "package": CHAT, "org": other }),
    );
    let elsewhere = elsewhere.await.unwrap();
    let key = w.key(json!({ "package": CHAT, "org": w.home })).await;

    set(&key, &w.chat).await.unwrap();
    refused(
        get(&key, &elsewhere).await,
        "FORBIDDEN",
        "read the other organization's",
    );
    refused(
        set(&key, &elsewhere).await,
        "FORBIDDEN",
        "call the other organization's",
    );
    refused(
        get(&key, &w.docs).await,
        "FORBIDDEN",
        "read another app in its own",
    );
    // Naming no organization, an instance goes to the key's, though its account is in two.
    let own = make(&key, json!({ "name": "own", "package": CHAT }))
        .await
        .unwrap();
    let record = w.alice.apps().get(&own).await.map(wire).unwrap();
    assert_eq!(record["org"], json!(w.home), "{record}");
    let there = make(&key, json!({ "name": "x", "package": CHAT, "org": other }));
    refused(there.await, "FORBIDDEN", "make one in the other");
    let fresh = json!({ "name": "x", "package": CHAT, "newOrg": { "name": "New" } });
    refused(
        make(&key, fresh).await,
        "FORBIDDEN",
        "make one with a new organization",
    );
    assert_eq!(listed(&key).await, sorted(&[&w.chat, &own]));

    let _home = key.orgs().get(&w.home, None, None).await.unwrap();
    refused(
        key.orgs().get(&other, None, None).await,
        "NOT_FOUND",
        "read the other",
    );
    refused(
        key.orgs().usage(&other).await,
        "NOT_FOUND",
        "the other's usage",
    );
    refused(
        key.orgs().apps(&other, None, None).await,
        "NOT_FOUND",
        "the other's apps",
    );
    let usage = key.auth().usage().await.map(wire).unwrap();
    let counted = usage["fileBytes"].as_object().unwrap();
    assert!(counted.contains_key(&w.home), "{usage}");
    assert!(!counted.contains_key(&other), "{usage}");
    let me = key.auth().me().await.map(wire).unwrap();
    let orgs = me["orgs"].as_array().unwrap();
    assert_eq!(orgs.len(), 1, "{me}");
    assert_eq!(orgs[0]["orgId"], json!(w.home), "{me}");
}

/// In an organization that holds other apps too, the key reads the upgrades of its own package
/// and none of another's: no run, update policy or approval naming it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_package_key_reads_its_own_packages_upgrades_only() {
    let mut w = World::start().await;
    let signer = ed25519_dalek::SigningKey::from_bytes(&PUBLISHER);
    let mut runs = Vec::new();
    for (package, app) in [(CHAT, w.chat.clone()), (DOCS, w.docs.clone())] {
        let next = mpk_with(package, "2.0.0", &kv_wasm(), None, &signer);
        let _ok = w.alice.packages().upload(next, None).await.unwrap();
        w.two_approvers(&app).await;
        let to = typed(json!({ "package": package, "version": "2.0.0" }));
        let run = w.alice.orgs().upgrade(&w.home, to, Some(&mut w.pk)).await;
        runs.push(run.map(wire).unwrap()["runId"].as_str().unwrap().to_owned());
    }
    let key = w.key(json!({ "package": CHAT, "readOnly": true })).await;

    let org = key.orgs().get(&w.home, None, None).await.map(wire).unwrap();
    let names = |field: &str| -> Vec<&String> {
        let of = org[field].as_object();
        of.map(|o| o.keys().collect()).unwrap_or_default()
    };
    assert_eq!(names("upgradeRuns"), [&runs[0]], "{org}");
    assert_eq!(names("appUpgradePolicies"), [&w.chat], "{org}");
    let _own = key
        .orgs()
        .upgrade_status(&w.home, &runs[0], None, None)
        .await
        .unwrap();
    refused(
        key.orgs()
            .upgrade_status(&w.home, &runs[1], None, None)
            .await,
        "NOT_FOUND",
        "another package's run",
    );
}

/// An update of another package's instance that waits for its second approval is not shown to
/// the key; its own package's is.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_package_key_reads_its_own_packages_waiting_approvals_only() {
    let mut w = World::start().await;
    let signer = ed25519_dalek::SigningKey::from_bytes(&PUBLISHER);
    for (package, app) in [(CHAT, w.chat.clone()), (DOCS, w.docs.clone())] {
        let next = mpk_with_bytes_egress(package, "2.0.0", &kv_wasm(), &signer);
        let _ok = w.alice.packages().upload(next, None).await.unwrap();
        w.two_approvers(&app).await;
        let apps = w.alice.apps();
        let approved = apps.approve_upgrade(&app, "2.0.0", None, None, Some(&mut w.pk));
        let _waits = approved.await.unwrap();
    }
    let key = w.key(json!({ "package": CHAT })).await;

    let waiting = |org: Value| -> Vec<String> {
        let of = org["pendingUpgrades"].as_object().unwrap();
        of.keys().cloned().collect()
    };
    let all = w.alice.orgs().get(&w.home, None, None).await.map(wire);
    assert_eq!(waiting(all.unwrap()).len(), 2);
    let own = key.orgs().get(&w.home, None, None).await.map(wire);
    assert_eq!(waiting(own.unwrap()), [w.chat]);
}

/// Of an organization's app teams the key lists its own package's, and of its invites those
/// naming that team alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_package_key_lists_its_own_packages_team_and_invites_only() {
    let mut w = World::start().await;
    let orgs = w.alice.orgs();
    let both =
        json!([{ "package": CHAT, "join": "invite" }, { "package": DOCS, "join": "invite" }]);
    let scoped = orgs.app_teams_scope(&w.home, Some(typed(both)), None, Some(&mut w.pk));
    let _scoped = scoped.await.unwrap();
    let teams = w.alice.orgs().app_team_list(&w.home, None, None).await;
    let teams = teams.map(wire).unwrap();
    let team = |package: &str| {
        let mut rows = teams["items"].as_array().unwrap().iter();
        rows.find(|t| t["package"] == package).unwrap()["teamId"].clone()
    };
    let (chat, docs) = (team(CHAT), team(DOCS));
    for named in [json!([chat]), json!([docs]), json!([chat, docs]), json!([])] {
        let body = typed(json!({ "role": "member", "teams": named }));
        let made = w.alice.orgs().invite_create(&w.home, body, Some(&mut w.pk));
        let _made = made.await.unwrap();
    }
    let key = w.key(json!({ "package": CHAT })).await;

    let listed = key.orgs().app_team_list(&w.home, None, None).await;
    let listed = listed.map(wire).unwrap();
    let invites = key.orgs().invite_list(&w.home, None, None).await;
    let invites = invites.map(wire).unwrap();
    let of = |page: &Value, field: &str| -> Vec<Value> {
        let items = page["items"].as_array().unwrap().iter();
        items.map(|i| i[field].clone()).collect()
    };
    assert_eq!(
        (of(&listed, "teamId"), of(&invites, "teams")),
        (vec![chat.clone()], vec![json!([chat])]),
        "{listed} {invites}"
    );
}

/// Made for confirm methods, the key calls its package's with a passkey, and with one still
/// changes nothing of another app, its organization or the cluster.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_package_key_for_confirm_methods_confirms_its_packages_calls_only() {
    let mut w = World::start().await;
    let key = w
        .key(json!({ "package": CHAT, "allowConfirm": true }))
        .await;
    set(&w.alice, &w.chat).await.unwrap();
    let team = w
        .alice
        .orgs()
        .team_create(&w.home, "t", typed(json!("invite")), None);
    let team = team.await.map(wire).unwrap()["teamId"]
        .as_str()
        .unwrap()
        .to_owned();
    let me = w.alice.auth().me().await.unwrap().account_id;

    let clear = |app: &str| {
        let body = json!({ "method": "clear", "args": {} });
        Request::new(Method::POST, format!("apps/{app}/intents")).json(body)
    };
    let cleared = key.transport().confirmed(clear(&w.chat), &mut w.pk).await;
    let _cleared: Value = cleared.unwrap();
    assert_eq!(get(&key, &w.chat).await.unwrap(), Value::Null);

    let member = Request::new(
        Method::POST,
        format!("orgs/{}/teams/{team}/members", w.home),
    )
    .json(json!({ "account": me, "role": "member" }));
    let deployer =
        Request::new(Method::POST, "deployers").json(json!({ "deployer": { "account": me } }));
    for (beyond, what) in [
        (clear(&w.docs), "another app's confirm method"),
        (member, "a team of its organization"),
        (deployer, "the cluster's deployers"),
    ] {
        // Sent with no passkey: a step-up the node would take answers CONFIRM_REQUIRED.
        refused(key.transport().json(beyond).await, "FORBIDDEN", what);
    }
}

/// Of the cluster's owner, the key reads neither the deployers nor the sign-up invites, which
/// are no app's.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_package_key_of_the_clusters_owner_reads_nothing_of_the_cluster() {
    let c = Cluster::start_with(3, |cfg| cfg.governance.deployers = Deployers::Owner).await;
    let mut w = World::on(c).await;
    let ops = w.c.client(0);
    ops.use_api_key("ops-secret").await;
    let me = w.alice.auth().me().await.unwrap().account_id;
    let owner = json!({ "owner": { "account": me } });
    let _named = ops_signed(&ops, "ops/cluster-owner", owner).await.unwrap();
    let key = w.key(json!({ "package": CHAT })).await;

    for path in ["deployers", "sign-up/invites"] {
        let read = || Request::new(Method::GET, path);
        let _own = w.alice.transport().json(read()).await.unwrap();
        refused(key.transport().json(read()).await, "FORBIDDEN", path);
    }
}

/// The key names and forgets aliases of its own package's instances, and neither takes over nor
/// drops one that names another app.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_package_key_leaves_other_apps_aliases_alone() {
    let mut w = World::start().await;
    let _ok = w.alice.auth().alias_set("main", &w.docs).await.unwrap();
    let key = w.key(json!({ "package": CHAT })).await;

    refused(
        key.auth().alias_set("main", &w.chat).await,
        "FORBIDDEN",
        "take over another app's alias",
    );
    refused(
        key.auth().alias_delete("main").await,
        "FORBIDDEN",
        "drop another app's alias",
    );
    let main = w.alice.auth().alias_get("main").await.unwrap();
    assert_eq!(main.app_id, w.docs);
    let _ok = key.auth().alias_set("own", &w.chat).await.unwrap();
    let _ok = key.auth().alias_delete("own").await.unwrap();
}

/// The other limits still hold on a package key: read-only it writes and makes nothing, scoped to
/// methods it calls those alone and makes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_package_key_keeps_its_other_limits() {
    let mut w = World::start().await;
    let one_more = json!({ "name": "x", "package": CHAT, "org": w.home });

    let reader = w.key(json!({ "package": CHAT, "readOnly": true })).await;
    let _read = get(&reader, &w.chat).await.unwrap();
    refused(
        set(&reader, &w.chat).await,
        "FORBIDDEN",
        "a read-only key writes",
    );
    refused(
        make(&reader, one_more.clone()).await,
        "FORBIDDEN",
        "a read-only key makes one",
    );

    let narrow = w.key(json!({ "package": CHAT, "methods": ["get"] })).await;
    let _read = get(&narrow, &w.chat).await.unwrap();
    refused(
        set(&narrow, &w.chat).await,
        "FORBIDDEN",
        "a method it does not name",
    );
    refused(
        make(&narrow, one_more).await,
        "FORBIDDEN",
        "a key of some methods makes one",
    );
}

/// A key of some methods calls them and learns whose it is; the account's and the organization's
/// own records, which no method names, are not its to read.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_key_of_some_methods_reads_no_account_or_organization() {
    let mut w = World::start().await;
    set(&w.alice, &w.chat).await.unwrap();
    let whole = w.key(json!({ "apps": [w.chat] })).await;
    let narrow = w.key(json!({ "apps": [w.chat], "methods": ["get"] })).await;
    let _read = get(&narrow, &w.chat).await.unwrap();

    let me: Value = read(&narrow, "auth/me").await.unwrap();
    assert_eq!(me["name"], json!("alice"), "{me}");
    for field in ["passkeys", "orgs"] {
        assert_eq!(me[field], json!([]), "{field}: {me}");
    }
    assert_eq!(me["recoveryCode"], json!(false), "{me}");

    let home = &w.home;
    for path in [
        format!("orgs/{home}"),
        format!("orgs/{home}/apps"),
        format!("orgs/{home}/app-teams"),
        format!("orgs/{home}/invites"),
        "auth/apps".to_owned(),
        "auth/usage".to_owned(),
        "auth/aliases".to_owned(),
    ] {
        refused(read(&narrow, &path).await, "FORBIDDEN", &path);
        let _read: Value = read(&whole, &path).await.unwrap();
    }
}

/// A scope that names nothing the account can use, or two limits of which one would be ignored,
/// is refused before the passkey is asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_package_key_that_cannot_be_is_refused_before_the_passkey() {
    let w = World::start().await;
    let (bob, _b) = signed_up(&w.c, 1, "bob").await;
    let bobs = new_org(&bob, "Bob's").await;
    for (body, code) in [
        (
            json!({ "package": CHAT, "apps": [w.chat] }),
            "BAD_PACKAGE_KEY",
        ),
        (
            json!({ "package": CHAT, "upgrades": { "app": w.chat } }),
            "BAD_PACKAGE_KEY",
        ),
        (
            json!({ "package": CHAT, "upgrades": { "app": "missing" } }),
            "BAD_PACKAGE_KEY",
        ),
        (json!({ "org": w.home }), "BAD_PACKAGE_KEY"),
        (json!({ "package": "com.test.none" }), "NOT_FOUND"),
        (json!({ "package": CHAT, "org": "nowhere" }), "NOT_FOUND"),
        (json!({ "package": CHAT, "org": bobs }), "NOT_FOUND"),
    ] {
        // Sent with no passkey: a request the node would go on with answers CONFIRM_REQUIRED.
        let req = Request::new(Method::POST, "auth/apikeys").json(body.clone());
        refused(w.alice.transport().json(req).await, code, &body.to_string());
    }
}

/// An app that leaves the key's organization leaves the key's reach, an event stream it had open
/// included; the app's person still reaches it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_moved_app_leaves_an_organizations_key() {
    let mut w = World::start().await;
    let other = new_org(&w.alice, "Other").await;
    let key = w.key(json!({ "package": CHAT, "org": w.home })).await;
    set(&key, &w.chat).await.unwrap();
    let mut events = Box::pin(key.events(&w.chat, 0).await.unwrap());

    let moved = w
        .alice
        .apps()
        .app_move(&w.chat, &other, None, Some(&mut w.pk));
    let _moved = moved.await.unwrap();
    set(&w.alice, &w.chat).await.unwrap();
    refused(
        get(&key, &w.chat).await,
        "FORBIDDEN",
        "read it after the move",
    );
    let ended = async { while events.next().await.is_some() {} };
    tokio::time::timeout(Duration::from_secs(10), ended)
        .await
        .expect("the key's stream went on after the app left its organization");
}

/// Below the cluster version every node keeps the package in, no package key is made: a node that
/// dropped it would read the key as its account's, held to nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn no_package_key_is_made_while_a_node_would_drop_its_package() {
    let c = Cluster::start_with(3, |cfg| {
        calimero_node::testing::advertise_cluster_version(&cfg.public_url, Some("1.0.18"));
    })
    .await;
    let mut w = World::on(c).await;
    let answer = ask(&w.alice, &json!({ "package": CHAT }), &mut w.pk).await;
    refused(
        answer,
        "FEATURE_NOT_ACTIVE",
        "a package key on an old cluster",
    );
}

/// Through a node that holds no copy of the key's organization (here one told to read it as such
/// a node does), the key is made and creates an instance there as through any other.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_package_key_works_through_a_node_without_its_organization() {
    let mut w = World::start().await;
    let node = &w.c.nodes[0].as_ref().unwrap().node;
    node.read_org_remotely(&w.home, true);
    let refused_org = json!({ "package": CHAT, "org": "nowhere" });
    let answer = ask(&w.alice, &refused_org, &mut w.pk).await;
    refused(answer, "NOT_FOUND", "an organization that does not exist");

    let made = json!({ "package": CHAT, "org": w.home });
    let key = with_key(w.c.client(0), &w.alice, &mut w.pk, made).await;
    let own = make(&key, json!({ "name": "own", "package": CHAT }))
        .await
        .unwrap();
    let record = w.alice.apps().get(&own).await.map(wire).unwrap();
    assert_eq!(record["org"], json!(w.home), "{record}");
}
