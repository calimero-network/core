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
    for (who, client, set, log, get) in [
        ("a member", &w.bob, 403, 403, None),
        ("a non-member", &w.carol[0], 403, 403, Some(403)),
        ("a key", &agent, 403, 403, Some(403)),
    ] {
        let apps = client.apps();
        let mut got = vec![
            (
                set,
                apps.bytes_egress_set(&w.app, true, None).await.unwrap_err(),
            ),
            (
                log,
                apps.bytes_egress_log(&w.app, None, None).await.unwrap_err(),
            ),
        ];
        if let Some(get) = get {
            got.push((get, apps.bytes_egress_read(&w.app).await.unwrap_err()));
        }
        for (status, e) in got {
            assert_eq!(code(&e).0, status, "{who}: {e}");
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
        .bytes_egress_log(&w.app, None, None)
        .await
        .unwrap()
        .items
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
        json!({ "declared": true, "on": false, "switch": null, "canChange": false }),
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
        json!({ "declared": true, "on": true, "switch": null, "canChange": false }),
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
    assert_eq!(code(&e).0, 403, "a non-member: {e}");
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
        json!({ "declared": true, "on": false, "switch": null, "canChange": false })
    );
}

/// An admin who does not own the app reads the whole switch, as the owner does.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_admin_who_is_not_the_owner_reads_the_whole_switch() {
    let mut w = open(true).await;
    let (dave, mut dave_pk) = signed_up(&w.c, 0, "dave").await;
    join(&w.alice, &mut w.alice_pk, &w.org, "admin", &dave).await;
    let _s = dave.sign_in(&mut dave_pk).await;
    let logged = dave
        .apps()
        .bytes_egress_set(&w.app, true, Some(&mut dave_pk))
        .await
        .unwrap();
    applied_everywhere(&w.c, &w.app, logged.index).await;

    let got = read(&w, &dave).await;
    assert_eq!(got["declared"], true, "{got}");
    assert_eq!(got["on"], true, "{got}");
    assert_eq!(got["on"], got["switch"]["on"], "{got}");
    assert!(got["switch"]["by"].is_string(), "{got}");
    assert!(got["switch"]["atMs"].is_u64(), "{got}");
    assert_eq!(got, read(&w, &w.alice).await, "the owner sees the same");
}

/// A key that does not own the app is refused the read outright.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_key_that_does_not_own_the_app_cannot_read_the_switch() {
    let mut w = open(true).await;
    let key = w
        .alice
        .auth()
        .apikey_create(typed(json!({ "label": "ci" })), Some(&mut w.alice_pk))
        .await
        .map(|k| k.key)
        .unwrap();
    let agent = w.c.client(0);
    agent.use_api_key(&key).await;
    let e = agent.apps().bytes_egress_read(&w.app).await.unwrap_err();
    assert_eq!(code(&e).0, 403, "an unscoped key: {e}");
}

/// `GET /apps/{app}/egress/bytes` as `who` sees it, as the node sent it.
async fn read(w: &World, who: &Client) -> Value {
    let path = format!("apps/{}/egress/bytes", w.app);
    let r = who.transport().json(Request::new(Method::GET, path)).await;
    r.unwrap()
}

/// A guest and a removed member still reach the app (it is open to anyone) but are no members:
/// neither reads the switch.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_guest_and_a_removed_member_do_not_read_the_switch() {
    let mut w = open(true).await;
    let (gus, mut gus_pk) = signed_up(&w.c, 0, "gus").await;
    join(&w.alice, &mut w.alice_pk, &w.org, "guest", &gus).await;
    let _s = gus.sign_in(&mut gus_pk).await;
    let e = gus.apps().bytes_egress_read(&w.app).await.unwrap_err();
    assert_eq!(code(&e).0, 403, "a guest: {e}");

    assert_eq!(read(&w, &w.bob).await["declared"], true);
    let _gone = w
        .alice
        .orgs()
        .remove_member(&w.org, &w.bob_id, Some(&mut w.alice_pk))
        .await
        .unwrap();
    let mut refused = None;
    for _ in 0..100 {
        match w.bob.apps().bytes_egress_read(&w.app).await {
            Err(e) if e.code() != Some("UNAVAILABLE") => {
                refused = Some(e);
                break;
            }
            _ => tokio::time::sleep(std::time::Duration::from_millis(100)).await,
        }
    }
    let e = refused.expect("the removal applied");
    assert_eq!(code(&e).0, 403, "a removed member: {e}");
}

/// A member reads the switch only of an app they reach: one with no grant, or granted to a team
/// they are not in, is not found; an owner or admin is not held to the grants.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_member_reads_the_switch_only_of_an_app_their_grants_reach() {
    let mut w = open(true).await;
    let team = s(&w
        .alice
        .orgs()
        .team_create(&w.org, "crew", TeamJoin::Invite, None)
        .await
        .map(wire)
        .unwrap()["teamId"]);
    let none = create(&w, "none", json!([])).await;
    let teamed = create(&w, "teamed", json!([{ "kind": "team", "team": team }])).await;
    for app in [&none, &teamed] {
        let e = w.bob.apps().bytes_egress_read(app).await.unwrap_err();
        assert_eq!(code(&e).0, 404, "a member outside the grants: {e}");
        let e = w.carol[0].apps().bytes_egress_read(app).await.unwrap_err();
        assert_eq!(code(&e).0, 404, "a non-member: {e}");
        w.alice.apps().bytes_egress_read(app).await.unwrap();
    }
    let _ok = w
        .alice
        .orgs()
        .team_set_member(
            &w.org,
            &team,
            typed(json!({ "account": w.bob_id })),
            Some(&mut w.alice_pk),
        )
        .await
        .unwrap();
    let mut read = None;
    for _ in 0..100 {
        match w.bob.apps().bytes_egress_read(&teamed).await {
            Ok(v) => {
                read = Some(v);
                break;
            }
            Err(_) => tokio::time::sleep(std::time::Duration::from_millis(100)).await,
        }
    }
    assert!(read.is_some(), "a member of the team reads it");
}

/// Creates an app of the world's package in its organization, open to `grants`.
async fn create(w: &World, name: &str, grants: Value) -> String {
    let body = json!({
        "name": name, "org": w.org, "package": PACKAGE, "version": "1.0.0", "grants": grants
    });
    s(&w.alice.apps().create(typed(body)).await.map(wire).unwrap()["appId"])
}

/// A session on the app's own page reads its package's instances' switch, with `canChange` for who
/// manages the app, but cannot set it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_session_on_the_apps_own_page_reads_the_switch_and_cannot_set_it() {
    let w = open_with(true, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    let page = on_own_page(&w.c, 0, &w.alice_pk).await;
    let read = page.apps().bytes_egress_read(&w.app).await.unwrap();
    assert_eq!(read.can_change, Some(true), "the owner on the page");
    let e = page
        .apps()
        .bytes_egress_set(&w.app, true, None)
        .await
        .unwrap_err();
    assert_eq!(code(&e).0, 403, "the owner on the page: {e}");
}

/// A release that no longer declares `bytes.egress` reads as off, whatever the switch was.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_release_that_drops_the_declaration_reads_as_off() {
    let mut w = open(true).await;
    set(&mut w, true).await;
    assert_eq!(read(&w, &w.bob).await["on"], true);
    let key = ed25519_dalek::SigningKey::from_bytes(&common::PUBLISHER);
    let wasm = common::component_without_public_views("fixture-files");
    let plain = common::mpk_parts(PACKAGE, "1.1.0", Some(&wasm), None, "0.1.0", &key);
    let _ok = w
        .alice
        .packages()
        .upload(plain, Some(&w.org))
        .await
        .unwrap();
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
    for who in [&w.bob, &w.alice] {
        let got = read(&w, who).await;
        assert_eq!(
            (got["declared"].clone(), got["on"].clone()),
            (json!(false), json!(false)),
            "{got}"
        );
    }
    not_found(stream(&w, &w.carol[0]).await, "a non-member, undeclared");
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
            .call(&w.app, method, Some(args), None, None, None)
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
    let seen = survivor
        .apps()
        .bytes_egress_log(&w.app, None, None)
        .await
        .unwrap()
        .items;
    assert_eq!(seen, before, "a follower's answer");

    w.c.stop(leader).await;
    let mut now = None;
    for _ in 0..100 {
        if let Ok(rows) = survivor.apps().bytes_egress_log(&w.app, None, None).await {
            now = Some(rows.items);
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
    let rows = survivor
        .apps()
        .bytes_egress_log(&w.app, None, None)
        .await
        .unwrap()
        .items;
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
    let log = w
        .alice
        .apps()
        .bytes_egress_log(&w.app, None, None)
        .await
        .unwrap();
    let kept = calimero_client::pages::all_pages(|c| {
        let (apps, app) = (w.alice.apps(), w.app.clone());
        async move {
            let p = apps.bytes_egress_log(&app, c.as_deref(), None).await?;
            Ok((p.items, p.next))
        }
    })
    .await
    .unwrap();
    assert_eq!(kept.len(), 1_000, "the rows are trimmed");
    assert_eq!(log.totals.rows, LOGGED, "the totals count what was trimmed");
    assert_eq!(log.totals.bytes, LOGGED * ROW_BYTES);
}
