//! The node's consent page: an app asks its user to approve something only
//! the account holder may approve (an upgrade, a mero-tee release, outbound
//! prefixes), the node serves a page of its own on its own origin showing
//! node-side facts only, and the person's passkey assertion there is the
//! consent, bound to exactly what the page showed.
//!
//! Builds the component fixtures `apps/fixture-kv`, `notes-v1` and `notes-v2`
//! from this checkout (see `harness/cluster.rs`).

use calimero_identity::testing::SoftAuthenticator;
use calimero_node::api::Pending;
use serde_json::{json, Value};

use crate::harness;

use calimero_client::Request;
use harness::{fixture, home_org, kv_wasm, signed_up, typed, wire, Cluster, ORIGIN};
use reqwest::Method;

mod account_page;
mod bytes_egress;
mod capabilities;
mod delegation;
mod install;
mod orgs;
mod page;
mod private_releases;
mod public_links;
mod release_approvals;
mod units;
mod update_classes;
mod upgrades;

const PACKAGE: &str = "com.test.notes";

/// What a release declares beyond its code.
#[derive(Default)]
struct Declares<'a> {
    outbound: &'a [&'a str],
    frontend: Option<&'a str>,
    aliases: &'a [&'a str],
    /// `upgrades: publisher`.
    publisher_upgrades: bool,
    /// `uses`, as the manifest's JSON.
    uses: Option<Value>,
    /// The display name (default `Notes`).
    name: Option<&'a str>,
    /// `bytes.egress`.
    bytes_egress: bool,
    /// `visitors.bodies`.
    visitor_bodies: bool,
}

/// A signed single-service `.mpk` of `PACKAGE`, and its manifest's hash.
fn release(
    version: &str,
    wasm: &[u8],
    key: &ed25519_dalek::SigningKey,
    d: &Declares<'_>,
) -> (Vec<u8>, String) {
    release_of(PACKAGE, version, wasm, key, d)
}

/// [`release`] of `package`.
fn release_of(
    package: &str,
    version: &str,
    wasm: &[u8],
    key: &ed25519_dalek::SigningKey,
    d: &Declares<'_>,
) -> (Vec<u8>, String) {
    let sha = |b: &[u8]| hex::encode(calimero_identity::sha256(b));
    let manifest = calimero_bundle::BundleManifest {
        version: "1.0".to_owned(),
        package: package.to_owned(),
        app_version: version.to_owned(),
        signer_id: Some(calimero_bundle::derive_signer_id_did_key(
            key.verifying_key().as_bytes(),
        )),
        min_runtime_version: "0.1.0".to_owned(),
        metadata: Some(calimero_bundle::BundleMetadata {
            name: d.name.unwrap_or("Notes").to_owned(),
            description: None,
            author: Some("Example".to_owned()),
            icon: None,
            tags: Vec::new(),
            license: None,
            category: None,
            guide: None,
        }),
        handlers: None,
        build_info: None,
        interfaces: None,
        wasm: Some(calimero_bundle::BundleArtifact {
            path: "app.wasm".to_owned(),
            hash: sha(wasm),
            size: wasm.len() as u64,
        }),
        abi: None,
        compute: None,
        links: d.frontend.map(|f| calimero_bundle::BundleLinks {
            frontend: Some(f.to_owned()),
            github: None,
            docs: None,
        }),
        frontend: None,
        frontend_aliases: d.aliases.iter().map(|a| (*a).to_owned()).collect(),
        outbound: d.outbound.iter().map(|u| (*u).to_owned()).collect(),
        secrets: None,
        uses: d.uses.clone().map(|u| serde_json::from_value(u).unwrap()),
        upgrades: d
            .publisher_upgrades
            .then_some(calimero_bundle::UpgradeAuthority::Publisher),
        instance_org: None,
        guests: None,
        lineage: None,
        services: None,
        files: None,
        bytes: d
            .bytes_egress
            .then_some(calimero_bundle::BundleBytes { egress: true }),
        visitors: d.visitor_bodies.then_some(calimero_bundle::BundleVisitors {
            presence: false,
            events: false,
            bodies: true,
        }),
        recipes: Vec::new(),
        signature: None,
    };
    let mut manifest = serde_json::to_value(&manifest).unwrap();
    calimero_bundle::sign_manifest_json(&mut manifest, key).unwrap();
    let hash = hex::encode(calimero_bundle::compute_bundle_hash(
        &calimero_bundle::canonicalize_manifest(&manifest).unwrap(),
    ));
    let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
        Vec::new(),
        flate2::Compression::default(),
    ));
    for (name, bytes) in [
        ("manifest.json", serde_json::to_vec(&manifest).unwrap()),
        ("app.wasm", wasm.to_vec()),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_path(name).unwrap();
        header.set_size(bytes.len() as u64);
        header.set_cksum();
        tar.append(&header, bytes.as_slice()).unwrap();
    }
    (tar.into_inner().unwrap().finish().unwrap(), hash)
}

/// `wasm` with a custom section named `tag`: another module that runs the same.
fn variant(wasm: &[u8], tag: &str) -> Vec<u8> {
    let mut out = wasm.to_vec();
    out.push(0);
    out.push(u8::try_from(1 + tag.len()).unwrap());
    out.push(u8::try_from(tag.len()).unwrap());
    out.extend_from_slice(tag.as_bytes());
    out
}

fn status(e: &calimero_client::Error) -> u16 {
    e.to_string()[..3].parse().unwrap()
}

/// The page's origin, from the url a request answered.
pub(crate) fn origin(url: &str) -> String {
    url::Url::parse(url).unwrap().origin().ascii_serialization()
}

/// The arguments the node's pending challenge `id` commits to.
fn challenge_args(c: &Cluster, id: &str) -> Value {
    for r in c.nodes.iter().flatten() {
        if let Some(Pending::Confirm { args, method, .. }) =
            r.node.challenges.lock().unwrap().get(id)
        {
            let mut v: Value = serde_json::from_slice(args).unwrap();
            v["__method"] = json!(method);
            return v;
        }
    }
    panic!("no pending challenge {id}");
}

/// A browser on the page: plain HTTP to the node's own origin, no session.
pub(crate) struct Page {
    http: reqwest::Client,
    url: String,
}

impl Page {
    pub(crate) fn new(url: &str) -> Self {
        Self {
            http: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap(),
            url: url.to_owned(),
        }
    }

    pub(crate) async fn model(&self) -> Value {
        let r = self
            .http
            .get(format!("{}/model", self.url))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        r.json().await.unwrap()
    }

    pub(crate) async fn post(&self, what: &str, body: Value) -> (u16, Value) {
        let r = self
            .http
            .post(format!("{}/{what}", self.url))
            .header("origin", origin(&self.url))
            .json(&body)
            .send()
            .await
            .unwrap();
        (r.status().as_u16(), r.json().await.unwrap_or(Value::Null))
    }

    /// Approve with `key` (the person's passkey on the page's origin): the
    /// 412, then the assertion over its challenge. Answers the second reply
    /// and the arguments the challenge committed to.
    pub(crate) async fn approve(
        &self,
        c: &Cluster,
        key: &mut SoftAuthenticator,
    ) -> ((u16, Value), Value) {
        self.approve_with(c, key, json!({})).await
    }

    /// [`Self::approve`] with `body`'s fields (a chosen `org`) on both posts.
    async fn approve_with(
        &self,
        c: &Cluster,
        key: &mut SoftAuthenticator,
        body: Value,
    ) -> ((u16, Value), Value) {
        let (code, asked) = self.post("approve", body.clone()).await;
        assert_eq!(code, 412, "{asked}");
        assert_eq!(asked["error"], "CONFIRM_REQUIRED");
        let d = &asked["details"];
        let id = d["challengeId"].as_str().unwrap();
        let args = challenge_args(c, id);
        let challenge = calimero_identity::from_b64url(d["challenge"].as_str().unwrap()).unwrap();
        let assertion = key.assert(&challenge);
        let mut confirm = body;
        confirm["confirm"] = json!({ "challengeId": id, "assertion": assertion });
        let answer = self.post("approve", confirm).await;
        (answer, args)
    }
}

/// `POST path` with `body` over the client's sealed transport, as JSON.
#[allow(
    clippy::result_large_err,
    reason = "the client's own error, passed through for the test to read its status"
)]
async fn post(
    c: &calimero_client::Client,
    path: &str,
    body: Value,
) -> Result<Value, calimero_client::Error> {
    c.transport()
        .json(Request::new(Method::POST, path).json(body))
        .await
}

/// `GET path` until `done` holds of the answer: an approval is written
/// through one node, and the node asked applies it a moment later.
async fn get_until(
    c: &calimero_client::Client,
    path: &str,
    done: impl Fn(&Value) -> bool,
) -> Value {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        let last = get(c, path).await;
        if let Ok(v) = &last {
            if done(v) {
                return v.clone();
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "{path} never got there; last answer {last:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

/// `GET path` over the client's sealed transport, as JSON.
#[allow(
    clippy::result_large_err,
    reason = "the client's own error, passed through for the test to read its status"
)]
async fn get(c: &calimero_client::Client, path: &str) -> Result<Value, calimero_client::Error> {
    c.transport().json(Request::new(Method::GET, path)).await
}

/// The organization routes these tests call, over the client's sealed
/// transport (the hand-written methods are gone).
#[allow(
    clippy::result_large_err,
    reason = "the client's own error, passed through for the test to read its status"
)]
trait Routes {
    async fn post(&self, path: &str, body: Value) -> Result<Value, calimero_client::Error>;
    async fn get(&self, path: &str) -> Result<Value, calimero_client::Error>;
    async fn delete(&self, path: &str) -> Result<Value, calimero_client::Error>;
    async fn delete_with_body(
        &self,
        path: &str,
        body: Value,
    ) -> Result<Value, calimero_client::Error>;
    async fn post_confirmed(
        &self,
        path: &str,
        body: Value,
        passkey: &mut SoftAuthenticator,
    ) -> Result<Value, calimero_client::Error>;
}

#[allow(
    clippy::result_large_err,
    reason = "the client's own error, passed through for the test to read its status"
)]
impl Routes for calimero_client::Client {
    async fn post(&self, path: &str, body: Value) -> Result<Value, calimero_client::Error> {
        post(self, path, body).await
    }

    async fn get(&self, path: &str) -> Result<Value, calimero_client::Error> {
        get(self, path).await
    }

    async fn delete(&self, path: &str) -> Result<Value, calimero_client::Error> {
        self.transport()
            .json(Request::new(Method::DELETE, path))
            .await
    }

    async fn delete_with_body(
        &self,
        path: &str,
        body: Value,
    ) -> Result<Value, calimero_client::Error> {
        self.transport()
            .json(Request::new(Method::DELETE, path).json(body))
            .await
    }

    async fn post_confirmed(
        &self,
        path: &str,
        body: Value,
        passkey: &mut SoftAuthenticator,
    ) -> Result<Value, calimero_client::Error> {
        self.transport()
            .confirmed(Request::new(Method::POST, path).json(body), passkey)
            .await
    }
}

/// A consent request of `kind` over `subject` from `app`, returning to
/// `back`: its answer, or the refusal's status.
async fn ask(
    app: &calimero_client::Client,
    back: &str,
    kind: &str,
    subject: Value,
) -> Result<Value, u16> {
    app.post(
        "consent/requests",
        json!({ "kind": kind, "subject": subject, "returnTo": back }),
    )
    .await
    .map_err(|e| status(&e))
}

/// Ask `kind` from `app` and approve it on the node's page with `key` (the
/// person's passkey there): the page's model, the arguments its challenge
/// committed to, and what `/result` answers the app.
async fn approved(
    c: &Cluster,
    app: &calimero_client::Client,
    back: &str,
    kind: &str,
    subject: Value,
    key: &mut SoftAuthenticator,
) -> (Value, Value, Value) {
    let made = ask(app, back, kind, subject).await.unwrap();
    let id = made["requestId"].as_str().unwrap().to_owned();
    let page = Page::new(made["url"].as_str().unwrap());
    let model = page.model().await;
    assert_eq!(model["kind"], kind, "{model}");
    let ((code, done), args) = page.approve(c, key).await;
    assert_eq!(code, 200, "{kind}: {done}");
    let result = app.get(&format!("consent/{id}/result")).await.unwrap();
    assert_eq!(result["status"], "approved", "{result}");
    assert_eq!(result["kind"], kind, "{result}");
    (model, args, result)
}

/// A refused request's status.
async fn refused(app: &calimero_client::Client, back: &str, kind: &str, subject: Value) -> u16 {
    ask(app, back, kind, subject).await.unwrap_err()
}

/// The account id `c` is signed in as.
async fn account_of(c: &calimero_client::Client) -> String {
    c.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// A chat app (its frontend: package-bound sessions) and its "server" (an
/// organization) that Alice owns, with Bob and Carol as members and a team.
/// The setup goes through Alice's own client, before the app's sessions copy
/// the passkeys.
struct Server {
    c: Cluster,
    org: String,
    team: String,
    alice: calimero_client::Client,
    alice_id: String,
    bob_id: String,
    carol_id: String,
    /// The app's sessions.
    alice_app: calimero_client::Client,
    bob_app: calimero_client::Client,
    carol_app: calimero_client::Client,
    /// Each person's passkey on the node's consent page.
    alice_page: SoftAuthenticator,
    bob_page: SoftAuthenticator,
    back: String,
}

impl Server {
    async fn start() -> Self {
        let c = Cluster::start_with(3, |cfg| {
            cfg.apps_domain = Some("localhost".into());
            cfg.attestation_verifier_url = Some("https://verify.calimero.network".into());
        })
        .await;
        let (alice, mut alice_key) = signed_up(&c, 0, "alice").await;
        let _org = alice.orgs().create("alice org", None, None).await.unwrap();
        let (bob, bob_key) = signed_up(&c, 2, "bob").await;
        let (carol, carol_key) = signed_up(&c, 2, "carol").await;
        let (alice_id, bob_id, carol_id) = (
            account_of(&alice).await,
            account_of(&bob).await,
            account_of(&carol).await,
        );
        let publisher = ed25519_dalek::SigningKey::from_bytes(&[12; 32]);
        let (v1, _) = release("1.0.0", &kv_wasm(), &publisher, &Declares::default());
        let _ = alice.packages().upload(v1, None).await.unwrap();

        let org = alice
            .post("orgs", json!({ "name": "guild" }))
            .await
            .unwrap()["orgId"]
            .as_str()
            .unwrap()
            .to_owned();
        let team = alice
            .post(
                &format!("orgs/{org}/teams"),
                json!({ "name": "general", "join": "invite" }),
            )
            .await
            .unwrap()["teamId"]
            .as_str()
            .unwrap()
            .to_owned();
        for who in [&bob, &carol] {
            let inv = alice
                .post_confirmed(
                    &format!("orgs/{org}/invites"),
                    json!({ "role": "member" }),
                    &mut alice_key,
                )
                .await
                .unwrap();
            let token = inv["token"].as_str().unwrap();
            let _r = who
                .post(&format!("invites/{token}/redeem"), json!({}))
                .await
                .unwrap();
        }
        // Bob's name in the server, as its admins see him.
        let _r = bob
            .post(
                &format!("orgs/{org}/members/{bob_id}/metadata"),
                json!({ "metadata": { "name": "Bobby" } }),
            )
            .await
            .unwrap();

        let port = url::Url::parse(&c.urls[1]).unwrap().port().unwrap();
        let app_origin = format!(
            "http://{}.localhost:{port}",
            calimero_node::app_host::label(PACKAGE)
        );
        let back = format!("{app_origin}/1.0.0/");
        let page_origin = origin(&c.urls[1]);
        let signed_in_app = |key: &SoftAuthenticator| {
            let client = c.client(1);
            let in_app = SoftAuthenticator::with_key(key, "localhost", &app_origin);
            (client, in_app)
        };
        let (alice_app, mut a) = signed_in_app(&alice_key);
        let _s = alice_app.sign_in(&mut a).await.unwrap();
        let (bob_app, mut b) = signed_in_app(&bob_key);
        let _s = bob_app.sign_in(&mut b).await.unwrap();
        let (carol_app, mut k) = signed_in_app(&carol_key);
        let _s = carol_app.sign_in(&mut k).await.unwrap();
        Self {
            alice_page: SoftAuthenticator::with_key(&a, "localhost", &page_origin),
            bob_page: SoftAuthenticator::with_key(&b, "localhost", &page_origin),
            c,
            org,
            team,
            alice,
            alice_id,
            bob_id,
            carol_id,
            alice_app,
            bob_app,
            carol_app,
            back,
        }
    }

    /// What `/orgs/{org}` answers Alice once `done` holds of it.
    async fn org_until(&self, done: impl Fn(&Value) -> bool) -> Value {
        get_until(&self.alice, &format!("orgs/{}", self.org), done).await
    }

    /// What `/orgs/{org}/invites` answers Alice once `done` holds of it.
    async fn invites_until(&self, done: impl Fn(&Value) -> bool) -> Value {
        get_until(&self.alice, &format!("orgs/{}/invites", self.org), done).await
    }
}

/// A unit whose member's release is uninstalled, under a `secondApprover` policy: alice's
/// organization holds `notes` on `PACKAGE@1.0.0`, which created `store` on
/// `com.test.c8-kv@0.1.0`; `PACKAGE@2.0.0` no longer creates it, so the store stays where it
/// is and the move is green while the log holds its release. Then `0.1.0` is uninstalled
/// (`0.1.1` still ships its WASM), and the move cannot be classified. Answers the
/// organization and `notes`.
async fn unit_with_an_uninstalled_member(
    alice: &calimero_client::Client,
    alice_pk: &mut SoftAuthenticator,
    seed: u8,
) -> (String, String) {
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[seed; 32]);
    let kv = "com.test.c8-kv";
    // 2.0.0 no longer creates the store, which therefore stays where it is: the move is
    // green while the log holds the store's release.
    for (package, version, d) in [
        (kv, "0.1.0", Declares::default()),
        (kv, "0.1.1", Declares::default()),
        (
            PACKAGE,
            "1.0.0",
            Declares {
                uses: Some(
                    json!({ "store": { "package": kv, "range": "^0.1", "version": "0.1.0" } }),
                ),
                ..Declares::default()
            },
        ),
        (PACKAGE, "2.0.0", Declares::default()),
    ] {
        let (mpk, _) = release_of(package, version, &kv_wasm(), &publisher, &d);
        let _ = alice
            .packages()
            .upload(mpk, Some(&home_org(alice).await))
            .await
            .unwrap();
    }
    let org = home_org(alice).await;
    let made = alice
        .apps()
        .create(typed(
            json!({ "name": "notes", "package": PACKAGE, "version": "1.0.0", "org": org }),
        ))
        .await
        .map(wire)
        .unwrap();
    let notes = made["appId"].as_str().unwrap().to_owned();
    let update = get(alice, &format!("apps/{notes}/update")).await.unwrap();
    assert_eq!(update["available"]["class"], "green", "{update}");
    let _set = alice
        .transport()
        .confirmed(
            Request::new(Method::POST, format!("orgs/{org}/upgrade-policy").as_str())
                .json(json!({ "policy": { "secondApprover": true } })),
            alice_pk,
        )
        .await
        .unwrap();
    // The store's release goes; 0.1.1 still ships its WASM.
    let _gone = alice
        .packages()
        .version_uninstall(kv, "0.1.0")
        .await
        .unwrap();
    (org, notes)
}
