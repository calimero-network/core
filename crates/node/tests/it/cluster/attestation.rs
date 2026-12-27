//! Quotes: the KMS a node verified, the attestation forms, and floods of
//! attestations that must not stall clients or peers.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use super::*;
use axum::extract::RawQuery;
use axum::routing::get;
use calimero_node::node::{Node, PeerIdentity, Unidentified, CALLER_ATTEST_WAIT};
use calimero_node::testing;

/// A node that took its keys from mero-kms reports what it verified of that
/// KMS, but only to a client that asks (`purpose=kms`), and only inside the
/// quote: the record is bound into the report data with the transport key, so
/// a relay that swaps, adds or strips it fails the same check that attests the
/// key. Not asking (every client before this) gets the report data it always
/// has, and a node with no record answers as an older node does.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_node_reports_the_kms_it_verified_inside_its_quote() {
    use calimero_client::attest::{report_data, verify, AttestationDoc, KmsKeys};
    use calimero_tee_attestation::KmsEvidence;

    let reported = KmsKeys {
        storage: Some(KmsEvidence {
            kms_host: "kms.internal:8080".into(),
            release: "2.4.1".into(),
            profile: Some("locked-read-only".into()),
            mrtd: "aa".repeat(48),
            rtmr0: "00".repeat(48),
            rtmr1: "11".repeat(48),
            rtmr2: "22".repeat(48),
            rtmr3: "33".repeat(48),
            tcb_status: Some("UpToDate".into()),
            quote_sha256: "44".repeat(32),
            verified_at: 1_790_000_000,
            mock: false,
        }),
        disk: None,
    };
    let given = reported.clone();
    let c = Cluster::start_with(1, move |cfg| cfg.kms_keys = given.clone()).await;
    let plain = reqwest::Client::new();
    let mock = Policy {
        allow_mock: true,
        ..Policy::default()
    };
    let attest = |url: String, purpose: Option<&'static str>| {
        let plain = plain.clone();
        async move {
            let nonce = calimero_identity::random::<32>();
            let mut request = format!("{url}attestation?nonce={}", hex::encode(nonce));
            if let Some(p) = purpose {
                request.push_str(&format!("&purpose={p}"));
            }
            let doc: AttestationDoc = plain
                .get(request)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json()
                .await
                .unwrap();
            (nonce, doc)
        }
    };

    let (nonce, doc) = attest(c.urls[0].clone(), Some("kms")).await;
    assert_eq!(doc.kms.as_ref(), Some(&reported));
    verify(&doc, &nonce, &mock)
        .await
        .expect("the record is bound into the quote");
    let mut swapped = doc.clone();
    if let Some(storage) = swapped.kms.as_mut().and_then(|k| k.storage.as_mut()) {
        storage.release = "2.3.1".into();
    }
    assert!(
        verify(&swapped, &nonce, &mock).await.is_err(),
        "a swapped record"
    );
    let stripped = AttestationDoc {
        kms: None,
        ..doc.clone()
    };
    assert!(
        verify(&stripped, &nonce, &mock).await.is_err(),
        "a stripped record"
    );

    // Not asked: no record, and the report data every older client checks.
    let (nonce, doc) = attest(c.urls[0].clone(), None).await;
    assert!(doc.kms.is_none());
    let quote =
        base64::Engine::decode(&base64::engine::general_purpose::STANDARD, &doc.quote).unwrap();
    let key: [u8; 32] = hex::decode(&doc.transport_key).unwrap().try_into().unwrap();
    let header = calimero_client::attest::MOCK_QUOTE_HEADER.len();
    assert_eq!(
        quote[header..header + 64],
        report_data(&nonce, &[0; 32], &key),
        "unchanged for a client that does not ask"
    );
    verify(&doc, &nonce, &mock)
        .await
        .expect("an unasked attestation");

    // A node with no record answers `purpose=kms` as a node from before it.
    let bare = Cluster::start(1).await;
    let (nonce, doc) = attest(bare.urls[0].clone(), Some("kms")).await;
    assert!(doc.kms.is_none());
    verify(&doc, &nonce, &mock)
        .await
        .expect("no record, no binding");
}

/// Anyone may ask for `/attestation`, in the clear and without a credential,
/// and a TDX quote blocks the thread that makes it for about a second. More
/// requests than the runtime has workers, each sent again as soon as it is
/// answered, must not stall the node: `/health` keeps answering promptly, a
/// system write commits and no election starts; past a short queue the node
/// answers `503 BUSY` with `Retry-After: 1`. All three nodes share the test's
/// four workers, as a node's tasks share its runtime.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_flood_of_attestations_does_not_stall_the_node() {
    const FLOODERS: usize = 16;
    const FLOOD: Duration = Duration::from_secs(5);
    let c = Cluster::start(3).await;
    let node = |i: usize| &c.nodes[i].as_ref().unwrap().node;
    // A first account, so the system group is known to commit.
    let _ = signed_up(&c, 1, "alice").await;
    let before: Vec<u64> = (0..3).map(|i| node(i).system.status().term).collect();

    calimero_node::testing::slow_quotes(&node(0).config.public_url, Duration::from_secs(1));
    let flooded = c.urls[0].clone();
    let until = std::time::Instant::now() + FLOOD;
    let flooders: Vec<_> = (0..FLOODERS)
        .map(|_| {
            let url = flooded.clone();
            tokio::spawn(async move {
                let http = reqwest::Client::builder()
                    .timeout(Duration::from_secs(30))
                    .build()
                    .unwrap();
                let (mut ok, mut busy) = (0_u32, 0_u32);
                while std::time::Instant::now() < until {
                    let nonce = hex::encode(calimero_identity::random::<32>());
                    let Ok(r) = http
                        .get(format!("{url}attestation?nonce={nonce}"))
                        .send()
                        .await
                    else {
                        continue;
                    };
                    let status = r.status().as_u16();
                    let retry_after = r
                        .headers()
                        .get(reqwest::header::RETRY_AFTER)
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    let body: Value = r.json().await.unwrap_or_default();
                    match status {
                        200 => ok += 1,
                        503 if body["error"] == "BUSY" && retry_after.as_deref() == Some("1") => {
                            busy += 1;
                        }
                        _ => panic!("/attestation answered {status} {retry_after:?} {body}"),
                    }
                }
                (ok, busy)
            })
        })
        .collect();

    // Meanwhile: a system write through another node, and `/health` of the
    // flooded node and of another, every 200 ms.
    let write = {
        let client = c.client(1);
        tokio::spawn(async move {
            let started = std::time::Instant::now();
            let mut pk = SoftAuthenticator::new("localhost", ORIGIN);
            let signed = client.sign_up(&mut pk, "bob-during-a-flood").await;
            (signed.map(|_| ()), started.elapsed())
        })
    };
    let http = reqwest::Client::new();
    let mut slowest = Duration::ZERO;
    while std::time::Instant::now() < until {
        for url in [&c.urls[0], &c.urls[1]] {
            let started = std::time::Instant::now();
            let answer = tokio::time::timeout(
                Duration::from_secs(5),
                http.get(format!("{url}health")).send(),
            )
            .await;
            let took = started.elapsed();
            assert!(
                matches!(answer, Ok(Ok(ref r)) if r.status().is_success()),
                "{url}health did not answer during the flood: {answer:?}"
            );
            slowest = slowest.max(took);
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(
        slowest < Duration::from_millis(500),
        "/health took {slowest:?} during the flood"
    );
    let (signed, took) = write.await.unwrap();
    signed.expect("a system write commits during the flood");
    assert!(
        took < Duration::from_secs(5),
        "the system write took {took:?}"
    );
    let (mut ok, mut busy) = (0, 0);
    for f in flooders {
        let (o, b) = f.await.unwrap();
        ok += o;
        busy += b;
    }
    let after: Vec<u64> = (0..3).map(|i| node(i).system.status().term).collect();
    eprintln!(
        "flood: /health at most {slowest:?}, system write {took:?}, attestations {ok} answered and {busy} busy, terms {before:?} -> {after:?}"
    );
    assert_eq!(
        after, before,
        "the system group held an election during the flood"
    );
    assert!(ok > 0, "no attestation was answered during the flood");
    assert!(
        busy > 0,
        "no attestation was refused BUSY during the flood ({ok} answered)"
    );
}

/// Anonymous `/attestation` requests that keep a node's quote queue full, each
/// quote taking a second as a TDX quote does, must not keep the cluster's
/// own nodes from attesting it: a node that restarts during the flood opens
/// its channel to the flooded node (attesting it on the way) and reaches a route
/// every node answers (the system index is the leader's alone), while the
/// anonymous requests past the queue are `503 BUSY`.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_flood_of_attestations_does_not_keep_peers_from_attesting() {
    const FLOODERS: usize = 40;
    let mut c = Cluster::start(3).await;
    let _ = signed_up(&c, 1, "alice").await;
    let slow = c.nodes[0].as_ref().unwrap().node.config.public_url.clone();
    calimero_node::testing::slow_quotes(&slow, Duration::from_secs(1));
    let flooded = c.urls[0].clone();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flooders: Vec<_> = (0..FLOODERS)
        .map(|_| {
            let (url, stop) = (flooded.clone(), std::sync::Arc::clone(&stop));
            tokio::spawn(async move {
                let http = reqwest::Client::new();
                let (mut ok, mut busy) = (0_u32, 0_u32);
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    let nonce = hex::encode(calimero_identity::random::<32>());
                    let Ok(r) = http
                        .get(format!("{url}attestation?nonce={nonce}"))
                        .send()
                        .await
                    else {
                        continue;
                    };
                    match r.status().as_u16() {
                        200 => ok += 1,
                        503 => busy += 1,
                        s => panic!("/attestation answered {s}"),
                    }
                }
                (ok, busy)
            })
        })
        .collect();
    // The queue is full before node 2 restarts.
    tokio::time::sleep(Duration::from_secs(2)).await;

    c.restart(1).await;
    let started = std::time::Instant::now();
    let reached = tokio::time::timeout(
        Duration::from_secs(20),
        c.nodes[1].as_ref().unwrap().node.peer_post(
            &flooded,
            "internal/usage/today",
            &json!({ "day": 0 }),
        ),
    )
    .await;
    let took = started.elapsed();
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let (mut ok, mut busy) = (0, 0);
    for f in flooders {
        let (o, b) = f.await.unwrap();
        ok += o;
        busy += b;
    }
    eprintln!("peer channel after {took:?}: {reached:?}; anonymous {ok} answered, {busy} busy");
    assert!(
        busy > 0,
        "the anonymous queue was never full ({ok} answered)"
    );
    match reached.expect("the restarted node reached the flooded one in time") {
        Ok(_) => {}
        // The restart can move system leadership, and the route answers from
        // the system group's leader. That answer came over the attested
        // channel, past the peer gate, so the channel opened all the same.
        Err(e)
            if e.downcast_ref::<calimero_node::error::ApiError>()
                .is_some_and(|a| a.status == 503 && a.message.contains("not the leader")) => {}
        Err(e) => panic!("the restarted node attested the flooded one during the flood: {e:#}"),
    }
}

/// Anonymous `/attestation` requests that keep a node's quote queue full,
/// each quote taking a second as a TDX quote does, must not keep a new client
/// from connecting: each new `Client` attests the node (its interval quote,
/// with its own nonce signed by the key that quote binds) and signs in.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn new_clients_attest_and_sign_in_while_the_quote_queue_is_full() {
    const LOADERS: usize = 40;
    const CLIENTS: usize = 5;
    let c = Cluster::start(3).await;
    let (_alice, mut pk) = signed_up(&c, 0, "alice").await;
    let loaded = c.nodes[0].as_ref().unwrap().node.config.public_url.clone();
    calimero_node::testing::slow_quotes(&loaded, Duration::from_secs(1));
    let url = c.urls[0].clone();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let loaders: Vec<_> = (0..LOADERS)
        .map(|_| {
            let (url, stop) = (url.clone(), std::sync::Arc::clone(&stop));
            tokio::spawn(async move {
                let http = reqwest::Client::new();
                let mut busy = 0_u32;
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    let nonce = hex::encode(calimero_identity::random::<32>());
                    let Ok(r) = http
                        .get(format!("{url}attestation?nonce={nonce}"))
                        .send()
                        .await
                    else {
                        continue;
                    };
                    if r.status().as_u16() == 503 {
                        busy += 1;
                    }
                }
                busy
            })
        })
        .collect();
    // The queue is full before the first client connects.
    tokio::time::sleep(Duration::from_secs(2)).await;

    let mut failed = Vec::new();
    for _ in 0..CLIENTS {
        let client = c.client(0);
        let answer = tokio::time::timeout(Duration::from_secs(10), client.sign_in(&mut pk)).await;
        match answer {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => failed.push(format!("{e:#}")),
            Err(_) => failed.push("no answer in 10 s".to_owned()),
        }
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let mut busy = 0;
    for l in loaders {
        busy += l.await.unwrap();
    }
    assert!(busy > 0, "the anonymous quote queue was never full");
    assert!(
        failed.is_empty(),
        "{} of {CLIENTS} new clients could not attest and sign in: {failed:?}",
        failed.len()
    );
}

/// `/attestation` answers both forms, and each verifies under the shared
/// check: without `form` (a client of an earlier release) a quote over the
/// caller's nonce and no `interval`, byte for byte as before; with
/// `form=interval` the interval quote and its signature over the nonce. A
/// `purpose` keeps the per-request quote, and an unknown form is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn attestation_answers_the_per_request_and_the_interval_form() {
    let c = Cluster::start(1).await;
    let http = reqwest::Client::new();
    let policy = Policy {
        allow_mock: true,
        ..Policy::default()
    };
    let get = |query: String| {
        let (http, url) = (http.clone(), c.urls[0].clone());
        async move {
            http.get(format!("{url}attestation?{query}"))
                .send()
                .await
                .unwrap()
        }
    };
    let nonce = calimero_identity::random::<32>();

    let old: calimero_client::attest::AttestationDoc = get(format!("nonce={}", hex::encode(nonce)))
        .await
        .json()
        .await
        .unwrap();
    assert!(old.interval.is_none(), "{old:?}");
    calimero_client::attest::verify(&old, &nonce, &policy)
        .await
        .expect("the per-request form verifies");

    // The node makes its first interval quote as it starts.
    let mut interval = None;
    for _ in 0..50 {
        let doc: calimero_client::attest::AttestationDoc =
            get(format!("nonce={}&form=interval", hex::encode(nonce)))
                .await
                .json()
                .await
                .unwrap();
        if doc.interval.is_some() {
            interval = Some(doc);
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let interval = interval.expect("an interval answer");
    calimero_client::attest::verify(&interval, &nonce, &policy)
        .await
        .expect("the interval form verifies");
    assert!(
        calimero_client::attest::verify(&interval, &[0; 32], &policy)
            .await
            .is_err(),
        "an interval answer verified for another nonce"
    );

    let receipts: Value = get(format!(
        "nonce={}&form=interval&purpose=receipts",
        hex::encode(nonce)
    ))
    .await
    .json()
    .await
    .unwrap();
    assert!(receipts.get("interval").is_none(), "{receipts}");
    assert!(receipts["receiptKey"].is_string(), "{receipts}");

    let bad = get(format!("nonce={}&form=daily", hex::encode(nonce))).await;
    assert_eq!(bad.status().as_u16(), 400);
    let body: Value = bad.json().await.unwrap();
    assert_eq!(body["error"], "BAD_FORM", "{body}");
}

/// Stop node `i` and take its port: the kernel takes connections there, and nothing answers.
async fn freeze(c: &mut Cluster, i: usize) -> std::net::TcpListener {
    c.stop(i).await;
    let port = c.urls[i].parse::<reqwest::Url>().unwrap().port().unwrap();
    harness::poll::found(harness::poll::EVENTUALLY, "its port is free", || {
        std::net::TcpListener::bind(("127.0.0.1", port)).ok()
    })
    .await
}

/// Callers are attested independently of each other: while one that never answers is asked, a claim
/// that does not hold is refused, each time. More claims than attestations may be under way take
/// one place when they name one node. The node that never answers is not refused for good.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_caller_is_judged_while_another_does_not_attest() {
    let mut c = Cluster::start(3).await;
    let _silent = freeze(&mut c, 1).await;
    let node = std::sync::Arc::clone(&c.nodes[0].as_ref().unwrap().node);
    let mut silent = std::pin::pin!(node.identify_peer([9; 32], 2));
    assert!(futures_util::poll!(&mut silent).is_pending());
    let mut strangers: Vec<_> = (100..200)
        .map(|k| Box::pin(node.identify_peer([k; 32], 2)))
        .collect();
    for claim in &mut strangers {
        assert!(futures_util::poll!(claim).is_pending());
    }
    let unknown = node.identify_peer([9; 32], 77).await;
    assert_eq!(unknown, Err(Unidentified::Refused), "no such node");
    for _ in 0..2 {
        let judged = node.identify_peer([8; 32], 3).await;
        assert_eq!(judged, Err(Unidentified::Refused));
        assert!(futures_util::poll!(&mut silent).is_pending());
    }
    let late = tokio::time::timeout(CALLER_ATTEST_WAIT * 2, silent).await;
    assert_eq!(late.expect("it is given up"), Err(Unidentified::NotNow));
    let strangers = futures_util::future::join_all(strangers).await;
    assert!(strangers.iter().all(|s| *s == Err(Unidentified::NotNow)));
}

/// Node 9 of a cluster of one, which never calls anyone: another cluster's node answers for it.
struct Guest {
    c: Cluster,
    node: Arc<Node>,
    ops: Client,
    key: [u8; 32],
    /// Whether its address answers what it is asked from now on.
    answers: Arc<AtomicBool>,
    _real: Cluster,
    _address: tokio::task::JoinHandle<std::io::Result<()>>,
}

impl Guest {
    async fn start() -> Self {
        let (c, real) = tokio::join!(Cluster::start(1), Cluster::start(1));
        let answers = Arc::new(AtomicBool::new(true));
        let (url, open) = (real.urls[0].clone(), Arc::clone(&answers));
        let address = axum::Router::new().route(
            "/attestation",
            get(move |RawQuery(q): RawQuery| {
                let url = format!("{url}attestation?{}", q.unwrap_or_default());
                let open = open.load(Ordering::SeqCst);
                async move {
                    if !open {
                        std::future::pending::<()>().await;
                    }
                    let doc: Value = reqwest::get(url).await.unwrap().json().await.unwrap();
                    axum::Json(doc)
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = format!("http://{}/", listener.local_addr().unwrap());
        let _address = tokio::spawn(async move { axum::serve(listener, address).await });
        let running = |c: &Cluster| Arc::clone(&c.nodes[0].as_ref().unwrap().node);
        let guest = Self {
            node: running(&c),
            ops: ops(&c).await,
            key: running(&real).transport.static_key().public(),
            answers,
            c,
            _real: real,
            _address,
        };
        guest.register(&addr).await;
        guest
    }

    async fn register(&self, addr: &str) {
        let ops = self.ops.ops();
        let sign = Some(&harness::operator_sign as _);
        let added = ops.register_node(9, addr, None, None, None, sign).await;
        let _ = added.unwrap();
        assert_eq!(self.node.sys(|s| s.fleet.nodes[&9].addr.clone()), addr);
    }

    async fn remove(&self) {
        // Refused while a copy has yet to learn its group's voters.
        let leader = system_leader(&self.c).await as u64 + 1;
        super::removal::remove(&self.c, leader, 9).await.unwrap();
    }

    fn hold_checks(&self, hold: bool) {
        testing::hold_caller_checks(
            &self.c.nodes[0].as_ref().unwrap().node.config.data_dir,
            hold,
        );
    }

    /// Its call, once the check of its attestation waits.
    async fn held_call(&self) -> tokio::task::JoinHandle<Result<PeerIdentity, Unidentified>> {
        self.hold_checks(true);
        let (node, key) = (Arc::clone(&self.node), self.key);
        let call = tokio::spawn(async move { node.identify_peer(key, 9).await });
        harness::poll::until(harness::poll::EVENTUALLY, "its check waits", || {
            testing::parked_caller_checks(&self.node.config.data_dir) == 1
        })
        .await;
        call
    }
}

/// A check that takes longer than its callers wait ends all the same, and what it found counts for
/// the next call.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_check_that_outlasts_its_callers_is_remembered() {
    let g = Guest::start().await;
    let call = g.held_call().await;
    assert_eq!(call.await.unwrap(), Err(Unidentified::NotNow));
    // Nothing but the check under way can tell its key now.
    g.answers.store(false, Ordering::SeqCst);
    g.hold_checks(false);
    let deadline = tokio::time::Instant::now() + harness::poll::EVENTUALLY;
    let mut known = g.node.identify_peer(g.key, 9).await;
    while known.is_err() && tokio::time::Instant::now() < deadline {
        known = g.node.identify_peer(g.key, 9).await;
    }
    assert!(known.is_ok(), "{known:?}");
}

/// The key an address attests is remembered only if the cluster still has the node there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_node_that_moved_during_its_check_is_not_known_by_its_old_address() {
    let g = Guest::start().await;
    let call = g.held_call().await;
    // Nothing listens there.
    g.register("http://127.0.0.1:1/").await;
    g.hold_checks(false);
    assert_eq!(call.await.unwrap(), Err(Unidentified::NotNow));
    let again = g.node.identify_peer(g.key, 9).await;
    assert_eq!(again, Err(Unidentified::NotNow));
}

/// A node removed while it is checked is served nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_node_removed_during_its_check_is_not_known() {
    let g = Guest::start().await;
    let call = g.held_call().await;
    g.remove().await;
    g.hold_checks(false);
    let called = call.await.unwrap();
    assert!(called.is_err(), "{called:?}");
    let again = g.node.identify_peer(g.key, 9).await;
    assert_eq!(again, Err(Unidentified::Refused));
}

/// ... nor is one removed when its check just ended.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_node_removed_right_after_its_check_is_refused() {
    let g = Guest::start().await;
    let dir = &g.node.config.data_dir;
    testing::hold_checked_callers(dir, true);
    let (node, key) = (Arc::clone(&g.node), g.key);
    let call = tokio::spawn(async move { node.identify_peer(key, 9).await });
    harness::poll::until(harness::poll::EVENTUALLY, "its check ended", || {
        testing::parked_checked_callers(dir) == 1
    })
    .await;
    g.remove().await;
    testing::hold_checked_callers(dir, false);
    assert_eq!(call.await.unwrap(), Err(Unidentified::Refused));
}

/// A wrong claim is refused, and the key its check found counts for the node itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_a_wrong_claim_had_checked_counts_for_the_node() {
    let g = Guest::start().await;
    let wrong = g.node.identify_peer([9; 32], 9).await;
    assert_eq!(wrong, Err(Unidentified::Refused));
    // Nothing but that check can tell its key now.
    g.answers.store(false, Ordering::SeqCst);
    let known = g.node.identify_peer(g.key, 9).await;
    assert!(known.is_ok(), "{known:?}");
}
