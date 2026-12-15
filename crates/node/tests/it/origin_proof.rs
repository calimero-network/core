//! Registering an origin proves its domain: the registrant's org (an instance's origin) or
//! package (a package's) must be named by a TXT record at `_calimero.{host}`, or the node
//! refuses before anything is logged.
//!
//! Builds the component kv fixture `apps/fixture-kv` from this checkout
//! (see `harness/cluster.rs`).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use calimero_node::origin_proof::{fqdn, LookupFailed, OriginDns, TxtLookup};
use futures_util::future::BoxFuture;
use serde_json::json;

use crate::package_origins::{into_catalog, release, status};

use crate::harness::{home_org, signed_up, typed, wire, Cluster};

const KV: &str = "com.test.kv";
const SITE: &str = "https://flags.acme.example";

/// A zone every node of the cluster reads; a name set to `None` fails its lookup.
#[derive(Debug, Default, Clone)]
struct Zone(Arc<Mutex<BTreeMap<String, Option<Vec<String>>>>>);

impl Zone {
    fn set(&self, name: &str, answer: Option<&[&str]>) {
        let answer = answer.map(|a| a.iter().map(|s| (*s).to_owned()).collect());
        let _old = self.0.lock().unwrap().insert(name.to_owned(), answer);
    }
}

impl TxtLookup for Zone {
    fn txt(&self, name: &str) -> BoxFuture<'_, Result<Vec<String>, LookupFailed>> {
        let found = self.0.lock().unwrap().get(name).cloned();
        Box::pin(async move { found.map_or(Ok(Vec::new()), |a| a.ok_or(LookupFailed)) })
    }
}

async fn cluster(zone: &Zone) -> Cluster {
    let zone = zone.clone();
    Cluster::start_with(3, move |cfg| {
        cfg.origin_dns = Some(OriginDns::new(Arc::new(zone.clone())))
    })
    .await
}

/// An instance's origin is registered once its org's record is published, and not for another
/// org's record, no record, or a lookup that fails.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_instances_origin_needs_its_orgs_record() {
    let zone = Zone::default();
    let c = cluster(&zone).await;
    into_catalog(&c, release(KV, "1.0.0")).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let org = wire(alice.orgs().create("acme", None, None).await.unwrap())["orgId"]
        .as_str()
        .unwrap()
        .to_owned();
    let store = alice
        .apps()
        .create(typed(json!({ "name": "flags", "package": KV, "org": org })))
        .await
        .unwrap()
        .app_id;
    let code = |e: calimero_client::Error| (status(&e), e.code().map(str::to_owned));

    let e = alice
        .apps()
        .origin_add(&store, SITE, None, Some(&mut pk))
        .await
        .unwrap_err();
    assert_eq!(
        code(e),
        (422, Some("ORIGIN_NOT_PROVEN".into())),
        "no record"
    );

    zone.set(
        &fqdn("flags.acme.example"),
        Some(&["calimero-origin=org:someone-else"]),
    );
    let e = alice
        .apps()
        .origin_add(&store, SITE, None, Some(&mut pk))
        .await
        .unwrap_err();
    assert_eq!(
        code(e),
        (422, Some("ORIGIN_NOT_PROVEN".into())),
        "another org"
    );

    zone.set(&fqdn("flags.acme.example"), None);
    let e = alice
        .apps()
        .origin_add(&store, SITE, None, Some(&mut pk))
        .await
        .unwrap_err();
    assert_eq!(
        code(e),
        (503, Some("ORIGIN_PROOF_UNAVAILABLE".into())),
        "lookup failure"
    );

    zone.set(
        &fqdn("flags.acme.example"),
        Some(&[&format!("calimero-origin=org:{org}")]),
    );
    let added = wire(
        alice
            .apps()
            .origin_add(&store, SITE, None, Some(&mut pk))
            .await
            .unwrap(),
    );
    assert_eq!(added["origin"], SITE);
}

/// A package's origin is registered once its package's record is published.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_packages_origin_needs_its_packages_record() {
    let zone = Zone::default();
    let c = cluster(&zone).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("alice org", None, None).await.unwrap();
    let _ok = alice
        .packages()
        .upload(release(KV, "1.0.0"), Some(&home_org(&alice).await))
        .await
        .unwrap();

    let e = alice
        .packages()
        .origins_add(KV, SITE, None, None, Some(&mut pk))
        .await
        .unwrap_err();
    assert_eq!(
        (status(&e), e.code()),
        (422, Some("ORIGIN_NOT_PROVEN")),
        "{e}"
    );

    zone.set(
        &fqdn("flags.acme.example"),
        Some(&[&format!("calimero-origin=package:{KV}")]),
    );
    let added = wire(
        alice
            .packages()
            .origins_add(KV, SITE, None, None, Some(&mut pk))
            .await
            .unwrap(),
    );
    assert_eq!(added["origin"], SITE);
}
