//! Who flips the switch and reads the log, and what the switch and the log survive.

use super::*;

/// Only the owner or an admin of the organization flips the switch or reads the log, and the
/// switch needs a passkey both ways; a member reads the switch, a non-member or a key does not.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn only_the_owner_or_an_admin_with_a_passkey_flips_the_switch_and_reads_the_log() {
    let mut w = open(true).await;
    let (dave, mut dave_pk) = signed_up(&w.c, 0, "dave").await;
    join(&w.alice, &mut w.alice_pk, &w.org, "admin", &dave).await;
    let _s = dave.sign_in(&mut dave_pk).await;

    let (_id, key) = w
        .alice
        .auth()
        .apikey_create(typed(json!({ "apps": [w.app] })), Some(&mut w.alice_pk))
        .await
        .map(|k| (k.key_id, k.key))
        .unwrap();
    let agent = w.c.client(0);
    agent.use_api_key(&key).await;
    for (who, client) in [
        ("a member", &w.bob),
        ("a non-member", &w.carol[0]),
        ("a key", &agent),
    ] {
        let apps = client.apps();
        let mut refused = vec![
            apps.bytes_egress_set(&w.app, true, None).await.unwrap_err(),
            apps.bytes_egress_log(&w.app).await.unwrap_err(),
        ];
        if who != "a member" {
            refused.push(apps.bytes_egress_read(&w.app).await.unwrap_err());
        }
        for e in refused {
            assert!(matches!(code(&e).0, 401 | 403 | 404), "{who}: {e}");
        }
    }
    let state = w.alice.apps().bytes_egress_read(&w.app).await.unwrap();
    assert!(state.switch.is_none(), "no refused attempt switched it");

    for on in [true, false] {
        let e = w
            .alice
            .apps()
            .bytes_egress_set(&w.app, on, None)
            .await
            .unwrap_err();
        assert_eq!(code(&e), (412, "CONFIRM_REQUIRED".to_owned()), "on={on}");
    }
    let _logged = dave
        .apps()
        .bytes_egress_set(&w.app, true, Some(&mut dave_pk))
        .await
        .unwrap();
    let state = dave.apps().bytes_egress_read(&w.app).await.unwrap();
    assert!(
        state.switch.is_some_and(|sw| sw.on),
        "an admin switched it on"
    );
    assert!(dave
        .apps()
        .bytes_egress_log(&w.app)
        .await
        .unwrap()
        .rows
        .is_empty());
    let e = w
        .alice
        .apps()
        .bytes_egress_set(&w.app, false, None)
        .await
        .unwrap_err();
    assert_eq!(
        code(&e),
        (412, "CONFIRM_REQUIRED".to_owned()),
        "off needs a passkey too"
    );
    assert_eq!(
        stream(&w, &w.carol[1]).await.unwrap(),
        file_bytes(),
        "still on"
    );
}

/// A member reads whether egress is on, and nothing of who set it; a non-member is refused as
/// for an app they cannot see, and a member still cannot set it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_member_reads_whether_egress_is_on_and_not_who_set_it() {
    let mut w = open(true).await;
    let off = read(&w, &w.bob).await;
    assert_eq!(
        off,
        json!({ "declared": true, "on": false, "switch": null }),
        "never set"
    );

    let logged = w
        .alice
        .apps()
        .bytes_egress_set(&w.app, true, Some(&mut w.alice_pk))
        .await
        .unwrap();
    applied_everywhere(&w.c, &w.app, logged.index).await;
    assert_eq!(
        read(&w, &w.bob).await,
        json!({ "declared": true, "on": true, "switch": null }),
        "a member sees no switch fields"
    );
    let owner = read(&w, &w.alice).await;
    assert_eq!(owner["on"], true);
    assert!(owner["switch"]["by"].is_string(), "the owner sees who");

    let e = w.carol[0]
        .apps()
        .bytes_egress_read(&w.app)
        .await
        .unwrap_err();
    assert!(matches!(code(&e).0, 403 | 404), "a non-member: {e}");
    let e = w
        .bob
        .apps()
        .bytes_egress_set(&w.app, false, None)
        .await
        .unwrap_err();
    assert_eq!(code(&e).0, 403, "a member cannot set it");

    let logged = w
        .alice
        .apps()
        .bytes_egress_set(&w.app, false, Some(&mut w.alice_pk))
        .await
        .unwrap();
    applied_everywhere(&w.c, &w.app, logged.index).await;
    assert_eq!(
        read(&w, &w.bob).await,
        json!({ "declared": true, "on": false, "switch": null })
    );
}

/// `GET /apps/{app}/egress/bytes` as `who` sees it, as the node sent it.
async fn read(w: &World, who: &Client) -> Value {
    let path = format!("apps/{}/egress/bytes", w.app);
    let r = who.transport().json(Request::new(Method::GET, path)).await;
    r.unwrap()
}

/// No route and no method of the app writes or drops a row: the node's own commands are reserved.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_app_and_its_callers_cannot_write_or_drop_the_log() {
    let mut w = open(true).await;
    set(&mut w, true).await;
    assert_eq!(stream(&w, &w.carol[0]).await.unwrap(), file_bytes());
    let before = log(&w).await;
    for method in ["__egressed", "__bytes_egress"] {
        let args = json!({ "refs": [w.file], "by": "account:x", "bytes": 1, "on": false });
        let e = w
            .alice
            .apps()
            .call(&w.app, method, Some(args), None, None)
            .await
            .unwrap_err();
        assert!(matches!(code(&e).0, 400 | 403 | 404), "{method}: {e}");
    }
    assert_eq!(log(&w).await, before);
    let state = w.alice.apps().bytes_egress_read(&w.app).await.unwrap();
    assert!(state.switch.is_some_and(|sw| sw.on));
}

/// The switch and the log are the app's own state: after its leader stops, the others answer
/// the same, the switch holds and the log goes on from where it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_switch_and_the_log_are_the_same_on_every_replica_after_a_leader_change() {
    let mut w = open(true).await;
    set(&mut w, true).await;
    assert_eq!(stream(&w, &w.carol[0]).await.unwrap(), file_bytes());
    let before = log(&w).await;
    let leader = w.c.app_leader(&w.app).unwrap();
    let other = (leader + 1) % 3;
    let survivor = w.c.client(other);
    let _s = survivor.sign_in(&mut w.alice_pk).await;
    let seen = survivor.apps().bytes_egress_log(&w.app).await.unwrap().rows;
    assert_eq!(seen, before, "a follower's answer");

    w.c.stop(leader).await;
    let mut now = None;
    for _ in 0..100 {
        if let Ok(rows) = survivor.apps().bytes_egress_log(&w.app).await {
            now = Some(rows.rows);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    assert_eq!(now.expect("a new leader answered"), before);
    let state = survivor.apps().bytes_egress_read(&w.app).await.unwrap();
    assert!(state.switch.is_some_and(|sw| sw.on), "the switch held");
    let carol = &w.carol[other];
    let mut streamed = None;
    for _ in 0..100 {
        match stream(&w, carol).await {
            Err(e) if matches!(e.code(), Some("UNAVAILABLE" | "EGRESS_UNCONFIRMED")) => {
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
            got => {
                streamed = Some(got);
                break;
            }
        }
    }
    assert_eq!(
        streamed.expect("a stream answered").unwrap(),
        file_bytes(),
        "still on"
    );
    let rows = survivor.apps().bytes_egress_log(&w.app).await.unwrap().rows;
    assert_eq!(
        rows.iter().map(|r| (r.seq, r.count)).collect::<Vec<_>>(),
        [(1, 2)]
    );
}

/// An upgrade to a release that newly declares egress is red and leaves the switch off.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_upgrade_that_newly_declares_egress_is_red_and_leaves_the_switch_off() {
    let mut w = open(false).await;
    let key = ed25519_dalek::SigningKey::from_bytes(&common::PUBLISHER);
    let wasm = common::component("fixture-files");
    let declares = common::mpk_with_bytes_egress(PACKAGE, "1.1.0", &wasm, &key);
    let _ok = w
        .alice
        .packages()
        .upload(declares, Some(&w.org))
        .await
        .unwrap();
    let update = w.alice.apps().update(&w.app).await.map(wire).unwrap();
    assert_eq!(update["available"]["class"], "red", "{update}");
    assert_eq!(
        update["available"]["reasons"][0]["code"], "bytesEgress",
        "{update}"
    );
    let up = w
        .alice
        .apps()
        .upgrade(
            &w.app,
            typed(json!({ "version": "1.1.0" })),
            Some(&mut w.alice_pk),
        )
        .await
        .map(wire)
        .unwrap();
    assert_eq!(up["status"], "ok", "{up}");
    let state = w.alice.apps().bytes_egress_read(&w.app).await.unwrap();
    assert!(
        state.declared && state.switch.is_none(),
        "declared, still off: {state:?}"
    );
    for client in &w.carol {
        not_found(stream(&w, client).await, "newly declared, off");
    }
}

/// `POST /apps/{app}/egress/bytes` with `{ on }` and, if given, a step-up answer.
#[allow(clippy::result_large_err, reason = "the client's own error type")]
async fn ask(w: &World, on: bool, confirm: Option<Value>) -> Result<Value, calimero_client::Error> {
    let mut body = json!({ "on": on });
    if let Some(c) = confirm {
        body["confirm"] = c;
    }
    let path = format!("apps/{}/egress/bytes", w.app);
    w.alice
        .transport()
        .json(Request::new(Method::POST, path).json(body))
        .await
}

/// The node's challenge for `{ on }`, answered with alice's passkey.
async fn answer(w: &mut World, on: bool) -> Value {
    let e = ask(w, on, None).await.unwrap_err();
    let d = e.details().cloned().unwrap();
    let raw = calimero_identity::from_b64url(d["challenge"].as_str().unwrap()).unwrap();
    json!({ "challengeId": d["challengeId"], "assertion": w.alice_pk.get(&raw) })
}

/// A stale or replayed step-up answers nothing: a challenge is for one `{ on }` and one use.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_replayed_or_retargeted_passkey_step_up_does_not_flip_the_switch() {
    let mut w = open(true).await;
    let for_on = answer(&mut w, true).await;
    let e = ask(&w, false, Some(for_on)).await.unwrap_err();
    assert!(matches!(code(&e).0, 400 | 401 | 403 | 412), "{e}");
    assert!(
        log_switch_off(&w).await,
        "an answer for on is no answer for off"
    );
    let once = answer(&mut w, true).await;
    let _ok = ask(&w, true, Some(once.clone())).await.unwrap();
    let e = ask(&w, true, Some(once)).await.unwrap_err();
    assert!(matches!(code(&e).0, 400 | 401 | 403 | 412), "replayed: {e}");
}

const LOGGED: u64 = 1_005; // rows written, past the log's 1,000
const ROW_BYTES: u64 = 3; // bytes each row says it streamed

/// The log route keeps the newest 1,000 rows, and its totals still count every stream.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_log_route_trims_its_rows_and_keeps_counting_in_its_totals() {
    let mut w = open(true).await;
    set(&mut w, true).await;
    let leader = w.c.app_leader(&w.app).unwrap();
    let node = w.c.nodes[leader].as_ref().unwrap().node.clone();
    let rows = (0..LOGGED).map(|n| {
        let node = node.clone();
        let app = w.app.clone();
        async move {
            let args =
                json!({ "refs": [hex::encode([n as u8; 32])], "by": "public", "bytes": ROW_BYTES });
            let row = CallRequest::host(app, "__egressed", args, Caller::System);
            node.call(&row).await.unwrap()
        }
    });
    let _logged = futures_util::future::join_all(rows).await;
    let log = w.alice.apps().bytes_egress_log(&w.app).await.unwrap();
    assert_eq!(log.rows.len(), 1_000, "the rows are trimmed");
    assert_eq!(log.totals.rows, LOGGED, "the totals count what was trimmed");
    assert_eq!(log.totals.bytes, LOGGED * ROW_BYTES);
}
