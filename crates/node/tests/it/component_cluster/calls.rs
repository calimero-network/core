//! Calls and views of a component: intents, views, confirm methods, read indexes,
//! timeouts, and runs that overlap or wait in a host call.

use calimero_node::app::Status;
use calimero_node::error::ApiError;
use calimero_node::node::{CallRequest, ViewRequest};

use crate::harness::poll::{self, EVENTUALLY};

use super::joining::{account, create, node, shared_node, signed_in};
use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn end_to_end() {
    let mut c = Cluster::start(3).await;

    // Sign up with a passkey; sign in again from another node.
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let alice_id = alice.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let alice_on_2 = c.client(1);
    let s = alice_on_2.sign_in(&mut alice_pk).await.unwrap();
    assert_eq!(s.account_id, alice_id);

    // Deploy kv-store and call it.
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps()
        .create(typed(json!({ "name": "kv", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let r = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "a", "value": "1" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    assert!(r.index > 0);
    assert_eq!(r.events.len(), 1, "{:?}", r.events);

    // Strong read anywhere; stale read with read-your-writes on another node.
    let v = alice
        .apps()
        .view(
            &app,
            "get",
            Some(json!({ "key": "a" })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap();
    assert_eq!(v.result, json!("1"));
    let v = alice_on_2
        .apps()
        .view(
            &app,
            "get",
            Some(json!({ "key": "a" })),
            Some(ViewsRequestConsistency::Stale),
            Some(r.index),
        )
        .await
        .unwrap();
    assert_eq!(v.result, json!("1"));

    // An idempotency key makes a retry answer once.
    let r1 = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "b", "value": "x" })),
            Some("op-1"),
            None,
            None,
        )
        .await
        .unwrap();
    let r2 = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "b", "value": "x" })),
            Some("op-1"),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(r1.index, r2.index);
    // The same key for another call is refused, never answered with the first call's answer
    // as if the second had run: other arguments, or another method.
    for (method, args) in [
        ("set", json!({ "key": "b", "value": "y" })),
        ("remove", json!({ "key": "b" })),
    ] {
        let e = alice
            .apps()
            .call(&app, method, Some(args), Some("op-1"), None, None)
            .await
            .unwrap_err();
        assert_eq!(e.code(), Some("IDEMPOTENCY_KEY_REUSED"), "{method}: {e}");
    }
    let v = alice
        .apps()
        .view(
            &app,
            "get",
            Some(json!({ "key": "b" })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap();
    assert_eq!(v.result, json!("x"));

    // The app's own error comes back as APP_ERROR.
    let e = alice
        .apps()
        .call(
            &app,
            "getResult",
            Some(json!({ "key": "missing" })),
            None,
            None,
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(e.code(), Some("APP_ERROR" | "TRAP")), "{e}");

    // Events: replay from the start of the log.
    let mut events = alice.events(&app, 0).await.unwrap();
    let (_id, kind, _data) = tokio::time::timeout(Duration::from_secs(5), events.next())
        .await
        .unwrap()
        .unwrap();
    assert!(!kind.is_empty());

    // Another account cannot reach an owner-only app.
    let (bob, _bob_pk) = signed_up(&c, 2, "bob").await;
    let e = bob
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "z", "value": "1" })),
            None,
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("NOT_FOUND"));

    // Leader loss: stop the app's leader; calls keep working through the others.
    let leader = c.app_leader(&app).unwrap();
    c.stop(leader).await;
    let other = (0..3).find(|i| *i != leader).unwrap();
    let alice_other = c.client(other);
    let _s = alice_other.sign_in(&mut alice_pk).await.unwrap();
    let mut ok = None;
    for _ in 0..40 {
        match alice_other
            .apps()
            .call(
                &app,
                "set",
                Some(json!({ "key": "c", "value": "after" })),
                Some("op-failover"),
                None,
                None,
            )
            .await
        {
            Ok(r) => {
                ok = Some(r);
                break;
            }
            Err(_) => tokio::time::sleep(Duration::from_millis(250)).await,
        }
    }
    assert!(ok.is_some(), "no write after leader loss");
    let v = alice_other
        .apps()
        .view(
            &app,
            "get",
            Some(json!({ "key": "a" })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap();
    assert_eq!(v.result, json!("1"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn confirm_methods_need_a_fresh_passkey() {
    let c = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .transport()
        .json(
            Request::new(Method::POST, "apps")
                .json(json!({ "name": "kv", "bundle": &bundle, "confirmMethods": ["clear"] })),
        )
        .await
        .map(|v| v["appId"].as_str().unwrap_or_default().to_owned())
        .unwrap();
    let _r = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "a", "value": "1" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let e = alice
        .apps()
        .call(&app, "clear", Some(json!({})), None, None, None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("CONFIRM_REQUIRED"));
    let _r = alice
        .apps()
        .call(&app, "clear", Some(json!({})), None, None, Some(&mut pk))
        .await
        .unwrap();
    let v = alice
        .apps()
        .view(
            &app,
            "len",
            Some(json!({})),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap();
    assert_eq!(v.result, json!(0));

    // A passkey of another account cannot approve.
    let (_bob, mut bob_pk) = signed_up(&c, 1, "bob").await;
    let e = alice
        .apps()
        .call(
            &app,
            "clear",
            Some(json!({})),
            None,
            None,
            Some(&mut bob_pk),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(e.code(), Some("UNAUTHENTICATED" | "FORBIDDEN")),
        "{e}"
    );

    // An API key without allowConfirm cannot call it at all.
    let (_id, key) = alice
        .auth()
        .apikey_create(typed(json!({ "label": "agent" })), Some(&mut pk))
        .await
        .map(|k| (k.key_id, k.key))
        .unwrap();
    let agent = c.client(2);
    agent.use_api_key(&key).await;
    let _r = agent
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
    let e = agent
        .apps()
        .call(&app, "clear", Some(json!({})), None, None, None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("FORBIDDEN"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_failed_init_is_reported_not_hidden() {
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    // The kv fixture's `init` takes no arguments: a string for them fails it.
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let err = alice
        .apps()
        .create(typed(
            json!({ "name": "broken", "bundle": &bundle, "initArgs": "not arguments" }),
        ))
        .await
        .map(|a| a.app_id)
        .unwrap_err();
    assert_eq!(err.code(), Some("INIT_FAILED"), "{err}");
    assert!(err.details().unwrap()["appId"].is_string());
}

/// A strong view on a follower runs there: the leader only names its
/// applied index once it confirmed it leads (`internal/app/index`), and the
/// follower answers once it has applied that far. It still sees every write
/// committed before it was asked, whichever node took the write.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_follower_answers_a_strong_view_after_a_read_index() {
    use std::sync::atomic::Ordering;

    let c = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps()
        .create(typed(json!({ "name": "kv", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    all_applied(&c).await;
    let leader = c.app_leader(&app).unwrap();
    let follower = (0..3).find(|i| *i != leader).unwrap();
    let on_leader = c.client(leader);
    let _s = on_leader.sign_in(&mut pk).await.unwrap();
    let on_follower = c.client(follower);
    let _s = on_follower.sign_in(&mut pk).await.unwrap();
    let served = |i: usize| {
        c.nodes[i]
            .as_ref()
            .unwrap()
            .node
            .replica_strong_views
            .load(Ordering::SeqCst)
    };

    for v in ["1", "2", "3"] {
        let _r = on_leader
            .apps()
            .call(
                &app,
                "set",
                Some(json!({ "key": "a", "value": v })),
                None,
                None,
                None,
            )
            .await
            .unwrap();
        let before = served(follower);
        assert_eq!(
            strong_view(&on_follower, &app, "get", json!({ "key": "a" })).await,
            json!(v),
            "a write committed through the leader is seen at once"
        );
        assert_eq!(served(follower), before + 1, "the follower ran the view");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_app_answers_to_its_context_id_too() {
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let created = alice
        .apps()
        .create(typed(json!({ "name": "kv", "bundle": bundle })))
        .await
        .map(wire)
        .unwrap();
    let app = created["appId"].as_str().unwrap();
    // The answer names the instance by its app id only; its context id is derived.
    assert!(created.get("contextId").is_none(), "{created}");
    let ctx = hex::encode(calimero_identity::sha256(app.as_bytes()));
    let ctx = ctx.as_str();
    let _ = alice
        .apps()
        .call(
            ctx,
            "set",
            Some(json!({ "key": "a", "value": "1" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let v = alice
        .apps()
        .view(
            app,
            "get",
            Some(json!({ "key": "a" })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap();
    assert_eq!(v.result, json!("1"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_second_passkey_is_another_device_of_the_same_account() {
    let c = Cluster::start(3).await;
    let (laptop, mut pk) = signed_up(&c, 0, "alice").await;
    let mut phone_key = SoftAuthenticator::new("localhost", ORIGIN);
    let phone_cred = laptop.add_passkey(&mut phone_key, &mut pk).await.unwrap();
    let phone = c.client(1);
    let _s = phone.sign_in(&mut phone_key).await.unwrap();
    let (a, b) = (
        laptop.auth().me().await.map(wire).unwrap(),
        phone.auth().me().await.map(wire).unwrap(),
    );
    assert_eq!(a["accountId"], b["accountId"]);
    assert_eq!(b["passkeyId"], json!(phone_cred));
    assert_ne!(a["passkeyId"], b["passkeyId"]);
    assert_eq!(b["passkeys"].as_array().unwrap().len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn views_refuse_confirm_methods() {
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps()
        .create(typed(json!({ "name": "kv", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let e = alice
        .apps()
        .view(
            &app,
            "wipe",
            Some(json!({})),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("APP_ERROR"), "{e}");
    assert_eq!(e.details().unwrap()["code"], "ConfirmNotAView", "{e}");
}

/// `POST /apps/{app}/methods/{method}` is `/intents` or `/views` under another spelling, and
/// `GET /apps/{app}/openapi.json` lists exactly those routes, under `/abi`'s access.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn methods_run_as_intents_and_views_and_the_openapi_document_lists_them() {
    let c = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps()
        .create(typed(json!({ "name": "kv", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();

    // The document: one operation per client method, kinds and step-ups from the ABI.
    let doc = alice.apps().openapi(&app).await.map(wire).unwrap();
    assert_eq!(doc["openapi"], "3.1.0", "{doc}");
    assert_eq!(doc["info"]["version"], bundle.as_str());
    let set = &doc["paths"]["/apps/{app}/methods/set"]["post"];
    assert_eq!(set["operationId"], "set");
    assert_eq!(set["tags"], json!(["call"]));
    assert_eq!(
        doc["paths"]["/apps/{app}/methods/len"]["post"]["tags"],
        json!(["view"])
    );
    assert!(doc["paths"]["/apps/{app}/methods/clear"]["post"]["responses"]["412"].is_object());
    assert!(doc["paths"]["/apps/{app}/methods/init"].is_null());
    assert!(
        doc["paths"]["/apps/{app}/methods/beat"].is_null(),
        "a timer is not called"
    );
    assert!(doc["paths"]["/apps/{app}/events"]["get"].is_object());

    // A call: the same idempotency key through either route is one run.
    let by_route = alice
        .apps()
        .method(
            &app,
            "set",
            typed(json!({ "args": { "key": "a", "value": "1" }, "idempotencyKey": "k-1" })),
            None,
        )
        .await
        .map(wire)
        .unwrap();
    assert!(by_route["events"].is_array(), "{by_route}");
    let by_intents = alice
        .apps()
        .call(
            &app,
            "set",
            // The same call: a key sent again with other arguments is refused.
            Some(json!({ "key": "a", "value": "1" })),
            Some("k-1"),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(by_intents.index, by_route["index"].as_u64().unwrap());
    assert_eq!(
        strong_view(&alice, &app, "get", json!({ "key": "a" })).await,
        json!("1"),
        "the retry under the same key did not run again"
    );

    // A view: the answer `/views` gives (no `events`), and the same result.
    let len = alice
        .apps()
        .method(&app, "len", typed(json!({ "args": {} })), None)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(
        len["result"],
        strong_view(&alice, &app, "len", json!({})).await
    );
    assert!(len.get("events").is_none(), "{len}");
    let stale = alice
        .apps().method(&app, "get", typed(json!({ "args": { "key": "a" }, "consistency": "stale", "minIndex": by_intents.index })), None)
        .await.map(wire)
        .unwrap();
    assert_eq!(stale["result"], json!("1"));

    // The app's own errors and the step-up come back as they do from `/intents`.
    let err = alice
        .apps()
        .method(&app, "clear", typed(json!({ "args": {} })), None)
        .await
        .unwrap_err();
    assert_eq!(err.code(), Some("CONFIRM_REQUIRED"), "{err}");
    let _r = alice
        .apps()
        .method(&app, "clear", typed(json!({ "args": {} })), Some(&mut pk))
        .await
        .unwrap();
    assert_eq!(strong_view(&alice, &app, "len", json!({})).await, json!(0));

    // Reserved names, `method` in the body and unknown fields are refused.
    let err = alice
        .apps()
        .method(&app, "__upgrade", typed(json!({ "args": {} })), None)
        .await
        .unwrap_err();
    assert_eq!(err.code(), Some("RESERVED_METHOD"), "{err}");
    let _err = alice
        .transport()
        .json(
            Request::new(Method::POST, format!("apps/{app}/methods/set"))
                .json(json!({ "method": "clear", "args": {} })),
        )
        .await
        .unwrap_err();

    // Someone the app does not reach gets what `/abi`, `/intents` and `/views` give them.
    let (bob, _bob_pk) = signed_up(&c, 1, "bob").await;
    let code = |r: Result<Value, calimero_client::Error>| r.unwrap_err().code().map(str::to_owned);
    let abi = code(bob.apps().abi(&app).await.map(wire));
    assert_eq!(code(bob.apps().openapi(&app).await.map(wire)), abi);
    let intents = bob
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "b", "value": "1" })),
            None,
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(
        code(
            bob.apps()
                .method(
                    &app,
                    "set",
                    typed(json!({ "args": { "key": "b", "value": "1" } })),
                    None
                )
                .await
                .map(wire)
        ),
        intents.code().map(str::to_owned)
    );
    let views = bob
        .apps()
        .view(
            &app,
            "len",
            Some(json!({})),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(
        code(
            bob.apps()
                .method(&app, "len", typed(json!({ "args": {} })), None)
                .await
                .map(wire)
        ),
        views.code().map(str::to_owned)
    );
}

/// A call that times out is not logged as a call and does not spend its key; the one entry
/// it leaves is what it used
/// (`componentUnloggedRun`).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn timeouts_are_not_logged() {
    let c = Cluster::start_with(3, |cfg| {
        cfg.budget = Some(calimero_app_host::Budget {
            fuel: u64::MAX,
            ..calimero_app_host::Budget::call()
        });
    })
    .await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps()
        .create(typed(json!({ "name": "kv", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let set = |key: &'static str| {
        let args = Some(json!({ "key": "a", "value": "1" }));
        let apps = alice.apps();
        let app = &app;
        async move { apps.call(app, "set", args, Some(key), None, None).await }
    };
    let before = set("k-0").await.unwrap().index;
    let e = call_once(&alice, &app, "spin", "k-1").await.unwrap_err();
    assert_eq!(e.code(), Some("TIMEOUT"), "{e}");
    assert!(e.details().unwrap()["retryAfter"].is_u64(), "{e}");
    // The key was not spent: the same key on a fast method runs it.
    let r = set("k-1").await.unwrap();
    assert_eq!(r.index, before + 2, "only its usage is logged between them");
    let v = alice
        .apps()
        .view(
            &app,
            "get",
            Some(json!({ "key": "a" })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap();
    assert_eq!(v.result, json!("1"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn entry_timestamps_never_go_backwards() {
    let mut c = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps()
        .create(typed(json!({ "name": "kv", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let first = alice
        .apps()
        .call(&app, "stamp", Some(json!({})), None, None, None)
        .await
        .unwrap();
    let t1 = as_u64(&first.result);

    // The leader comes back with its clock a minute behind, and leads again.
    let slow = c.app_leader(&app).unwrap();
    c.restart(slow, |cfg| cfg.clock_offset_ms = -60_000).await;
    for _ in 0..30 {
        match c.app_leader(&app) {
            Some(l) if l == slow => break,
            Some(l) => c.restart(l, |_| {}).await,
            None => {}
        }
        tokio::time::sleep(Duration::from_millis(1500)).await;
    }
    assert_eq!(
        c.app_leader(&app),
        Some(slow),
        "the slow node never led again"
    );

    let cl = c.client(slow);
    let _s = cl.sign_in(&mut pk).await.unwrap();
    let second = cl
        .apps()
        .call(&app, "stamp", Some(json!({})), None, None, None)
        .await
        .unwrap();
    let t2 = as_u64(&second.result);
    assert!(t2 > t1, "entry time went back: {t1} -> {t2}");

    let follower = (0..3).find(|i| *i != slow).unwrap();
    let fc = c.client(follower);
    let _s = fc.sign_in(&mut pk).await.unwrap();
    let seen = fc
        .apps()
        .view(
            &app,
            "timeNow",
            Some(json!({})),
            Some(ViewsRequestConsistency::Stale),
            Some(second.index),
        )
        .await
        .unwrap();
    assert!(as_u64(&seen.result) >= t2, "a view saw an earlier time");
}

/// Calls run off the async workers. With two workers and two calls that
/// each run to the 2 s deadline at once, other tasks (Raft heartbeats, HTTP) keep running.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn slow_calls_do_not_stall_the_async_workers() {
    let c = Cluster::start_with(3, |cfg| {
        cfg.budget = Some(calimero_app_host::Budget {
            fuel: u64::MAX,
            ..calimero_app_host::Budget::call()
        });
    })
    .await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let a = alice
        .apps()
        .create(typed(json!({ "name": "a", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let b = alice
        .apps()
        .create(typed(json!({ "name": "b", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();

    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let probe = {
        let stop = Arc::clone(&stop);
        tokio::spawn(async move {
            let mut worst = Duration::ZERO;
            let mut last = std::time::Instant::now();
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                tokio::time::sleep(Duration::from_millis(10)).await;
                let now = std::time::Instant::now();
                worst = worst.max(now - last);
                last = now;
            }
            worst
        })
    };
    let (ra, rb) = tokio::join!(
        call_once(&alice, &a, "spin", "spin-a"),
        call_once(&alice, &b, "spin", "spin-b"),
    );
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let worst = probe.await.unwrap();
    assert_eq!(ra.unwrap_err().code(), Some("TIMEOUT"));
    assert_eq!(rb.unwrap_err().code(), Some("TIMEOUT"));
    assert!(
        worst < Duration::from_millis(500),
        "a task waited {worst:?} for a worker"
    );
}

/// Concurrent first uses of a bundle wait for one prepare: 200 first calls compile Rooms
/// once, not once each (which would overflow rayon's stacks in debug).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_first_uses_of_a_bundle_prepare_it_once() {
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let node = Arc::clone(&c.nodes[0].as_ref().unwrap().node);
    let before = node.prepares();
    let runs = (0..16).map(|_| {
        let (node, bundle) = (Arc::clone(&node), bundle.clone());
        tokio::spawn(async move { node.prepared_for(&bundle).await.map(|p| p.hash) })
    });
    for r in futures_util::future::join_all(runs).await {
        assert_eq!(r.unwrap().unwrap(), bundle);
    }
    assert_eq!(node.prepares() - before, 1, "prepared more than once");
}

/// A component goes on being prepared when the request that asked for it is gone, so the next
/// one finds it instead of compiling it again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_component_is_prepared_although_its_caller_left() {
    let c = Cluster::start(1).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let bundle = (alice.packages().bundle_put(kv_wasm()).await)
        .map(|b| b.hash)
        .unwrap();
    let node = Arc::clone(&c.nodes[0].as_ref().unwrap().node);
    let before = node.prepares();
    calimero_node::testing::slow_prepares(&node.config.public_url, Duration::from_millis(300));
    let left = tokio::time::timeout(Duration::from_millis(50), node.prepared_for(&bundle)).await;
    assert!(left.is_err(), "the caller left before it was prepared");
    poll::eventually(EVENTUALLY, "it is prepared", || async {
        (node.prepares() > before).then_some(()).ok_or("not yet")
    })
    .await;
    let prepared = node.prepared_for(&bundle).await.map(|p| p.hash).unwrap();
    assert_eq!(prepared, bundle);
    assert_eq!(node.prepares() - before, 1, "prepared more than once");
}

/// A logged run does not hold its app's applied state while it runs. The leader runs a
/// call's guest inside the proposal with the state machine's read lock released, so an entry
/// that commits meanwhile (here a barrier, as `delete_unmarked_outputs` writes) applies
/// without waiting for the run, and no read of the app's state (`read_local`: a view's
/// snapshot, a call's bundle lookup) queues behind that apply (std's `RwLock` prefers a
/// waiting writer). The run here waits in a host call, a synchronous xcall batch to one busy
/// target.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_logged_run_waiting_in_a_host_call_holds_up_no_apply_or_read_of_its_app() {
    // A held lock would keep the entry waiting for the rest of the run (2/3 of `WALL`), so
    // `QUICK` is half of that: the bound sits clear of a loaded runner's scheduling delay.
    const WALL: Duration = Duration::from_millis(1_500);
    const QUICK: Duration = Duration::from_millis(500);
    let c = Cluster::start_with(1, |cfg| {
        cfg.budget = Some(calimero_app_host::Budget {
            fuel: u64::MAX,
            wall_clock: WALL,
            ..calimero_app_host::Budget::call()
        });
    })
    .await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let mut apps = Vec::new();
    for name in ["source", "target"] {
        let app = alice
            .apps()
            .create(typed(json!({ "name": name, "bundle": &bundle })))
            .await
            .map(|a| a.app_id)
            .unwrap();
        let _r = alice
            .apps()
            .call(
                &app,
                "set",
                Some(json!({ "key": "warm", "value": "1" })),
                None,
                None,
                None,
            )
            .await
            .unwrap();
        apps.push(app);
    }
    let (source, target) = (&apps[0], &apps[1]);
    let g = hosted_on(&c, 0, source).await;
    // The run: waits in its host call for the target's two calls in turn.
    let started = std::time::Instant::now();
    let run = async {
        let answer = alice
            .transport()
            .json(
                Request::new(Method::POST, format!("apps/{source}/intents")).json(json!({
                    "method": "bumpBoth",
                    "args": { "a": &target, "b": &target, "key": "k", "spins": 1_000_000 },
                })),
            )
            .await;
        (answer.is_err(), started.elapsed())
    };
    // Meanwhile an entry commits on the source's group, and its state is read.
    let meanwhile = async {
        tokio::time::sleep(WALL / 3).await;
        let barrier = {
            let g = Arc::clone(&g);
            tokio::spawn(async move {
                let at = std::time::Instant::now();
                let entry = calimero_node::component::encode_entry(
                    &calimero_node::component::ComponentCmd::Barrier,
                );
                g.write(entry, calimero_log::testing::soon()).await.unwrap();
                at.elapsed()
            })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        let at = std::time::Instant::now();
        let _applied = g.read_local(|_, applied| applied);
        let read = at.elapsed();
        (barrier.await.unwrap(), read)
    };
    let ((timed_out, ran), (barrier, read)) = tokio::join!(run, meanwhile);
    eprintln!(
        "during a {ran:?} run: an entry applied after {barrier:?}, a read answered after {read:?}"
    );
    assert!(timed_out, "the run ends past its budget");
    assert!(barrier < QUICK, "the entry waited {barrier:?} for the run");
    assert!(read < QUICK, "the read waited {read:?} for the run");
    tokio::time::sleep(WALL * 2).await;
}

/// A logged run takes the app's state in its proposal's read step and runs with the
/// read lock released, so an entry can commit between that snapshot and the run's own
/// append. The run's entry then fails its `base_index` check (`conflict`), and the call runs
/// again on the state that includes it and answers once: its synchronous xcalls replay
/// their answers under their keys, so each target counts the call once.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_call_whose_app_moved_on_while_it_ran_runs_again_and_answers_once() {
    const WALL: Duration = Duration::from_millis(1_500);
    let c = Cluster::start_with(1, |cfg| {
        cfg.budget = Some(calimero_app_host::Budget {
            fuel: u64::MAX,
            wall_clock: WALL,
            ..calimero_app_host::Budget::call()
        });
    })
    .await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let mut apps = Vec::new();
    for name in ["source", "left", "right"] {
        let app = alice
            .apps()
            .create(typed(json!({ "name": name, "bundle": &bundle })))
            .await
            .map(|a| a.app_id)
            .unwrap();
        let _r = alice
            .apps()
            .call(
                &app,
                "set",
                Some(json!({ "key": "warm", "value": "1" })),
                None,
                None,
                None,
            )
            .await
            .unwrap();
        apps.push(app);
    }
    let (source, left, right) = (&apps[0], &apps[1], &apps[2]);
    let g = hosted_on(&c, 0, source).await;
    let node = &c.nodes[0].as_ref().unwrap().node;
    let conflicts = || node.conflicts.load(std::sync::atomic::Ordering::Relaxed);
    let before = conflicts();
    // `left` is busy: a run that spins to its deadline (not logged) holds its proposal lock.
    let busy = alice.transport().json(
        Request::new(Method::POST, format!("apps/{left}/intents")).json(json!({
            "method": "slowBump",
            "args": { "key": "busy", "spins": 1_000_000 },
        })),
    );
    // The call waits in `bumpBoth` for `left`'s lock; a barrier commits on its app meanwhile.
    let call = async {
        tokio::time::sleep(WALL / 3).await;
        alice
            .apps()
            .call(
                source,
                "bumpBoth",
                Some(json!({ "a": left, "b": right, "key": "k", "spins": 1 })),
                None,
                None,
                None,
            )
            .await
    };
    let barrier = async {
        tokio::time::sleep(WALL / 2).await;
        let entry = calimero_node::component::encode_entry(
            &calimero_node::component::ComponentCmd::Barrier,
        );
        g.write(entry, calimero_log::testing::soon()).await.unwrap();
    };
    let (busy, answer, ()) = tokio::join!(busy, call, barrier);
    assert_eq!(busy.unwrap_err().code(), Some("TIMEOUT"));
    assert_eq!(answer.unwrap().result, json!([1, 1]));
    assert!(conflicts() > before, "the call's first entry conflicted");
    for app in [left, right] {
        let count = strong_view(&alice, app, "get", json!({ "key": "k" })).await;
        assert_eq!(count, json!("1"), "{app} counted the call once");
    }
}

/// A confirm method a stale front node did not know is confirm
/// (here: a node that hosts no replica reads the directory's bundle, team-space,
/// while the group runs kv, whose `wipe` is a confirm method) still answers the
/// API's step-up, `412 CONFIRM_REQUIRED` with a challenge,
/// not the leader's `422 ConfirmRequired`.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_confirm_method_a_stale_front_missed_still_asks_for_a_passkey() {
    let c = Cluster::start(4).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let gated = alice
        .packages()
        .bundle_put(wasm("team-space"))
        .await
        .map(|b| b.hash)
        .unwrap();
    let kv = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps()
        .create(typed(json!({ "name": "app", "bundle": &gated })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let leader = c.app_leader(&app).unwrap();
    let g = c.nodes[leader].as_ref().unwrap().node.hosted(&app).unwrap();
    let _p = g
        .propose(
            |m, _| {
                calimero_log::Proposal::Append(calimero_node::component::encode_entry(
                    &calimero_node::component::ComponentCmd::Upgrade {
                        bundle: kv.clone(),
                        compute_bundle: None,
                        job_delivery: None,
                        base_index: m.state.last_index,
                        restore_point: None,
                        ts_ms: 0,
                    },
                ))
            },
            calimero_log::testing::soon(),
        )
        .await
        .unwrap();
    drop(g);
    let record = c.nodes[0].as_ref().unwrap().node.app(&app).await.unwrap();
    let outsider = (0..4)
        .find(|i| !record.replicas.contains(&(*i as u64 + 1)))
        .expect("a node without a replica");
    for i in (0..4).filter(|i| *i != outsider) {
        crate::harness::poll::until(
            crate::harness::poll::EVENTUALLY,
            &format!("node {i} runs the gated bundle"),
            || running_bundle(&c, i, &app).as_deref() == Some(kv.as_str()),
        )
        .await;
    }
    let front = c.client(outsider);
    let _s = front.sign_in(&mut pk).await.unwrap();
    let e = front
        .apps()
        .call(&app, "wipe", Some(json!({})), None, None, None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("CONFIRM_REQUIRED"), "{e}");
    assert!(
        e.details().unwrap()["challengeId"].is_string(),
        "no challenge: {e}"
    );
}

/// The cluster key is fixed while a node runs, so no view derives the cluster's identity from it
/// again. On a current-thread runtime, so the node's derivations are counted on this thread.
#[tokio::test]
async fn a_view_does_not_derive_the_cluster_identity_again() {
    let c = Cluster::start(1).await;
    let (alice, _) = signed_up(&c, 0, "alice").await;
    let bundle = alice.packages().bundle_put(kv_wasm()).await.unwrap().hash;
    let app = alice
        .apps()
        .create(typed(json!({ "name": "kv", "bundle": bundle })))
        .await
        .unwrap()
        .app_id;
    let node = &c.nodes[0].as_ref().unwrap().node;
    let derived = calimero_node::testing::identity_keys_derived();
    assert!(derived > 0, "the counter sees this node");
    for _ in 0..3 {
        let _answer = alice
            .apps()
            .view(
                &app,
                "get",
                Some(json!({ "key": "a" })),
                Some(ViewsRequestConsistency::Stale),
                None,
            )
            .await
            .unwrap();
    }
    assert_eq!(calimero_node::testing::identity_keys_derived(), derived);
    assert_eq!(
        node.cluster_identity(),
        calimero_node::backup::cluster_identity_key(node.cluster_key())
            .verifying_key()
            .to_bytes()
    );
}

/// What a node without the app passes on is answered once the replicas can attest that node, which
/// started again and has no room for their quotes yet: until then they ask it to try again.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn what_a_node_not_attested_yet_passes_on_is_answered_once_it_is() {
    let (mut c, clients, _pk) = signed_in(4).await;
    let app = create(&clients[0], json!({})).await;
    let caller = account(&clients[0]).await;
    let replicas = node(&c, 0).sys(|s| s.apps.records[&app].replicas.clone());
    let outside = (0..4)
        .find(|i| !replicas.contains(&(*i as u64 + 1)))
        .unwrap();
    let args = json!({ "key": "k", "value": "v" });
    let call = CallRequest::new(app.clone(), "set".into(), args, caller.clone());
    let view = ViewRequest::new(app, "get".into(), json!({ "key": "k" }), caller);
    // It has the app's component from here on.
    let _read = node(&c, outside).view(&view).await.unwrap();

    let url = c.urls[outside].clone();
    calimero_node::testing::busy_attestation(&url, true);
    c.restart(outside, |_| {}).await;
    let asked = shared_node(&c, outside);
    let body = serde_json::to_value(&view).unwrap();
    let n = Arc::clone(&asked);
    let answered = tokio::spawn(async move {
        let ran = n.call_component(&call).await?;
        Ok::<_, ApiError>((ran, n.view(&view).await?))
    });
    for id in replicas {
        let to = &c.urls[id as usize - 1];
        let refused = asked.peer_forward(to, "internal/view", &body).await;
        let e = refused.unwrap_err().downcast::<ApiError>().unwrap();
        let why = (e.status, e.code.as_str());
        assert_eq!(why, (503, "UNAVAILABLE"), "{}", e.message);
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!answered.is_finished(), "{:?}", answered.await);
    calimero_node::testing::busy_attestation(&url, false);
    let (ran, read) = answered.await.unwrap().unwrap();
    assert_eq!(ran.status, Status::Ok, "{:?}", ran.error);
    assert_eq!(read.result, json!("v"));
}

/// A call that a node without the app has under way while the app moves to other nodes, all of
/// them, is passed on to those, not to the nodes that held it when the call began.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_call_under_way_while_its_app_moves_away_goes_to_the_new_replicas() {
    let (c, clients, _pk) = signed_in(7).await;
    let app = create(&clients[0], json!({})).await;
    let caller = account(&clients[0]).await;
    let old = node(&c, 0).sys(|s| s.apps.records[&app].replicas.clone());
    let mut without = (1..=7).filter(|id| !old.contains(id));
    let new: Vec<u64> = without.by_ref().take(3).collect();
    let outside = without.next().unwrap() as usize - 1;
    let leader = c.app_leader(&app).unwrap();
    let asked = shared_node(&c, outside);
    let view = ViewRequest::new(
        app.clone(),
        "get".into(),
        json!({ "key": "k" }),
        caller.clone(),
    );
    // It has the app's component from here on.
    let _read = asked.view(&view).await.unwrap();

    // Longer than a try lasts: none of the call's reaches a replica before the app has moved.
    calimero_node::testing::slow_channels(&c.urls[outside], Duration::from_secs(30));
    let args = json!({ "key": "k", "value": "v" });
    let call = CallRequest::new(app.clone(), "set".into(), args, caller);
    let answered = tokio::spawn(async move { asked.call_component(&call).await });
    let ops = c.client(leader);
    ops.use_api_key("ops-secret").await;
    let sign = Some(&common::operator_sign as &calimero_client::OperatorSigner<'_>);
    let _moved = (ops.ops().set_replicas(&app, typed(json!(new)), sign).await).unwrap();
    poll::until(EVENTUALLY, "the former replicas dropped the app", || {
        old.iter()
            .all(|id| node(&c, *id as usize - 1).hosted_even_empty(&app).is_none())
    })
    .await;
    assert!(!answered.is_finished(), "{:?}", answered.await);
    calimero_node::testing::slow_channels(&c.urls[outside], Duration::ZERO);
    assert_eq!(answered.await.unwrap().unwrap().status, Status::Ok);
}

/// A write that names no file is proposed while an apply holds the app's state, as it is built on
/// the state ahead of the log.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_write_without_files_is_proposed_while_an_apply_holds_the_state() {
    let (c, clients, _pk) = signed_in(3).await;
    let app = create(&clients[0], json!({})).await;
    set(&clients[0], &app, "before").await.unwrap();
    // Tried again: a periodic pass that waits for the held state can stall the runtime.
    for _ in 0..5 {
        if proposes_while_applying(&c, &clients[0], &app).await {
            return;
        }
    }
    panic!("no write was proposed while an apply held the state");
}

/// Whether a write to `app` is proposed while the apply of the one before it holds the state.
async fn proposes_while_applying(c: &Cluster, client: &Client, app: &str) -> bool {
    const HELD: Duration = Duration::from_secs(2);
    let at = shared_node(c, c.app_leader(app).unwrap());
    let g = at.hosted(app).unwrap();
    let caller = account(client).await;
    let write = |value: &str| {
        let args = json!({ "key": "k", "value": value });
        let req = CallRequest::new(app.to_owned(), "set".into(), args, caller.clone());
        let n = Arc::clone(&at);
        tokio::spawn(async move { n.call_component(&req).await })
    };
    let proposed_after = |before| {
        let g = &g;
        async move {
            while g.status().last_log <= before {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
    };

    let (reached, resume) = at.hold_next_proposal();
    let second = write("second");
    reached.notified().await;
    let dir = &at.config.data_dir;
    calimero_log::testing::hold_apply(dir, g.id());
    let before = g.status().last_log;
    let first = write("first");
    let _first = tokio::time::timeout(EVENTUALLY, proposed_after(before)).await;

    let before = g.status().last_log;
    let applying = g.hold_apply();
    resume.notify_one();
    let proposed = tokio::time::timeout(HELD, proposed_after(before)).await;
    drop(applying);
    calimero_log::testing::release_apply(dir, g.id());
    let (first, second) = (first.await.unwrap(), second.await.unwrap());
    if proposed.is_ok() {
        assert_eq!(first.unwrap().status, Status::Ok);
        assert_eq!(second.unwrap().status, Status::Ok);
    }
    proposed.is_ok()
}

/// A write whose app is deleted after its last check is refused, not written to the app's old log.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_write_whose_app_is_deleted_before_it_is_proposed_is_refused() {
    let (c, clients, _pk) = signed_in(3).await;
    let app = create(&clients[0], json!({})).await;
    set(&clients[0], &app, "before").await.unwrap();
    let at = shared_node(&c, c.app_leader(&app).unwrap());
    let g = at.hosted(&app).unwrap();
    let args = json!({ "key": "k", "value": "after" });
    let caller = account(&clients[0]).await;
    let req = CallRequest::new(app.clone(), "set".into(), args, caller);

    let (reached, resume) = at.hold_next_proposal();
    let write = tokio::spawn({
        let n = Arc::clone(&at);
        async move { n.call_component(&req).await }
    });
    reached.notified().await;
    let before = g.status().last_log;
    // The nodes know the app is gone, and its log still runs.
    let nodes: Vec<_> = (0..3).map(|i| shared_node(&c, i)).collect();
    for n in &nodes {
        n.stop_move_at(Some("removing"), false);
    }
    let _gone = clients[0].apps().delete(&app).await.unwrap();
    poll::until(EVENTUALLY, "the leader knows the app is gone", || {
        at.hosted(&app).is_none()
    })
    .await;
    assert_eq!(g.status().stopped, None);
    resume.notify_one();
    let refused = write.await.unwrap().unwrap_err();
    assert_eq!((refused.status, refused.code.as_str()), (403, "FORBIDDEN"));
    assert!(refused.message.contains("no such app"), "{refused}");
    assert_eq!(g.status().last_log, before, "nothing was proposed");
    for n in &nodes {
        n.stop_move_at(None, false);
    }
}
