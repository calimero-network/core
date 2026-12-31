//! Watching an action's answer arrive: `GET /apps/{app}/actions/{id}/stream` streams the
//! redacted text of the answer the action streams from its upstream, to the account that
//! started it only, from whichever node it asks.
//!
//! The upstream is the `[outbound.testing]` echo host, which streams a request's body back
//! as events `{"text"}`; `apps/fixture-kv`'s `stream` action asks it for one, its release
//! binding `ECHO_KEY` into the body and declaring the text at `/text`.

use std::time::Duration;

use calimero_client::types::OrgRole;
use calimero_client::{Client, Request};
use calimero_identity::testing::SoftAuthenticator;
use futures_util::{Stream, StreamExt};
use reqwest::Method;
use serde_json::{json, Value};

use crate::component_cluster::{eventually, strong_view};
use crate::egress::approved_app_binding;
use crate::harness::{signed_up, typed, wire, Cluster};

const KEY: &str = "s3cret-value"; // the echo host's `ECHO_KEY`, as `approved_app_binding` sets it

/// [`approved_app_binding`] with `ECHO_KEY` sent in the body's `key`, the text at `/text`.
async fn streaming_app() -> (Cluster, Client, SoftAuthenticator, String, String) {
    let binding = calimero_bundle::BundleSecret {
        required: true,
        stream: Some(calimero_bundle::BundleStream {
            text: "/text".to_owned(),
        }),
        ..calimero_bundle::BundleSecret::body_field("echo.outbound.test", &["/v1/"], "key")
    };
    approved_app_binding(Some([("ECHO_KEY".to_owned(), binding)].into())).await
}

/// Starts `stream` for `prompt` as `cl`, `chunk` characters an event `pace_ms` apart: the
/// action's id.
async fn start_stream(cl: &Client, app: &str, prompt: &str, chunk: u32, pace_ms: u32) -> String {
    cl.apps()
        .call(
            app,
            "startStream",
            Some(json!({ "prompt": prompt, "chunk": chunk, "paceMs": pace_ms })),
            None,
            None,
            None,
        )
        .await
        .unwrap()
        .result
        .as_str()
        .unwrap()
        .to_owned()
}

/// Every `(event, data)` the stream sends until it closes.
async fn read_all(stream: impl Stream<Item = (String, String, Value)>) -> Vec<(String, Value)> {
    let collect = stream
        .map(|(_id, kind, data)| (kind, data))
        .collect::<Vec<_>>();
    tokio::time::timeout(Duration::from_secs(30), collect)
        .await
        .expect("the stream closes")
}

/// The `text` of the events named `kind`, in order.
fn texts<'a>(events: impl IntoIterator<Item = &'a (String, Value)>, kind: &str) -> Vec<String> {
    events
        .into_iter()
        .filter(|(k, _)| k == kind)
        .map(|(_, d)| d["text"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_starter_watches_a_streamed_answer_arrive_redacted_from_any_node() {
    let (c, alice, mut pk, _org, app) = streaming_app().await;
    let prompt = "the capital of France is Paris";
    // Three characters an event: the key is split across events at every phase.
    let id = start_stream(&alice, &app, prompt, 3, 0).await;

    let leader = c.app_leader(&app).expect("a leader");
    for i in [leader, (leader + 1) % 3] {
        let on = c.client(i);
        let _s = on.sign_in(&mut pk).await.unwrap();
        let events = read_all(on.action_stream(&app, &id).await.unwrap()).await;
        let kinds: Vec<&str> = events.iter().map(|(k, _)| k.as_str()).collect();
        let (end, deltas) = kinds.split_last().expect("events");
        assert!(
            deltas.iter().all(|k| *k == "delta") && deltas.len() > 1,
            "node {i}: {kinds:?}"
        );
        assert_eq!(*end, "end", "node {i}");
        assert_eq!(events.last().unwrap().1, json!({ "failed": null }));
        let pieces = texts(&events, "delta");
        assert!(
            pieces.iter().all(|p| !p.contains(KEY)),
            "node {i}: {pieces:?}"
        );
        let echoed: Value = serde_json::from_str(&pieces.concat()).expect("the echoed body");
        assert_eq!(
            echoed,
            json!({ "prompt": prompt, "key": "[redacted]" }),
            "node {i}"
        );
    }

    let answer = eventually(&alice, &app, "enrichment", json!({ "key": id }), |v| {
        v.is_string()
    })
    .await;
    let answered: Vec<(String, Value)> = answer
        .as_str()
        .unwrap()
        .split("\n\n")
        .filter_map(|e| e.strip_prefix("data: "))
        .map(|d| ("delta".to_owned(), serde_json::from_str(d).unwrap()))
        .collect();
    let whole: Value = serde_json::from_str(&texts(&answered, "delta").concat()).unwrap();
    assert_eq!(
        whole["prompt"], prompt,
        "the app still gets the whole answer"
    );
    assert!(!answer.as_str().unwrap().contains(KEY));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn only_the_starter_watches_and_a_revoked_credential_stops_watching() {
    let (c, alice, mut pk, org, app) = streaming_app().await;

    // Bob reaches the app, as a member of its organization, on a session and a key.
    let (bob, mut bob_pk) = signed_up(&c, 1, "bob").await;
    let bob_id = wire(bob.auth().me().await.unwrap())["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let _ = alice
        .orgs()
        .set_member(&org, &bob_id, OrgRole::Member, Some(&mut pk))
        .await
        .unwrap();
    let bob_key = bob
        .auth()
        .apikey_create(typed(json!({ "label": "ci" })), Some(&mut bob_pk))
        .await
        .unwrap()
        .key;
    let bob_machine = c.client(2);
    bob_machine.use_api_key(&bob_key).await;

    let prompt = "w".repeat(40);
    let id = start_stream(&alice, &app, &prompt, 1, 300).await;
    let _view = bob
        .apps()
        .view(&app, "enrichment", Some(json!({ "key": id })), None, None)
        .await
        .expect("Bob reaches the app");
    for (who, cl) in [("a member", &bob), ("another account's key", &bob_machine)] {
        let e = cl.action_stream(&app, &id).await.err().expect("refused");
        assert_eq!(e.code(), Some("NOT_FOUND"), "{who}: {e}");
        let none = cl
            .action_stream(&app, "no-such-action")
            .await
            .err()
            .unwrap();
        assert_eq!(
            none.code(),
            e.code(),
            "{who}: as an action that does not exist"
        );
    }

    // Alice watches on her own key, which she revokes once the answer has begun.
    let (key_id, key) = alice
        .auth()
        .apikey_create(typed(json!({ "label": "watch" })), Some(&mut pk))
        .await
        .map(|k| (k.key_id, k.key))
        .unwrap();
    let machine = c.client(1);
    machine.use_api_key(&key).await;
    let mut stream = Box::pin(machine.action_stream(&app, &id).await.unwrap());
    let mut seen = Vec::new();
    while let Some((_, kind, _)) = tokio::time::timeout(Duration::from_secs(10), stream.next())
        .await
        .unwrap()
    {
        seen.push(kind.clone());
        if kind == "delta" {
            break;
        }
    }
    let _r = alice
        .auth()
        .apikey_revoke(&key_id, Some(&mut pk))
        .await
        .unwrap();
    let rest = read_all(stream).await;
    let deltas = rest.iter().filter(|(k, _)| k == "delta").count();
    assert!(
        rest.iter().all(|(k, _)| k != "end") && deltas + 10 < prompt.len(),
        "a revoked key went on watching: {seen:?} then {rest:?}"
    );
}

/// A streamed answer whose node stops ends as on a lost connection where another node passes it on,
/// though that one cannot catch up with the cluster just then.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_answer_cut_by_a_stop_does_not_look_finished() {
    let (mut c, alice, mut pk, _org, app) = streaming_app().await;
    let id = start_stream(&alice, &app, &"cut ".repeat(50), 100, 4_000).await;
    let leader = c.app_leader(&app).expect("a leader");
    let other = (leader + 1) % 3;
    let on = c.client(other);
    let _s = on.sign_in(&mut pk).await.unwrap();
    let path = format!("apps/{app}/actions/{id}/stream");
    let mut stream = on
        .transport()
        .send(Request::new(Method::GET, path))
        .await
        .unwrap();
    let _first = stream.chunk().await.unwrap().unwrap();
    let passing_on = &c.nodes[other].as_ref().unwrap().node;
    passing_on.set_system_outage(true);
    tokio::time::sleep(Duration::from_millis(1_100)).await; // the next item would be judged

    // The stream is cut early in the stop, which then waits for the action's run.
    let _stopping = tokio::spawn(c.nodes[leader].take().unwrap().stop());
    let read = tokio::time::timeout(calimero_node::STOP_WAIT, crate::common::drain(stream));
    let (_, finished) = read.await.expect("still open");
    assert!(!finished, "ended as if finished");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_that_knows_no_leader_answers_a_retryable_unavailable() {
    let (mut c, _alice, mut pk, _org, app) = streaming_app().await;
    let leader = c.app_leader(&app).expect("a leader");
    let kept = (leader + 1) % 3;
    let on = c.client(kept);
    let _s = on.sign_in(&mut pk).await.unwrap();
    for i in (0..3).filter(|i| *i != kept) {
        c.crash(i).await;
    }
    let node = &c.nodes[kept].as_ref().unwrap().node;
    crate::harness::poll::eventually(
        Duration::from_secs(30),
        "the kept node knows no leader",
        || async {
            node.hosted(&app)
                .unwrap()
                .status()
                .leader
                .map_or(Ok(()), Err)
        },
    )
    .await;
    let e = on
        .action_stream(&app, "a.1.1.0")
        .await
        .err()
        .expect("refused");
    assert_eq!(e.code(), Some("UNAVAILABLE"), "{e}");
}

/// A stop ends a run whose answer it no longer logs: one that waits for its upstream does not hold
/// the node's store, and the next leader makes the run again, once.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_stop_does_not_wait_for_an_action_that_runs() {
    let (mut c, alice, mut pk, _org, app) = streaming_app().await;
    let prompt = "w".repeat(20);
    // The echoed body is 54 characters: 8.6 s, within the 10 s an action has.
    let id = start_stream(&alice, &app, &prompt, 1, 160).await;
    let leader = c.app_leader(&app).expect("a leader");
    let node = std::sync::Arc::clone(&c.nodes[leader].as_ref().unwrap().node);
    crate::harness::poll::until(crate::harness::poll::EVENTUALLY, "the action runs", || {
        node.runs_an_action(&app)
    })
    .await;
    drop(node);
    let began = tokio::time::Instant::now();
    c.stop(leader).await;
    let took = began.elapsed();

    let on = c.client((leader + 1) % 3);
    let _s = on.sign_in(&mut pk).await.unwrap();
    // The run made again takes as long as the first would have.
    let again = Duration::from_secs(40);
    let answered = crate::harness::poll::eventually(again, "enrichment", || async {
        let answer = strong_view(&on, &app, "enrichment", json!({ "key": id })).await;
        answer.is_string().then_some(()).ok_or(answer)
    });
    answered.await;
    assert!(took < calimero_node::STOP_WAIT / 2, "{took:?}");
}
