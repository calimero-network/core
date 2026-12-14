//! Xcalls between apps: delivery order, dead letters, the chain budget, calls as
//! the person, and synchronous calls such as a captcha check.

use super::*;

/// A delivered xcall starts an action of its target, as any logged run may. The action runs
/// as the sending app, and when it fails the target's `onActionFailed` hears, as that app.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_delivered_xcall_starts_an_action_whose_failure_its_target_hears() {
    let c = Cluster::start(3).await;
    let (alice, _a) = signed_up(&c, 0, "alice").await;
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
        apps.push(app);
    }
    let (source, target) = (&apps[0], &apps[1]);
    let _r = alice
        .apps()
        .call(
            source,
            "relayStart",
            Some(json!({ "app": target, "method": "explode" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let failures = eventually(&alice, target, "actionFailures", json!({}), |f| {
        f["explode"].is_string()
    })
    .await;
    let failure = failures["explode"].as_str().unwrap();
    assert!(failure.starts_with("a."), "{failure}");
    assert!(failure.contains("BeatFailed"), "the action ran: {failure}");
    assert!(failure.ends_with(&format!("|app:{source}")), "{failure}");
}

/// A component's xcalls wait in its outbox and are delivered after the entry
/// commits, in order, as `Caller::App(source)` to a method that allows it; one that can
/// never be delivered (a missing target, another organization's app) is dead-lettered and
/// the source's `onXcallFailed` is told; a target's refusal is its final answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn component_xcalls_are_delivered_in_order_or_dead_lettered() {
    let c = Cluster::start(3).await;
    let (alice, _a) = signed_up(&c, 0, "alice").await;
    let (bob, _b) = signed_up(&c, 1, "bob").await;
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let source = alice
        .apps()
        .create(typed(json!({ "name": "source", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let target = alice
        .apps()
        .create(typed(json!({ "name": "target", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let bobs = bob
        .apps()
        .create(typed(json!({ "name": "bobs", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();

    for i in 0..5 {
        let _r = alice
            .apps()
            .call(
                &source,
                "relay",
                Some(json!({ "app": target, "key": "k", "value": format!("{i}") })),
                None,
                None,
                None,
            )
            .await
            .unwrap();
    }
    // Delivered in order: the last value wins, and the outbox empties.
    crate::harness::poll::eventually(
        crate::harness::poll::EVENTUALLY,
        "the last value wins and the outbox empties",
        || async {
            let last = strong_view(&alice, &target, "get", json!({ "key": "k" })).await;
            let pending = alice
                .apps()
                .xcalls(&source, None, None)
                .await
                .map(wire)
                .unwrap()["pending"]
                .clone();
            if last == json!("4") && pending == json!(0) {
                Ok(())
            } else {
                Err((last, pending))
            }
        },
    )
    .await;
    assert_eq!(
        alice
            .apps()
            .xcalls(&source, None, None)
            .await
            .map(wire)
            .unwrap()["items"],
        json!([])
    );

    // The target refuses a method that allows no app: a final answer, no dead letter.
    let _r = alice
        .apps()
        .call(
            &source,
            "relayToSet",
            Some(json!({ "app": target, "key": "z", "value": "1" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    // A missing target and another owner's app are dead-lettered at once.
    let _r = alice
        .apps()
        .call(
            &source,
            "relay",
            Some(json!({ "app": "no-such-app", "key": "a", "value": "1" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let _r = alice
        .apps()
        .call(
            &source,
            "relay",
            Some(json!({ "app": bobs, "key": "b", "value": "1" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let dead = crate::harness::poll::eventually(
        crate::harness::poll::EVENTUALLY,
        "two dead letters and nothing pending",
        || async {
            let x = alice
                .apps()
                .xcalls(&source, None, None)
                .await
                .map(wire)
                .unwrap();
            let dead = x["items"].as_array().cloned().unwrap_or_default();
            if dead.len() == 2 && x["pending"] == json!(0) {
                Ok(dead)
            } else {
                Err(x)
            }
        },
    )
    .await;
    let paged = crate::common::paging::check(|cursor, limit| {
        let (apps, app) = (alice.apps(), source.clone());
        async move { apps.xcalls(&app, cursor.as_deref(), limit).await.map(wire) }
    })
    .await;
    assert_eq!(paged, dead, "oldest first, page by page");
    assert_eq!(dead[0]["app"], json!("no-such-app"));
    assert!(dead[0]["reason"]
        .as_str()
        .unwrap()
        .contains("does not exist"));
    assert_eq!(dead[1]["app"], json!(bobs));
    assert!(dead[1]["reason"].as_str().unwrap().contains("organization"));
    assert_eq!(
        strong_view(&alice, &target, "get", json!({ "key": "z" })).await,
        json!(null),
        "a method that allows no app ran"
    );
    assert_eq!(
        strong_view(&bob, &bobs, "get", json!({ "key": "b" })).await,
        json!(null),
        "another owner's app was reached"
    );
    // The source's onXcallFailed heard of the dead letters: it keeps the last failure per
    // method, and both went to `setFromApp`, so wait for the second (Bob's app) rather than
    // take whichever the view reads first.
    let failures = crate::harness::poll::eventually(
        crate::harness::poll::EVENTUALLY,
        "onXcallFailed heard of both dead letters",
        || async {
            let failures = strong_view(&alice, &source, "xcallFailures", json!({})).await;
            if failures["setFromApp"]
                .as_str()
                .is_some_and(|f| f.contains(&bobs))
            {
                Ok(failures)
            } else {
                Err(failures)
            }
        },
    )
    .await;
    assert!(
        failures["setFromApp"]
            .as_str()
            .is_some_and(|f| f.contains(&bobs)),
        "{failures}"
    );
    // Only the owner reads them.
    let e = bob.apps().xcalls(&source, None, None).await.unwrap_err();
    assert_eq!(e.code(), Some("NOT_FOUND"), "{e}");
}

/// Each xcall a client's call sends starts a chain that ends once it has taken
/// `MAX_XCALL_CHAIN` deliveries, however it fans out: the messages past it go to the
/// source's dead letters, and the app runs no more with no client calling.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_that_xcalls_itself_stops_at_the_chain_budget() {
    use calimero_node::component::xcall::MAX_XCALL_CHAIN;

    let c = Cluster::start(3).await;
    let (alice, _a) = signed_up(&c, 0, "alice").await;
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    async fn hops(cl: &Client, app: &str) -> u32 {
        let got = strong_view(cl, app, "get", json!({ "key": "hops" })).await;
        got.as_str().map_or(0, |n| n.parse::<u32>().unwrap())
    }
    for fanout in [1_u32, 2] {
        let app = alice
            .apps()
            .create(typed(
                json!({ "name": format!("hop{fanout}"), "bundle": &bundle }),
            ))
            .await
            .map(|a| a.app_id)
            .unwrap();
        let _r = alice
            .apps()
            .call(
                &app,
                "hop",
                Some(json!({ "fanout": fanout })),
                None,
                None,
                None,
            )
            .await
            .unwrap();
        let dead = crate::harness::poll::eventually(
            Duration::from_secs(120),
            "the chain ends in a dead letter with nothing pending",
            || async {
                let x = alice
                    .apps()
                    .xcalls(&app, None, None)
                    .await
                    .map(wire)
                    .unwrap();
                let dead = x["items"].as_array().cloned().unwrap_or_default();
                if !dead.is_empty() && x["pending"] == json!(0) {
                    Ok(dead)
                } else {
                    Err((hops(&alice, &app).await, x["pending"].clone()))
                }
            },
        )
        .await;
        assert!(
            dead.iter()
                .all(|d| d["reason"].as_str().unwrap().contains("budget")),
            "{dead:?}"
        );
        // The client's call, then each message it sent starts a chain, whose runs hand on
        // what is left: every chain takes its whole budget, and no more.
        let ran = hops(&alice, &app).await;
        assert_eq!(ran, 1 + fanout * MAX_XCALL_CHAIN);
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(hops(&alice, &app).await, ran, "the app kept running");
    }
}

/// An xcall sent from `onXcallFailed` carries on the failed message's chain: an app whose
/// handler sends again each message that is dead-lettered stops once the chain has taken
/// `MAX_XCALL_CHAIN` deliveries, the last message going to the dead letters as spent.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn xcalls_sent_from_on_xcall_failed_share_the_chain_budget() {
    use calimero_node::component::xcall::MAX_XCALL_CHAIN;

    let c = Cluster::start(3).await;
    let (alice, _a) = signed_up(&c, 0, "alice").await;
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps()
        .create(typed(json!({ "name": "bouncer", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let bounces = || async {
        let got = strong_view(&alice, &app, "get", json!({ "key": "bounces" })).await;
        got.as_str().map_or(0, |n| n.parse::<u32>().unwrap())
    };
    let _r = alice
        .apps()
        .call(
            &app,
            "bounce",
            Some(json!({ "app": "no-such-app" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let dead = crate::harness::poll::eventually(
        Duration::from_secs(120),
        "the loop ends in a spent dead letter with nothing pending",
        || async {
            let pending = alice.apps().xcalls(&app, None, None).await.unwrap().pending;
            let dead = calimero_client::pages::all_pages(|c| {
                let (apps, app) = (alice.apps(), app.clone());
                async move {
                    let x = apps.xcalls(&app, c.as_deref(), None).await?;
                    Ok((x.items, x.next))
                }
            })
            .await
            .unwrap();
            let dead: Vec<Value> = dead.into_iter().map(wire).collect();
            let spent = dead
                .last()
                .is_some_and(|d| d["reason"].as_str().unwrap().contains("budget"));
            if spent && pending == 0 {
                Ok(dead)
            } else {
                Err((bounces().await, pending, dead.len()))
            }
        },
    )
    .await;
    // The client's call, then one handler run per delivery the chain took: the handler run
    // of a dead-lettered message stands in for its delivery.
    let ran = bounces().await;
    assert_eq!(ran, 1 + MAX_XCALL_CHAIN, "{dead:?}");
    assert_eq!(dead.len(), usize::try_from(ran).unwrap(), "{dead:?}");
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(bounces().await, ran, "the app kept running");
}

/// An app calls another as the person its run serves only with that person's grant
/// (`PUT /apps/{app}/delegations/{target}`, their passkey over the methods the source's
/// release lists for the target's package): then the target sees the person as its caller
/// and `env::via()` names the source, by message, by a synchronous call and by a
/// synchronous view. Without a grant, or once it is taken back, the target sees only the
/// source app and never learns whom it served.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_calls_another_as_the_person_only_with_their_grant() {
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[43; 32]);
    let c = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("alice org", None, None).await.unwrap();
    let alice_id = alice.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let uses = json!({
        "cal": { "package": "com.test.d-cal", "range": "^1", "mode": "attach",
                 "methods": ["recordWho", "whoView"] },
    });
    for (package, u) in [("com.test.d-cal", Value::Null), ("com.test.d-plugin", uses)] {
        let _ = alice
            .packages()
            .upload(
                mpk_using(package, "1.0.0", &kv_wasm(), &publisher, &[], u),
                None,
            )
            .await
            .unwrap();
    }
    let create = |name: &str, package: &str| {
        typed(json!({ "name": name, "package": package, "version": "1.0.0" }))
    };
    let target = alice
        .apps()
        .create(create("calendar", "com.test.d-cal"))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let source = alice
        .apps()
        .create(create("plugin", "com.test.d-plugin"))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let as_app = format!("app:{source}");
    let as_alice = format!("account:{alice_id} via:{source}");
    let delivered = |key: String| {
        let (alice, target) = (&alice, &target);
        async move {
            let key = &key;
            crate::harness::poll::eventually(
                crate::harness::poll::EVENTUALLY,
                &format!("{key} delivered"),
                || async move {
                    let seen = strong_view(alice, target, "get", json!({ "key": key })).await;
                    if seen.is_null() {
                        Err(seen)
                    } else {
                        Ok(seen)
                    }
                },
            )
            .await
        }
    };

    // No grant: the calendar sees the plugin, never Alice.
    let _r = who_call(
        &alice,
        &source,
        "relayWho",
        json!({ "app": target, "key": "before" }),
    )
    .await;
    assert_eq!(delivered("before".into()).await, json!(as_app));
    assert_eq!(
        who_call(&alice, &source, "askWho", json!({ "app": target })).await,
        json!(as_app)
    );

    // Alice grants it with her passkey, over exactly the methods the release lists.
    let e = alice
        .apps()
        .delegate(&source, &target, None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("CONFIRM_REQUIRED"), "{e}");
    let granted = alice
        .apps()
        .delegate(&source, &target, Some(&mut pk))
        .await
        .map(wire)
        .unwrap();
    assert_eq!(
        granted["methods"],
        json!(["recordWho", "whoView"]),
        "{granted}"
    );
    let listed = alice
        .apps()
        .delegations(&source, None, None)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(
        listed["items"],
        json!([{ "target": target, "methods": ["recordWho", "whoView"] }])
    );
    crate::common::paging::refuses_bad_input(|cursor, limit| {
        let (apps, app) = (alice.apps(), source.clone());
        async move {
            apps.delegations(&app, cursor.as_deref(), limit)
                .await
                .map(wire)
        }
    })
    .await;

    // Now the calendar sees Alice through the plugin: by message (once the logged cluster
    // version lets an outbox row name her, shortly after start), call and view.
    let mut seen = Value::Null;
    for i in 0..100 {
        let key = format!("after{i}");
        let _r = who_call(
            &alice,
            &source,
            "relayWho",
            json!({ "app": target, "key": key }),
        )
        .await;
        seen = delivered(key).await;
        if seen == json!(as_alice) {
            break;
        }
        assert_eq!(seen, json!(as_app), "only the plugin or Alice through it");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert_eq!(seen, json!(as_alice));
    let _r = who_call(
        &alice,
        &source,
        "callWho",
        json!({ "app": target, "key": "sync" }),
    )
    .await;
    assert_eq!(
        strong_view(&alice, &target, "get", json!({ "key": "sync" })).await,
        json!(as_alice)
    );
    assert_eq!(
        who_call(&alice, &source, "askWho", json!({ "app": target })).await,
        json!(as_alice)
    );
    // Alice calling the calendar herself came through no app.
    assert_eq!(
        strong_view(&alice, &target, "whoView", json!({})).await,
        json!(format!("account:{alice_id}"))
    );

    // Taken back (no passkey needed): the plugin is itself again.
    let _ok = alice.apps().undelegate(&source, &target).await.unwrap();
    let _r = who_call(
        &alice,
        &source,
        "relayWho",
        json!({ "app": target, "key": "revoked" }),
    )
    .await;
    assert_eq!(delivered("revoked".into()).await, json!(as_app));
    let e = alice.apps().undelegate(&source, &target).await.unwrap_err();
    assert_eq!(e.code(), Some("NOT_DELEGATED"), "{e}");

    // A release that lists nothing for the target's package has nothing to grant.
    let e = alice
        .apps()
        .delegate(&target, &source, Some(&mut pk))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("NOTHING_TO_DELEGATE"), "{e}");
}

async fn who_call(client: &Client, app: &str, method: &str, args: Value) -> Value {
    client
        .apps()
        .call(app, method, Some(args), None, None, None)
        .await
        .unwrap()
        .result
}

/// The upgrade suite's case: an app's dead letters move with it. A new replica catches
/// up from the log, the send and its dead-lettering applied in one batch, and lists the
/// dead letter its leader wrote; a node that no longer holds a replica answers
/// `GET /apps/{app}/xcalls` from one, as the other app routes do.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn dead_letters_move_with_the_app_and_any_node_lists_them() {
    let c = Cluster::start(4).await;
    let (alice, _a) = signed_up(&c, 0, "alice").await;
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let source = alice
        .apps()
        .create(typed(json!({ "name": "source", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let _r = alice
        .apps()
        .call(
            &source,
            "relay",
            Some(json!({ "app": "no-such-app", "key": "a", "value": "1" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let dead_of = |x: &Value| x["items"].as_array().cloned().unwrap_or_default();
    let before = crate::harness::poll::eventually(
        crate::harness::poll::EVENTUALLY,
        "a dead letter",
        || async {
            let before = dead_of(
                &alice
                    .apps()
                    .xcalls(&source, None, None)
                    .await
                    .map(wire)
                    .unwrap(),
            );
            if before.is_empty() {
                Err(before)
            } else {
                Ok(before)
            }
        },
    )
    .await;
    assert_eq!(before.len(), 1, "{before:?}");
    assert_eq!(before[0]["app"], json!("no-such-app"));

    // Move it off a follower onto the spare node, a learner catching up from the log.
    let info = alice.apps().get(&source).await.map(wire).unwrap();
    let replicas: Vec<u64> = serde_json::from_value(info["replicas"].clone()).unwrap();
    let spare = (1..=4).find(|n| !replicas.contains(n)).unwrap();
    let leader = c.app_leader(&source).unwrap() as u64 + 1;
    let off = *replicas.iter().find(|r| **r != leader).unwrap();
    let moved: Vec<u64> = replicas
        .iter()
        .copied()
        .filter(|r| *r != off)
        .chain([spare])
        .collect();
    let ops = c.client(leader as usize - 1);
    ops.use_api_key("ops-secret").await;
    let _ = ops
        .ops()
        .set_replicas(&source, typed(json!(moved)), Some(&common::operator_sign))
        .await
        .unwrap();

    // The new replica's own state, once it applied the dead-lettering: the letter is there.
    let node = &c.nodes[spare as usize - 1].as_ref().unwrap().node;
    let local = crate::harness::poll::found(
        crate::harness::poll::EVENTUALLY,
        "the new replica applied the dead-lettering",
        || {
            node.hosted(&source).and_then(|g| {
                g.read_local(|m, _| {
                    (m.state.component.head.xcall.first == 1).then(|| m.dead_letters())
                })
            })
        },
    )
    .await;
    assert_eq!(
        serde_json::to_value(&local).unwrap(),
        Value::Array(before.clone()),
        "the new replica lost the dead letter"
    );

    // Every node lists it: the new replica, and the node the app moved off, by forwarding.
    let session = alice.session().await.unwrap();
    for n in [spare, off] {
        let cl = c.client(n as usize - 1);
        cl.use_session(session.clone()).await;
        let x = cl
            .apps()
            .xcalls(&source, None, None)
            .await
            .map(wire)
            .unwrap_or_else(|e| panic!("node {n}: {e}"));
        assert_eq!(dead_of(&x), before, "node {n}");
    }
}

/// A synchronous xcall: the forms app (kv) verifies a captcha answer with the captcha
/// service, another app in the same organization, inside its own call, and writes only if
/// it passed. The challenge is spent in the captcha app's own log; a second use fails; an
/// app in another organization cannot reach the service.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_call_verifies_a_captcha_with_another_app_in_the_same_request() {
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let captcha_bundle = alice
        .packages()
        .bundle_put(wasm("fixture-captcha"))
        .await
        .map(|b| b.hash)
        .unwrap();
    let captcha = alice
        .apps()
        .create(typed(
            json!({ "name": "captcha", "bundle": &captcha_bundle }),
        ))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let kv_bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let forms = alice
        .apps()
        .create(typed(json!({ "name": "forms", "bundle": &kv_bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();

    let puzzle = alice
        .apps()
        .call(&captcha, "challenge", Some(json!({})), None, None, None)
        .await
        .unwrap()
        .result;
    let id = puzzle["id"].as_str().unwrap().to_owned();
    let answer = strong_view(&alice, &captcha, "answerOf", json!({ "id": id })).await;
    let answer = answer.as_str().unwrap().to_owned();
    let human = |value: &str, answer: &str| json!({ "key": "k", "value": value, "captcha": captcha, "challenge": id, "answer": answer });

    // A person cannot spend a challenge directly.
    let e = alice
        .apps()
        .call(
            &captcha,
            "verify",
            Some(json!({ "id": id, "answer": answer })),
            None,
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(e.details().unwrap()["code"], "AppsOnly", "{e}");

    // The forms app's call verifies in the captcha app, then writes, in one request.
    let _r = alice
        .apps()
        .call(
            &forms,
            "setHuman",
            Some(human("v", &answer)),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        strong_view(&alice, &forms, "get", json!({ "key": "k" })).await,
        json!("v")
    );
    // The captcha app logged the spend; a view through `xcall.view` sees it.
    assert_eq!(
        strong_view(&alice, &captcha, "status", json!({ "id": id })).await,
        json!("spent")
    );
    assert_eq!(
        strong_view(
            &alice,
            &forms,
            "captchaStatus",
            json!({ "captcha": captcha, "challenge": id })
        )
        .await,
        json!("spent")
    );

    // A spent challenge does not pass again, and nothing is written.
    let e = alice
        .apps()
        .call(
            &forms,
            "setHuman",
            Some(human("v2", &answer)),
            None,
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(e.details().unwrap()["code"], "CaptchaFailed", "{e}");
    assert_eq!(
        strong_view(&alice, &forms, "get", json!({ "key": "k" })).await,
        json!("v")
    );

    // An app in another organization (Bob's personal one) cannot reach the service.
    let (bob, _b) = signed_up(&c, 1, "bob").await;
    let bobs_bundle = bob
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let bobs = bob
        .apps()
        .create(typed(json!({ "name": "forms", "bundle": &bobs_bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let e = bob
        .apps()
        .call(
            &bobs,
            "setHuman",
            Some(human("x", &answer)),
            None,
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(e.details().unwrap()["code"], "XcallFailed", "{e}");
    assert!(
        e.details().unwrap()["fields"]["message"]
            .as_str()
            .unwrap()
            .contains("no such app"),
        "{e}"
    );
}

/// `xcall.batch`: two calls a run awaits together (`app::join!`) run at once. `bumpBoth`
/// calls `slowBump` (host-made randomness, then a count) on two apps; to two different apps
/// both start together, where the same two calls to one app take turns on that app's
/// proposal lock (the second starts once the first committed), which is what a host running
/// a batch one after another would do with any two. Each target applies its call once, and
/// a re-run of the caller (the same key after a timeout, which is not logged) replays both
/// answers instead of counting again.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn joined_sync_calls_run_at_once_and_a_rerun_replays_them() {
    // The stalled run must end on the wall clock (`TIMEOUT`, not logged), and `slowBump`'s
    // body is sized in wall time. Both draw host randomness, which costs fuel per byte,
    // so their fuel is lifted, as `timeouts_are_not_logged` lifts it: the wall clock
    // ends them, never the fuel.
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
    let mut apps = Vec::new();
    for name in ["source", "left", "right"] {
        let created = alice
            .apps()
            .create(typed(json!({ "name": name, "bundle": &bundle })))
            .await
            .map(|a| a.app_id)
            .unwrap();
        apps.push(created);
    }
    let (source, left, right) = (&apps[0], &apps[1], &apps[2]);
    // Calibrate: how many spins make one `slowBump` body take about `BODY` on this machine
    // (and build), so the same target's two calls in turn stay within the caller's 2 s budget.
    const BODY: Duration = Duration::from_millis(300);
    let direct = |spins: u32| {
        let (alice, left) = (&alice, apps[1].clone());
        async move {
            let started = std::time::Instant::now();
            let _r = alice
                .apps()
                .call(
                    &left,
                    "slowBump",
                    Some(json!({ "key": "calibrate", "spins": spins })),
                    None,
                    None,
                    None,
                )
                .await
                .unwrap();
            started.elapsed()
        }
    };
    // A call's own cost (its run, its commit, the network) is in every timing and grows
    // under load, so a spin's cost is the difference 30 more spins make, never a whole
    // call divided by its spins (that sized the body from the overhead and left it ~70 ms
    // under load, too short to tell at once from in turn).
    let _warm = direct(1).await;
    let few = direct(10).await.min(direct(10).await);
    let more = direct(40).await.min(direct(40).await);
    let per_spin = (more.saturating_sub(few) / 30).max(Duration::from_micros(100));
    let spins = u32::try_from(BODY.as_micros() / per_spin.as_micros().max(1))
        .unwrap_or(u32::MAX)
        .clamp(10, 2_000);
    let both = |a: &str, b: &str, key: &str, stall: bool, idem: Option<String>| {
        let args = json!({ "a": a, "b": b, "key": key, "spins": spins, "stall": stall });
        let (alice, source) = (&alice, source.clone());
        async move {
            let started = std::time::Instant::now();
            let answer = alice
                .apps()
                .call(&source, "bumpBoth", Some(args), idem.as_deref(), None, None)
                .await;
            (answer, started.elapsed())
        }
    };
    let count = |app: &str, key: &str| {
        let (alice, app, key) = (&alice, app.to_owned(), key.to_owned());
        async move { strong_view(alice, &app, "get", json!({ "key": key })).await }
    };

    // Warm: every node has prepared the component and each app's group has a leader.
    let (warm, _) = both(left, right, "warm", false, None).await;
    assert_eq!(warm.unwrap().result, json!([1, 1]));

    // When each target call started: `slowBump` keeps its run's time (the entry's, stamped
    // under the target's proposal lock as the run starts) under `<key>@<count>`. Two apps'
    // calls start together; one app's second call starts once its first committed. Wall
    // time cannot tell them apart on a loaded machine (the bodies are CPU work, and two at
    // once share its cores); when each started can.
    let started = |app: &str, key: String| {
        let (alice, app) = (&alice, app.to_owned());
        async move {
            let at = strong_view(alice, &app, "get", json!({ "key": key })).await;
            at.as_str()
                .and_then(|t| t.parse::<u64>().ok())
                .unwrap_or_else(|| panic!("{key} holds no start time: {at}"))
        }
    };
    let (mut apart_gap, mut turn_gap) = (u64::MAX, u64::MAX);
    let (mut apart, mut together) = (Duration::MAX, Duration::MAX);
    for round in 0..2 {
        let key = format!("apart{round}");
        let (r, took) = both(left, right, &key, false, None).await;
        assert_eq!(r.unwrap().result, json!([1, 1]));
        apart = apart.min(took);
        let (a, b) = (
            started(left, format!("{key}@1")).await,
            started(right, format!("{key}@1")).await,
        );
        apart_gap = apart_gap.min(a.abs_diff(b));
        // Both start at once, so which takes the target's lock first varies.
        let key = format!("same{round}");
        let (r, took) = both(left, left, &key, false, None).await;
        let mut counts: Vec<u64> = serde_json::from_value(r.unwrap().result).unwrap();
        counts.sort_unstable();
        assert_eq!(counts, [1, 2], "one app, its two calls in turn");
        together = together.min(took);
        let (first, second) = (
            started(left, format!("{key}@1")).await,
            started(left, format!("{key}@2")).await,
        );
        turn_gap = turn_gap.min(second.saturating_sub(first));
    }
    eprintln!(
        "{spins} spins; two apps at once: {apart:?}, starts {apart_gap} ms apart; \
         one app twice: {together:?}, starts {turn_gap} ms apart"
    );
    assert!(
        apart_gap.saturating_mul(2) < turn_gap,
        "two apps' calls started {apart_gap} ms apart, one app's {turn_gap} ms: not at once"
    );

    // A run that times out after both calls: each target applied its call once. Sent
    // once, raw: `apps().call` sends a call again while the node answers `503`, and
    // a timeout is one, so through it the stalled run would run seven times, about 20 s.
    let key = "replay".to_owned();
    let stalled = alice
        .transport()
        .json(
            // App ids are base64url: nothing in one needs escaping in a path.
            Request::new(Method::POST, format!("apps/{source}/intents")).json(json!({
                "method": "bumpBoth",
                "args": { "a": left, "b": right, "key": &key, "spins": spins, "stall": true },
                "idempotencyKey": &key,
            })),
        )
        .await;
    let e = stalled.unwrap_err();
    assert_eq!(e.code(), Some("TIMEOUT"), "{e}");
    assert_eq!(count(left, &key).await, json!("1"));
    assert_eq!(count(right, &key).await, json!("1"));
    // The retry under the same key runs the caller again: both calls replay their answers.
    let (retried, _) = both(left, right, &key, false, Some(key.clone())).await;
    assert_eq!(retried.unwrap().result, json!([1, 1]));
    assert_eq!(count(left, &key).await, json!("1"));
    assert_eq!(count(right, &key).await, json!("1"));
}

/// A run's wall clock is a deadline its host calls keep too, not only its guest code
/// (the engine's epoch deadline is checked only while the guest runs). `bumpBoth` on one
/// target twice waits for that target's two calls in turn, each of which runs to its own
/// deadline: twice the budget. The caller does not wait that out (nor `SYNC_XCALL_WAIT`,
/// 3 s); it ends `TIMEOUT` at its own deadline, as a run that overruns in its own code does.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_run_waiting_in_a_host_call_ends_at_its_own_deadline() {
    const WALL: Duration = Duration::from_millis(600);
    // Unlimited fuel: the targets spin (host-made randomness) until their wall clock stops
    // them, never out of fuel.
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
        // Warm: the component is prepared and the app's group leads before anything is timed.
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
    // Sent once, raw: `apps().call` sends a call again while the node answers `503`.
    let started = std::time::Instant::now();
    let answer = alice
        .transport()
        .json(
            Request::new(Method::POST, format!("apps/{source}/intents")).json(json!({
                "method": "bumpBoth",
                "args": { "a": target, "b": target, "key": "k", "spins": 1_000_000 },
            })),
        )
        .await;
    let took = started.elapsed();
    eprintln!("a {WALL:?} run waiting on two {WALL:?} calls in turn answered after {took:?}");
    let e = answer.unwrap_err();
    assert_eq!(e.code(), Some("TIMEOUT"), "{e}");
    assert!(
        took < WALL + WALL / 2,
        "the run went on {took:?} on a {WALL:?} budget"
    );
    // The target's second call goes on without the run that asked for it: let it end before
    // the cluster stops under it.
    tokio::time::sleep(WALL * 2).await;
}

/// A call makes an outbound request itself. The forms app (kv) asks the captcha
/// service (a signed release declaring Turnstile's siteverify, and binding
/// `TURNSTILE_SECRET` to its `secret` body field) inside its call; the service checks the
/// token with Turnstile from its own call, through the outbound gate (declared, approved,
/// the operator's host and secret, which the node attaches to the form itself), and the
/// forms app writes only on a pass. A spent token does not pass again.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_call_checks_a_turnstile_token_through_a_captcha_service() {
    const PACKAGE: &str = "com.calimero.captcha";
    const HOST: &str = "challenges.cloudflare.com";
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[11; 32]);
    let signer = calimero_bundle::derive_signer_id_did_key(publisher.verifying_key().as_bytes());
    let settings = calimero_outbound::OutboundSettings {
        enabled: true,
        hosts: vec![HOST.to_owned()],
        testing: Some(calimero_outbound::OutboundTestSettings {
            turnstile: true,
            secrets: [(
                "TURNSTILE_SECRET".to_owned(),
                calimero_outbound::TestSecretSettings {
                    // Cloudflare's test secret that passes every unspent token.
                    value: "1x0000000000000000000000000000000AA".to_owned(),
                    packages: vec![PACKAGE.to_owned()],
                    signers: vec![signer],
                    hosts: vec![HOST.to_owned()],
                },
            )]
            .into(),
            ..calimero_outbound::OutboundTestSettings::default()
        }),
        ..calimero_outbound::OutboundSettings::default()
    };
    let service = calimero_outbound::OutboundService::from_settings(&settings).unwrap();
    let c = Cluster::start_with(3, |cfg| cfg.outbound.clone_from(&service)).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("alice org", None, None).await.unwrap();
    let _ = alice
        .packages()
        .upload(
            mpk_bound(
                PACKAGE,
                "0.1.0",
                (&wasm("fixture-captcha"), None),
                &publisher,
                &[calimero_outbound::TURNSTILE_VERIFY_URL],
                Some(
                    [(
                        "TURNSTILE_SECRET".to_owned(),
                        calimero_bundle::BundleSecret::body_field(
                            HOST,
                            &["/turnstile/v0/siteverify"],
                            "secret",
                        ),
                    )]
                    .into(),
                ),
                Value::Null,
                (None, None),
            ),
            None,
        )
        .await
        .unwrap();
    let captcha = alice
        .apps()
        .create(typed(json!({ "name": "captcha", "package": PACKAGE })))
        .await
        .map(wire)
        .unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();
    let kv_bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let forms = alice
        .apps()
        .create(typed(json!({ "name": "forms", "bundle": &kv_bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let human = |value: &str, token: &str| json!({ "key": "k", "value": value, "captcha": captcha, "token": token });

    // Not approved yet: the service's request is refused, the token is not passed.
    let e = alice
        .apps()
        .call(
            &forms,
            "setHumanTurnstile",
            Some(human("v", "tok-0")),
            Some("k-0"),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(e.details().unwrap()["code"], "CaptchaFailed", "{e}");

    // Approved: Turnstile accepts the token, checked from the service's own call, and
    // the forms app writes in the same request.
    let _ = alice
        .orgs()
        .outbound_approval(
            &home_org(&alice).await,
            PACKAGE,
            Some(typed(json!("manifest"))),
            Some(false),
            Some(&mut pk),
        )
        .await
        .map(wire)
        .unwrap();
    let first = alice
        .apps()
        .call(
            &forms,
            "setHumanTurnstile",
            Some(human("v", "tok-1")),
            Some("k-1"),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        strong_view(&alice, &forms, "get", json!({ "key": "k" })).await,
        json!("v")
    );
    // The same call again replays its logged answer.
    let again = alice
        .apps()
        .call(
            &forms,
            "setHumanTurnstile",
            Some(human("v", "tok-1")),
            Some("k-1"),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(again.index, first.index);
    // Another call with the spent token: Turnstile answers "timeout-or-duplicate".
    let e = alice
        .apps()
        .call(
            &forms,
            "setHumanTurnstile",
            Some(human("v2", "tok-1")),
            Some("k-2"),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(e.details().unwrap()["code"], "CaptchaFailed", "{e}");
    assert_eq!(
        strong_view(&alice, &forms, "get", json!({ "key": "k" })).await,
        json!("v")
    );
}
