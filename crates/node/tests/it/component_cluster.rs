//! A three-node cluster in one process, driven only through the client, over
//! sealed channels, with the real app components (`apps/fixture-*`, `apps/team-space`,
//! built on first use by `common::component`).

use crate::common;

use std::sync::Arc;
use std::time::Duration;

use calimero_client::types::{AppCreateRequest, OrgRole, TeamJoin, ViewsRequestConsistency};
use calimero_client::{Client, Policy, Request};
use calimero_identity::testing::SoftAuthenticator;
use common::{home_org, signed_up, typed, wire, Cluster, ORIGIN};
use futures_util::StreamExt;
use reqwest::Method;
use serde_json::{json, Value};

mod access;
mod calls;
mod catching_up;
mod events;
mod fuel_cap;
mod joining;
mod limits;
mod orgs;
mod outbound;
mod refusals;
mod release_access;
mod replication;
mod secrets;
mod timers;
mod unique_ids;
mod units;
mod upgrades;
mod usage;
mod xcalls;

fn kv_wasm() -> Vec<u8> {
    common::component("fixture-kv")
}

fn wasm(name: &str) -> Vec<u8> {
    common::component(name)
}

pub(crate) async fn strong_view(cl: &Client, app: &str, method: &str, args: Value) -> Value {
    cl.apps()
        .view(
            app,
            method,
            Some(args),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap()
        .result
}

async fn set(cl: &Client, app: &str, v: &str) -> Result<(), Box<calimero_client::Error>> {
    cl.apps()
        .call(
            app,
            "set",
            Some(json!({ "key": "k", "value": v })),
            None,
            None,
            None,
        )
        .await
        .map(drop)
        .map_err(Box::new)
}

/// Every replica has applied the system log as it stands.
async fn all_applied(c: &Cluster) {
    for r in c.nodes.iter().flatten() {
        let applied = r.node.system.status().last_log.unwrap_or(0);
        assert!(
            r.node
                .system
                .wait_applied(applied, Duration::from_secs(5))
                .await
        );
    }
}

/// `who` mints a member invite into `org` naming `teams`, with their passkey.
async fn invite(
    who: &Client,
    org: &str,
    teams: Value,
    pk: &mut SoftAuthenticator,
) -> Result<Value, Box<calimero_client::Error>> {
    who.orgs()
        .invite_create(
            org,
            typed(json!({ "role": "member", "teams": teams })),
            Some(&mut *pk),
        )
        .await
        .map(wire)
        .map_err(Box::new)
}

/// The `u64` a fixture returned: a decimal string in JSON, as
/// every 64-bit integer is ([types](https://calimero-network.github.io/core/build/app-abi/#types)).
fn as_u64(v: &Value) -> u64 {
    v.as_str().unwrap().parse().unwrap()
}

/// `POST /apps/{app}/intents` sent once. `apps().call` sends a call again while the node
/// answers `503`, so a method that always hits its deadline would take seven deadlines
/// and the waits between them there; a test of the timeout itself needs one.
async fn call_once(
    client: &Client,
    app: &str,
    method: &str,
    key: &str,
) -> Result<Value, Box<calimero_client::Error>> {
    client
        .transport()
        .json(
            Request::new(Method::POST, format!("apps/{app}/intents"))
                .json(json!({ "method": method, "args": {}, "idempotencyKey": key })),
        )
        .await
        .map_err(Box::new)
}

/// `(id_term, id_seq, n)` of a `unique_id`, `<leader term>.<call seq>.<n>`
/// ([unique ids](https://calimero-network.github.io/core/build/host-functions/#time-randomness-and-ids)).
fn id_parts(v: &Value) -> (u64, u64, u64) {
    let parts: Vec<u64> = v
        .as_str()
        .unwrap()
        .split('.')
        .map(|p| p.parse().unwrap())
        .collect();
    (parts[0], parts[1], parts[2])
}

const HOUR: i64 = 3_600_000;

/// One applied `beat` tick: `(scheduled, previous, at)`.
type BeatRow = (u64, Option<u64>, u64);

async fn beats(cl: &Client, app: &str) -> Vec<BeatRow> {
    let v = cl
        .apps()
        .view(
            app,
            "beats",
            Some(json!({})),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap()
        .result;
    v.as_array()
        .unwrap()
        .iter()
        .map(|b| {
            (
                as_u64(&b["scheduled"]),
                b["previous"].as_str().map(|p| p.parse().unwrap()),
                as_u64(&b["at"]),
            )
        })
        .collect()
}

/// Waits (up to `secs`) until `beats` has `n` rows.
async fn beats_reach(cl: &Client, app: &str, n: usize, secs: u64) -> Vec<BeatRow> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
    loop {
        if let Ok(v) = cl
            .apps()
            .view(
                app,
                "beats",
                Some(json!({})),
                Some(ViewsRequestConsistency::Strong),
                None,
            )
            .await
        {
            if v.result.as_array().is_some_and(|a| a.len() >= n) {
                return beats(cl, app).await;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "beats never reached {n}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Waits until node `i` has applied past `index` for `app`.
async fn applied_past(c: &Cluster, i: usize, app: &str, index: u64) {
    crate::harness::poll::until(
        crate::harness::poll::EVENTUALLY,
        &format!("node {i} applied past {index}"),
        || c.applied_on(i, app) > index,
    )
    .await;
}

fn slots(rows: &[BeatRow]) -> Vec<u64> {
    rows.iter().map(|r| r.0).collect()
}

/// The bundle the app group of `app` runs on node `i`.
fn running_bundle(c: &Cluster, i: usize, app: &str) -> Option<String> {
    c.nodes[i]
        .as_ref()
        .unwrap()
        .node
        .hosted(app)
        .unwrap()
        .read_local(|m, _| m.state.bundle.clone())
}

/// Node `i`'s group of `app`, once the node (re)started it, up to ~10 s.
async fn hosted_on(
    c: &Cluster,
    i: usize,
    app: &str,
) -> Arc<calimero_log::Group<calimero_node::app::AppMachine>> {
    crate::harness::poll::found(
        crate::harness::poll::EVENTUALLY,
        &format!("node {i} hosts {app}"),
        || c.nodes[i].as_ref().unwrap().node.hosted_even_empty(app),
    )
    .await
}

/// Calls `newId` until one answers (the app may be electing), up to ~10 s.
async fn new_id(cl: &Client, app: &str) -> (u64, u64, u64) {
    for _ in 0..40 {
        if let Ok(r) = cl
            .apps()
            .call(app, "newId", Some(json!({})), None, None, None)
            .await
        {
            return id_parts(&r.result);
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!("no newId answer");
}

/// A signed `.mpk` of `wasm` as `package@version` whose manifest declares the outbound
/// URL prefixes `outbound`, signed by `key`.
pub(crate) fn mpk_declaring(
    package: &str,
    version: &str,
    wasm: &[u8],
    key: &ed25519_dalek::SigningKey,
    outbound: &[&str],
) -> Vec<u8> {
    mpk_full(package, version, wasm, key, outbound, None, Value::Null)
}

/// [`mpk_declaring`], also declaring `uses` (the manifest's JSON for it) in the signed
/// manifest.
pub(crate) fn mpk_using(
    package: &str,
    version: &str,
    wasm: &[u8],
    key: &ed25519_dalek::SigningKey,
    outbound: &[&str],
    uses: Value,
) -> Vec<u8> {
    mpk_full(package, version, wasm, key, outbound, None, uses)
}

/// [`mpk_declaring`], also declaring `secrets` (name -> host, each bound to its `Authorization` header) in the signed manifest.
fn mpk_with_secrets(
    package: &str,
    version: &str,
    wasm: &[u8],
    key: &ed25519_dalek::SigningKey,
    outbound: &[&str],
    secrets: Option<&[(&str, &str)]>,
) -> Vec<u8> {
    mpk_full(package, version, wasm, key, outbound, secrets, Value::Null)
}

/// [`mpk_declaring`], also declaring `secrets` (name -> host, each required and bound to
/// that host's `Authorization: Bearer {}` under its `outbound` prefix's path) and `uses` (the manifest's JSON for it) in the
/// signed manifest.
fn mpk_full(
    package: &str,
    version: &str,
    wasm: &[u8],
    key: &ed25519_dalek::SigningKey,
    outbound: &[&str],
    secrets: Option<&[(&str, &str)]>,
    uses: Value,
) -> Vec<u8> {
    // Each bound under the path of the release's prefix on its host (`/` without one).
    let path_on = |host: &str| {
        outbound
            .iter()
            .filter_map(|o| o.strip_prefix("https://"))
            .find_map(|rest| {
                let (h, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
                (h == host && !path.is_empty()).then_some(path)
            })
            .unwrap_or("/")
    };
    let secrets = secrets.map(|s| {
        s.iter()
            .map(|(name, host)| {
                (
                    (*name).to_owned(),
                    calimero_bundle::BundleSecret {
                        required: true,
                        ..calimero_bundle::BundleSecret::header(
                            host,
                            &[path_on(host)],
                            "authorization",
                            Some("Bearer {}"),
                        )
                    },
                )
            })
            .collect()
    });
    mpk_bound(
        package,
        version,
        (wasm, None),
        key,
        outbound,
        secrets,
        uses,
        (None, None),
    )
}

/// [`mpk_declaring`], also binding `secrets` and declaring `uses` (the manifest's JSON for
/// it) in the signed manifest.
#[allow(clippy::too_many_arguments)]
pub(crate) fn mpk_bound(
    package: &str,
    version: &str,
    wasm: (&[u8], Option<&[u8]>),
    key: &ed25519_dalek::SigningKey,
    outbound: &[&str],
    secrets: Option<std::collections::BTreeMap<String, calimero_bundle::BundleSecret>>,
    uses: Value,
    extras: (
        Option<calimero_bundle::BundleBytes>,
        Option<serde_json::Value>,
    ),
) -> Vec<u8> {
    let args = (package, version, wasm, key, outbound, secrets, uses, extras);
    mpk_bound_for(args, None)
}

/// [`mpk_bound`] whose manifest declares `guests`.
#[allow(clippy::type_complexity)]
pub(crate) fn mpk_bound_for(
    (package, version, (wasm, compute), key, outbound, secrets, uses, (bytes, files)): (
        &str,
        &str,
        (&[u8], Option<&[u8]>),
        &ed25519_dalek::SigningKey,
        &[&str],
        Option<std::collections::BTreeMap<String, calimero_bundle::BundleSecret>>,
        Value,
        (
            Option<calimero_bundle::BundleBytes>,
            Option<serde_json::Value>,
        ),
    ),
    guests: Option<calimero_bundle::GuestPolicy>,
) -> Vec<u8> {
    use sha2::Digest;
    let manifest = calimero_bundle::BundleManifest {
        version: "1.0".to_owned(),
        package: package.to_owned(),
        app_version: version.to_owned(),
        signer_id: Some(calimero_bundle::derive_signer_id_did_key(
            key.verifying_key().as_bytes(),
        )),
        min_runtime_version: "0.1.0".to_owned(),
        metadata: None,
        handlers: None,
        build_info: None,
        interfaces: None,
        wasm: Some(calimero_bundle::BundleArtifact {
            path: "app.wasm".to_owned(),
            hash: hex::encode(sha2::Sha256::digest(wasm)),
            size: wasm.len() as u64,
        }),
        abi: None,
        compute: compute.map(|c| calimero_bundle::BundleArtifact {
            path: "compute.wasm".to_owned(),
            hash: hex::encode(sha2::Sha256::digest(c)),
            size: c.len() as u64,
        }),
        links: None,
        frontend: None,
        frontend_aliases: Vec::new(),
        upgrades: None,
        instance_org: None,
        guests,
        lineage: None,
        outbound: outbound.iter().map(|u| (*u).to_owned()).collect(),
        secrets,
        uses: serde_json::from_value(uses).unwrap(),
        services: None,
        files,
        bytes,
        visitors: None,
        recipes: Vec::new(),
        signature: None,
    };
    let mut manifest = serde_json::to_value(&manifest).unwrap();
    calimero_bundle::sign_manifest_json(&mut manifest, key).unwrap();
    let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
        Vec::new(),
        flate2::Compression::default(),
    ));
    let mut entries = vec![
        ("manifest.json", serde_json::to_vec(&manifest).unwrap()),
        ("app.wasm", wasm.to_vec()),
    ];
    entries.extend(compute.map(|c| ("compute.wasm", c.to_vec())));
    for (name, bytes) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_path(name).unwrap();
        header.set_size(bytes.len() as u64);
        header.set_cksum();
        tar.append(&header, bytes.as_slice()).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap()
}

/// Polls view `method` until `done` holds of its result.
pub(crate) async fn eventually(
    cl: &Client,
    app: &str,
    method: &str,
    args: Value,
    done: impl Fn(&Value) -> bool,
) -> Value {
    let (args, done) = (&args, &done);
    crate::harness::poll::eventually(
        crate::harness::poll::EVENTUALLY,
        method,
        move || async move {
            let v = strong_view(cl, app, method, args.clone()).await;
            if done(&v) {
                Ok(v)
            } else {
                Err(v)
            }
        },
    )
    .await
}

/// What `app`'s next enrich request sent for `ECHO_KEY`: the lengths of the values the echo
/// saw filled in (`secretBytes`), each redacted from what came back.
async fn echoed_secret(cl: &Client, app: &str, round: &mut u32) -> Value {
    let got = echo_answer(cl, app, round).await;
    let echo: Value = serde_json::from_str(&got[4..]).unwrap();
    echo["secretBytes"].clone()
}

/// The answer `app` kept of its next enrich request to the echo: its status, then the echo.
async fn echo_answer(cl: &Client, app: &str, round: &mut u32) -> String {
    *round += 1;
    let key = format!("k{round}");
    let _r = cl
        .apps()
        .call(
            app,
            "set",
            Some(json!({ "key": key, "value": "acme.com" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let _r = cl
        .apps()
        .call(
            app,
            "startEnrich",
            Some(json!({ "key": key })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let got = eventually(cl, app, "enrichment", json!({ "key": key }), |v| {
        v.is_string()
    })
    .await;
    let got = got.as_str().unwrap();
    assert!(
        got.starts_with("200 ") && got.contains("[redacted]"),
        "{got}"
    );
    got.to_owned()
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

/// `who`'s account id.
async fn account_id(who: &Client) -> String {
    who.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// A deployment of `who`'s own, created with its passkey: its id.
async fn own_deployment(who: &Client, pk: &mut SoftAuthenticator) -> String {
    let owner = json!({ "account": account_id(who).await });
    who.deployments()
        .create("labs", typed(owner), Some(pk))
        .await
        .map(wire)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// An instance named `name` of `package` from `deployment`, made by `who`.
#[allow(
    clippy::result_large_err,
    reason = "the client's own error type, as its route methods return it"
)]
async fn from_offer(
    who: &Client,
    deployment: &str,
    package: &str,
) -> Result<Value, calimero_client::Error> {
    who.apps()
        .create(AppCreateRequest {
            name: Some("from-offer".to_owned()),
            deployment: Some(deployment.to_owned()),
            package: Some(package.to_owned()),
            ..AppCreateRequest::default()
        })
        .await
        .map(wire)
}

/// `GET /apps/{app}/usage` through `cl`: today's row and the 30 days before it.
async fn app_usage(cl: &Client, app: &str) -> Value {
    cl.apps().usage(app).await.map(wire).unwrap()
}

/// A usage figure: a decimal string, never a JSON number.
fn figure(v: &Value) -> u64 {
    v.as_str()
        .unwrap_or_else(|| panic!("not a decimal string: {v}"))
        .parse()
        .unwrap()
}

/// The runs and fuel of every day of an app's usage answer, today included.
fn usage_totals(u: &Value) -> (u64, u64) {
    let days = u["days"].as_array().unwrap().iter().chain([&u["today"]]);
    days.fold((0, 0), |(runs, fuel), d| {
        (runs + figure(&d["runs"]), fuel + figure(&d["fuel"]))
    })
}

/// The finished WASM runs of `kind` on the test's nodes, and their wall time together
/// (`calimero_wasm_run_duration_seconds`: one registry per process).
async fn runs_of(c: &Cluster, kind: &str) -> (u64, Duration) {
    let addr = c.nodes[0].as_ref().unwrap().metrics_addr.unwrap();
    let text = reqwest::get(format!("http://{addr}/metrics"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let sample = |what: &str| {
        let head = format!("calimero_wasm_run_duration_seconds_{what}{{kind=\"{kind}\"}} ");
        text.lines()
            .find_map(|l| l.strip_prefix(&head))
            .map_or("0", str::trim)
            .to_owned()
    };
    (
        sample("count").parse().unwrap(),
        Duration::from_secs_f64(sample("sum").parse().unwrap()),
    )
}

/// Sets the cluster's `maxFuelPerDeveloperPerDay` through the ops API (a decimal
/// string).
async fn set_fuel_limit(ops: &Client, limit: u64) {
    let mut quotas = ops.ops().quotas_get().await.map(wire).unwrap();
    quotas["maxFuelPerDeveloperPerDay"] = json!(limit.to_string());
    let _ok = ops
        .ops()
        .quotas_set(typed(quotas), Some(&common::operator_sign))
        .await
        .unwrap();
}

/// Waits until every running node reads `limit` as the fuel quota.
async fn fuel_limit_everywhere(c: &Cluster, limit: u64) {
    crate::harness::poll::until(
        crate::harness::poll::EVENTUALLY,
        "the fuel quota reached every node",
        || {
            c.nodes.iter().flatten().all(|r| {
                r.node.sys(|s| {
                    serde_json::to_value(&s.fleet.quotas).unwrap()["maxFuelPerDeveloperPerDay"]
                        == json!(limit.to_string())
                })
            })
        },
    )
    .await;
}

/// The usage of the developer `app` is billed to: its organization's (an
/// instance made without naming one is in its owner's personal organization),
/// else the account's own, for an app from before outside any organization.
async fn developer_usage(cl: &Client, app: &str) -> Value {
    let org = cl.apps().get(app).await.map(wire).unwrap()["org"]
        .as_str()
        .unwrap()
        .to_owned();
    cl.orgs().usage(&org).await.map(wire).unwrap()
}

/// An organization named `name` that `owner` creates; answers its id.
pub(crate) async fn new_org(owner: &Client, name: &str) -> String {
    owner
        .orgs()
        .create(name, None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// `who` joins `org` as `role` through an invite `admin` mints with its passkey.
pub(crate) async fn join_org(
    admin: &Client,
    admin_pk: &mut SoftAuthenticator,
    who: &Client,
    org: &str,
    role: &str,
) {
    let token = admin
        .orgs()
        .invite_create(org, typed(json!({ "role": role })), Some(&mut *admin_pk))
        .await
        .map(wire)
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let _r = who.orgs().invite_redeem(&token).await.unwrap();
}

/// Calls `app` through `cl` until one answers (the system may be electing).
async fn warm(cl: &Client, app: &str) {
    for _ in 0..80 {
        if cl
            .apps()
            .call(
                app,
                "set",
                Some(json!({ "key": "warm", "value": "w" })),
                None,
                None,
                None,
            )
            .await
            .is_ok()
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!("{app} never answered");
}
