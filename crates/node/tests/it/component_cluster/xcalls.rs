//! Xcalls between apps: delivery order, dead letters, the chain budget, calls as
//! the person, and synchronous calls such as a captcha check.

use super::*;
use crate::harness::poll;
use calimero_node::component::xcall::DELEGATION_REQUIRED;
use calimero_node::system::compare_versions;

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

/// A message whose target moved to another organization before it judged the call is dead-lettered
/// once, as soon as the source's node knows of the move, and `onXcallFailed` is told once.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_message_whose_target_moved_before_it_ran_is_dead_lettered() {
    let read_wait = Duration::from_secs(1);
    let c = Cluster::start_with(3, |cfg| cfg.read_wait = read_wait).await;
    let node = |i: usize| &c.nodes[i].as_ref().unwrap().node;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice.packages().bundle_put(kv_wasm()).await.unwrap().hash;
    let home = home_org(&alice).await;
    let other = alice.orgs().create("other", None, None).await.unwrap();
    let other = other.org_id;
    // The source's node falls behind on root below: it leads nothing the move writes to.
    let sends = (1..3)
        .find(|i| !node(*i).system.status().is_leader)
        .unwrap();
    for org in [&home, &other] {
        poll::until(poll::EVENTUALLY, "it holds the organization", || {
            node(sends).tenant_replica(org).is_some()
        })
        .await;
        common::another_leads_org(&c.nodes, sends, org).await;
    }
    let mut apps = Vec::new();
    for (name, leads) in [("source", sends), ("target", 3 - sends)] {
        let body = json!({ "name": name, "bundle": bundle, "org": home });
        let app = alice.apps().create(typed(body)).await.unwrap().app_id;
        poll::eventually(poll::EVENTUALLY, "its node leads the app", || async {
            let now = c.app_leader(&app).ok_or("no leader")?;
            if now != leads {
                let group = node(now).hosted(&app).unwrap();
                let _handed = group.hand_lead_to(node(leads).config.node_id).await;
                return Err("another leads");
            }
            Ok(())
        })
        .await;
        apps.push(app);
    }
    let (source, target) = (&apps[0], &apps[1]);

    let pause = |on| {
        for cfg in &c.configs {
            calimero_node::testing::pause_xcalls(&cfg.data_dir, on);
        }
    };
    pause(true);
    let relay = json!({ "app": target, "key": "k", "value": "1" });
    let sent = (alice.apps()).call(source, "relay", Some(relay), None, None, None);
    let _sent = sent.await.unwrap();
    let runs = || (0..3).map(|i| node(i).logged_runs()).sum::<u64>();
    let before = runs();
    let (reached, judge) = node(3 - sends).hold_next_judgment();
    pause(false);
    reached.notified().await;
    let dir = &node(sends).config.data_dir;
    let root = calimero_node::node::SYSTEM_GROUP;
    calimero_log::testing::hold_apply(dir, root);
    let moved = (alice.apps()).app_move(target, &other, Some(false), Some(&mut pk));
    let _moved = moved.await.unwrap();
    judge.notify_one();
    // Past the wait for root of the attempt the target refuses.
    tokio::time::sleep(read_wait * 3).await;
    let report = || {
        let group = node(sends).hosted(source).unwrap();
        let report = group.read_local(|m, _| (m.xcalls_report(), m.dead_letters().len()));
        (report.0["pending"].clone(), report.1)
    };
    let behind = report();
    calimero_log::testing::release_apply(dir, root);
    assert_eq!(behind, (json!(1), 0), "it waits while its node is behind");

    let told = eventually(&alice, source, "xcallFailures", json!({}), |f| {
        f["setFromApp"].is_string()
    })
    .await;
    let told = told["setFromApp"].as_str().unwrap();
    assert!(told.contains("not in the same organization"), "{told}");
    assert_eq!(report(), (json!(0), 1));
    assert_eq!(runs() - before, 1, "onXcallFailed alone ran, once");
}

/// Each xcall a client's call sends starts a chain that ends once it has taken
/// `MAX_XCALL_CHAIN` deliveries, however it fans out: the messages past it go to the
/// source's dead letters, and the app runs no more with no client calling.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_that_xcalls_itself_stops_at_the_chain_budget() {
    stops_at_the_chain_budget(1).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_that_xcalls_itself_twice_a_run_stops_at_each_chains_budget() {
    stops_at_the_chain_budget(2).await;
}

async fn stops_at_the_chain_budget(fanout: u32) {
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

/// A calendar app, a plugin app whose release lists `declared` of the calendar's methods
/// to call as the person, and Alice, who reaches both.
struct Plugin {
    c: Cluster,
    alice: Client,
    pk: SoftAuthenticator,
    alice_id: String,
    source: String,
    target: String,
}

impl Plugin {
    /// `recorded`: the releases keep their methods in the system state; otherwise the cluster
    /// stays on the version before that, and they are read from the manifest.
    async fn start(declared: &[&str], recorded: bool) -> Self {
        let publisher = ed25519_dalek::SigningKey::from_bytes(&[43; 32]);
        let c = Cluster::start_with(3, |cfg| {
            if !recorded {
                calimero_node::testing::advertise_cluster_version(&cfg.public_url, Some("1.0.0"));
            }
        })
        .await;
        let (alice, pk) = signed_up(&c, 0, "alice").await;
        let _org = alice.orgs().create("alice org", None, None).await.unwrap();
        let alice_id = alice.auth().me().await.map(wire).unwrap()["accountId"]
            .as_str()
            .unwrap()
            .to_owned();
        let uses = json!({
            "cal": { "package": "com.test.d-cal", "range": "^1", "mode": "attach",
                     "methods": declared },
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
        let kept = c.nodes[0].as_ref().unwrap().node.sys(|s| {
            let release = s.packages.records["com.test.d-plugin"].versions["1.0.0"].clone();
            release.uses["cal"].methods.clone()
        });
        assert_eq!(kept.is_some(), recorded, "{kept:?}");
        Self {
            c,
            alice,
            pk,
            alice_id,
            source,
            target,
        }
    }

    /// Publishes release `version` of the plugin, listing `declared` of the calendar's methods.
    async fn publish_plugin(&self, version: &str, declared: &[&str]) {
        let publisher = ed25519_dalek::SigningKey::from_bytes(&[43; 32]);
        let uses = json!({
            "cal": { "package": "com.test.d-cal", "range": "^1", "mode": "attach",
                     "methods": declared },
        });
        let mpk = mpk_using(
            "com.test.d-plugin",
            version,
            &kv_wasm(),
            &publisher,
            &[],
            uses,
        );
        let _ = self.alice.packages().upload(mpk, None).await.unwrap();
    }

    fn as_app(&self) -> String {
        format!("app:{}", self.source)
    }

    fn as_alice(&self) -> String {
        format!("account:{} via:{}", self.alice_id, self.source)
    }

    /// What the calendar stored under `key`, once its leader applied it.
    async fn delivered(&self, key: &str) -> Value {
        crate::harness::poll::eventually(
            crate::harness::poll::EVENTUALLY,
            &format!("{key} delivered"),
            || async move {
                let seen =
                    strong_view(&self.alice, &self.target, "get", json!({ "key": key })).await;
                if seen.is_null() {
                    Err(seen)
                } else {
                    Ok(seen)
                }
            },
        )
        .await
    }

    /// What the calendar holds under `key` now, without waiting for it.
    async fn stored(&self, key: &str) -> Value {
        strong_view(&self.alice, &self.target, "get", json!({ "key": key })).await
    }

    /// The plugin's dead letters for `method` of the calendar, waited for until `n` are listed.
    async fn dead_letters(&self, n: usize) -> Vec<Value> {
        crate::harness::poll::eventually(
            crate::harness::poll::EVENTUALLY,
            "the dead letters",
            || async {
                let x = self
                    .alice
                    .apps()
                    .xcalls(&self.source, None, None)
                    .await
                    .map(wire)
                    .unwrap();
                let dead = x["items"].as_array().cloned().unwrap_or_default();
                if dead.len() >= n {
                    Ok(dead)
                } else {
                    Err(dead)
                }
            },
        )
        .await
    }

    /// The fields of the `XcallFailed` the plugin's method fails with.
    async fn refused(&self, method: &str, args: Value) -> Value {
        let e = (self.alice.apps())
            .call(&self.source, method, Some(args), None, None, None)
            .await
            .unwrap_err();
        let calimero_client::Error::Api { details, .. } = e else {
            panic!("not an app error: {e}");
        };
        assert_eq!(details["code"], json!("XcallFailed"), "{details}");
        details["fields"].clone()
    }

    async fn grant(&mut self) {
        let _granted = self
            .alice
            .apps()
            .delegate(&self.source, &self.target, Some(&mut self.pk))
            .await
            .unwrap();
    }

    /// Grants and takes back the delegation once Alice is named through it, so later
    /// messages name her whatever the cluster version was at start.
    async fn warm_up(&mut self) {
        self.grant().await;
        self.until_alice_is_named().await;
        let _ok = (self.alice.apps())
            .undelegate(&self.source, &self.target)
            .await
            .unwrap();
    }

    /// Sends `recordWho` as Alice until the calendar sees her through the plugin: an outbox
    /// row names her only once the logged cluster version brings it, shortly after start.
    async fn until_alice_is_named(&self) {
        let mut seen = Value::Null;
        for i in 0..100 {
            let key = format!("named{i}");
            let _r = who_call(
                &self.alice,
                &self.source,
                "relayWho",
                json!({ "app": self.target, "key": key }),
            )
            .await;
            seen = self.delivered(&key).await;
            if seen == json!(self.as_alice()) {
                return;
            }
            assert_eq!(
                seen,
                json!(self.as_app()),
                "only the plugin or Alice through it"
            );
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        panic!("the calendar never saw Alice through the plugin: {seen}");
    }
}

/// The refusal an app gets for a method of the target its release lists to call as the
/// person and the person has not granted: the node's refusal, with the target and method.
fn assert_delegation_required(fields: &Value, target: &str, method: &str) {
    assert_eq!(fields["error"], json!(DELEGATION_REQUIRED), "{fields}");
    assert_eq!(
        fields["details"],
        json!({ "target": target, "method": method }),
        "{fields}"
    );
    assert!(fields["message"].is_string(), "{fields}");
}

/// An app calls another as the person its run serves only with that person's grant
/// (`PUT /apps/{app}/delegations/{target}`, their passkey over the methods the source's
/// release lists for the target's package): then the target sees the person as its caller
/// and `env::via()` names the source, by message, by a synchronous call and by a
/// synchronous view. Without a grant, or once it is taken back, the call is refused
/// (`DELEGATION_REQUIRED`) and the target never sees the source app in the person's place.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_calls_another_as_the_person_only_with_their_grant() {
    let mut p = Plugin::start(&["recordWho", "whoView"], true).await;
    let (source, target) = (p.source.clone(), p.target.clone());
    p.warm_up().await;

    // No grant: every kind of call is refused, and the calendar runs nothing as the plugin.
    let _r = who_call(
        &p.alice,
        &source,
        "relayWho",
        json!({ "app": target, "key": "before" }),
    )
    .await;
    let dead = p.dead_letters(1).await;
    assert_eq!(dead[0]["app"], json!(target), "{dead:?}");
    assert_eq!(dead[0]["method"], json!("recordWho"), "{dead:?}");
    let reason = dead[0]["reason"].as_str().unwrap();
    assert!(reason.starts_with(DELEGATION_REQUIRED), "{reason}");
    assert_eq!(p.stored("before").await, Value::Null);
    let called = p
        .refused("callWho", json!({ "app": target, "key": "sync" }))
        .await;
    assert_delegation_required(&called, &target, "recordWho");
    let asked = p.refused("askWho", json!({ "app": target })).await;
    assert_delegation_required(&asked, &target, "whoView");
    assert_eq!(p.stored("sync").await, Value::Null);

    // Alice grants it with her passkey, over exactly the methods the release lists.
    let e = p
        .alice
        .apps()
        .delegate(&source, &target, None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("CONFIRM_REQUIRED"), "{e}");
    let granted = p
        .alice
        .apps()
        .delegate(&source, &target, Some(&mut p.pk))
        .await
        .map(wire)
        .unwrap();
    assert_eq!(
        granted["methods"],
        json!(["recordWho", "whoView"]),
        "{granted}"
    );
    let listed = p
        .alice
        .apps()
        .delegations(&source, None, None)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(
        listed["items"],
        json!([{ "target": target, "methods": ["recordWho", "whoView"] }])
    );
    // It is not another app's key's to take back, nor a read-only one's.
    for scope in [
        json!({ "package": "com.test.d-cal" }),
        json!({ "package": "com.test.d-plugin", "readOnly": true }),
    ] {
        let key = common::with_key(p.c.client(1), &p.alice, &mut p.pk, scope.clone()).await;
        let e = key.apps().undelegate(&source, &target).await.unwrap_err();
        assert_eq!(e.code(), Some("FORBIDDEN"), "{scope}: {e}");
    }
    crate::common::paging::refuses_bad_input(|cursor, limit| {
        let (apps, app) = (p.alice.apps(), source.clone());
        async move {
            apps.delegations(&app, cursor.as_deref(), limit)
                .await
                .map(wire)
        }
    })
    .await;

    // Now the calendar sees Alice through the plugin: by message, call and view.
    p.until_alice_is_named().await;
    let _r = who_call(
        &p.alice,
        &source,
        "callWho",
        json!({ "app": target, "key": "sync" }),
    )
    .await;
    assert_eq!(p.stored("sync").await, json!(p.as_alice()));
    assert_eq!(
        who_call(&p.alice, &source, "askWho", json!({ "app": target })).await,
        json!(p.as_alice())
    );
    // Alice calling the calendar herself came through no app.
    assert_eq!(
        strong_view(&p.alice, &target, "whoView", json!({})).await,
        json!(format!("account:{}", p.alice_id))
    );

    // A message sent while the grant stood, taken back before it is delivered: refused
    // at the delivery, never run as the plugin.
    let dirs: Vec<_> = p.c.configs.iter().map(|c| c.data_dir.clone()).collect();
    for dir in &dirs {
        calimero_node::testing::pause_xcalls(dir, true);
    }
    let _r = who_call(
        &p.alice,
        &source,
        "relayWho",
        json!({ "app": target, "key": "revoked" }),
    )
    .await;
    let _ok = p.alice.apps().undelegate(&source, &target).await.unwrap();
    for dir in &dirs {
        calimero_node::testing::pause_xcalls(dir, false);
    }
    let dead = p.dead_letters(2).await;
    assert!(
        dead.iter().all(|d| d["reason"]
            .as_str()
            .unwrap()
            .starts_with(DELEGATION_REQUIRED)),
        "{dead:?}"
    );
    assert_eq!(p.stored("revoked").await, Value::Null);
    let asked = p.refused("askWho", json!({ "app": target })).await;
    assert_delegation_required(&asked, &target, "whoView");
    let e = p
        .alice
        .apps()
        .undelegate(&source, &target)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("NOT_DELEGATED"), "{e}");

    // A release that lists nothing for the target's package has nothing to grant.
    let e = p
        .alice
        .apps()
        .delegate(&target, &source, Some(&mut p.pk))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("NOTHING_TO_DELEGATE"), "{e}");
}

/// A method the release does not list runs as the source app, granted or not, and a
/// refused request inside a batch leaves the others as they would have been.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undeclared_method_runs_as_the_app_and_a_batch_refuses_only_the_declared_one() {
    let mut p = Plugin::start(&["recordWho"], true).await;
    let (source, target) = (p.source.clone(), p.target.clone());

    // `whoView` is not listed: the calendar sees the plugin, as it always has.
    assert_eq!(
        who_call(&p.alice, &source, "askWho", json!({ "app": target })).await,
        json!(p.as_app())
    );

    // One batch of the listed `recordWho` (no grant) and the unlisted `whoView`.
    let both = |key: &str| json!({ "app": target, "key": key });
    let answers = who_call(&p.alice, &source, "whoBoth", both("batch")).await;
    let answers: Vec<String> = serde_json::from_value(answers).unwrap();
    let refusal = answers[0].strip_prefix("error:").unwrap();
    assert_delegation_required(
        &serde_json::from_str(refusal).unwrap(),
        &target,
        "recordWho",
    );
    assert_eq!(answers[1], p.as_app());
    assert_eq!(p.stored("batch").await, Value::Null);

    // Granted, the same batch runs the call as Alice and still answers the view as the app.
    p.grant().await;
    p.until_alice_is_named().await;
    let answers = who_call(&p.alice, &source, "whoBoth", both("granted")).await;
    assert_eq!(answers, json!(["ok", p.as_app()]));
    assert_eq!(p.stored("granted").await, json!(p.as_alice()));
}

/// A message is judged by the release that sent it: one the sender's release listed stays
/// refused once an upgrade stops listing it, rather than running as the app.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_message_is_judged_by_the_release_that_sent_it() {
    let mut p = Plugin::start(&["recordWho"], true).await;
    let (source, target) = (p.source.clone(), p.target.clone());
    p.publish_plugin("1.0.1", &[]).await;
    p.warm_up().await;
    let dirs: Vec<_> = p.c.configs.iter().map(|c| c.data_dir.clone()).collect();
    for dir in &dirs {
        calimero_node::testing::pause_xcalls(dir, true);
    }
    let _r = who_call(
        &p.alice,
        &source,
        "relayWho",
        json!({ "app": target, "key": "sent" }),
    )
    .await;
    let _upgraded = p
        .alice
        .apps()
        .upgrade(
            &source,
            typed(json!({ "version": "1.0.1" })),
            Some(&mut p.pk),
        )
        .await
        .unwrap();
    for dir in &dirs {
        calimero_node::testing::pause_xcalls(dir, false);
    }
    let dead = p.dead_letters(1).await;
    let reason = dead[0]["reason"].as_str().unwrap();
    assert!(reason.starts_with(DELEGATION_REQUIRED), "{reason}");
    assert_eq!(p.stored("sent").await, Value::Null);
}

/// A plugin whose app leader does not lead root (so holding it back holds back no root write),
/// and the node that writes root meanwhile.
async fn plugin_led_apart_from_root(declared: &[&str]) -> (Plugin, usize, usize) {
    for _ in 0..12 {
        let p = Plugin::start(declared, true).await;
        let node = |i: usize| &p.c.nodes[i].as_ref().unwrap().node;
        if let Some(leader) =
            p.c.app_leader(&p.source)
                .filter(|i| !node(*i).system.status().is_leader)
        {
            let writer = (0..3).find(|i| *i != leader).unwrap();
            return (p, leader, writer);
        }
    }
    panic!("no cluster whose app leader does not lead root");
}

/// Holds root's and the plugin's tenant group's apply on `leader`, then writes root through
/// `writer`: `leader` is left behind by a write it has not applied.
async fn fall_behind(p: &mut Plugin, leader: usize, writer: usize) -> Behind {
    let node = p.c.nodes[leader].as_ref().unwrap().node.clone();
    let org = node.sys(|s| s.apps.records[&p.source].org.clone());
    let behind = Behind {
        at_leader: p.c.client(leader),
        at_writer: p.c.client(writer),
        url: node.config.public_url.clone(),
        groups: [
            calimero_node::node::SYSTEM_GROUP,
            node.sys(|s| s.tenant_groups[&org]),
        ],
    };
    let _s = behind.at_leader.sign_in(&mut p.pk).await.unwrap();
    for g in behind.groups {
        calimero_node::testing::hold_raft(&behind.url, g, true);
    }
    let _s = behind.at_writer.sign_in(&mut p.pk).await.unwrap();
    let _org = behind
        .at_writer
        .orgs()
        .create("another", None, None)
        .await
        .unwrap();
    behind
}

struct Behind {
    at_leader: Client,
    at_writer: Client,
    url: String,
    groups: [u64; 2],
}

impl Behind {
    fn catch_up(&self) {
        for g in self.groups {
            calimero_node::testing::hold_raft(&self.url, g, false);
        }
    }
}

/// A node that cannot catch up its system state neither refuses nor runs a listed method
/// without a grant: it cannot tell the grant is missing, so the call answers that it cannot
/// judge, and refuses once it has caught up. A method the release does not list needs no
/// read of the state to run as the app.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_replica_that_cannot_catch_up_does_not_judge_a_listed_method() {
    let (mut p, leader, writer) = plugin_led_apart_from_root(&["recordWho"]).await;
    let (source, target) = (p.source.clone(), p.target.clone());
    let behind = fall_behind(&mut p, leader, writer).await;
    let at_leader = &behind.at_leader;
    let args = json!({ "app": target, "key": "behind" });
    // The client retries a 503 for a long while: one attempt's wait is enough to see it refused.
    let answered = tokio::time::timeout(
        Duration::from_secs(5),
        at_leader
            .apps()
            .call(&source, "callWho", Some(args.clone()), None, None, None),
    )
    .await;
    if let Ok(Err(calimero_client::Error::Api { details, .. })) = &answered {
        assert!(
            !details.to_string().contains(DELEGATION_REQUIRED),
            "{details}"
        );
    }
    assert!(
        !matches!(answered, Ok(Ok(_))),
        "ran on a state that cannot be judged"
    );
    assert_eq!(p.stored("behind").await, Value::Null);
    behind.catch_up();
    let e = at_leader
        .apps()
        .call(&source, "callWho", Some(args), None, None, None)
        .await
        .unwrap_err();
    let calimero_client::Error::Api { details, .. } = e else {
        panic!("not an app error: {e}");
    };
    assert_delegation_required(&details["fields"], &target, "recordWho");
}

/// A message whose row records that its release does not list the method runs as the app at a
/// delivery that cannot catch up its state: the row, not the replica's copy, says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_message_recorded_as_not_listed_is_delivered_by_a_replica_that_cannot_catch_up() {
    let (mut p, leader, writer) = plugin_led_apart_from_root(&[]).await;
    let (source, target) = (p.source.clone(), p.target.clone());
    let dirs: Vec<_> = p.c.configs.iter().map(|c| c.data_dir.clone()).collect();
    for dir in &dirs {
        calimero_node::testing::pause_xcalls(dir, true);
    }
    let _r = who_call(
        &p.alice,
        &source,
        "relayWho",
        json!({ "app": target, "key": "queued" }),
    )
    .await;
    let behind = fall_behind(&mut p, leader, writer).await;
    for dir in &dirs {
        calimero_node::testing::pause_xcalls(dir, false);
    }
    assert_eq!(p.delivered("queued").await, json!(p.as_app()));
    behind.catch_up();
}

/// A visitor through a public link holds no grant: a listed method is refused them as it is a
/// member without one, and an unlisted one runs as the app.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_public_link_visitor_is_refused_a_listed_method() {
    let mut p = Plugin::start(&["recordWho"], true).await;
    let (source, target) = (p.source.clone(), p.target.clone());
    let made = p
        .alice
        .apps()
        .public_link_create(&source, Some("Link"), None, None, None, Some(&mut p.pk))
        .await
        .map(wire)
        .unwrap();
    let token = made["token"].as_str().unwrap().to_owned();
    let visitor = calimero_client::visitor::Visitor::new(&token, [7; 32]);
    let at = p.c.client(1);
    at.use_visitor(visitor).await;
    let e = at
        .apps()
        .call(
            &source,
            "visitWho",
            Some(json!({ "app": target, "key": "visited" })),
            None,
            None,
            None,
        )
        .await
        .unwrap_err();
    let calimero_client::Error::Api { details, .. } = e else {
        panic!("not an app error: {e}");
    };
    assert_delegation_required(&details["fields"], &target, "recordWho");
    assert_eq!(p.stored("visited").await, Value::Null);
}

/// Starts the `whoAction` of `source` for `target` as `alice` and waits for what it wrote under `key`.
async fn acted(alice: &Client, source: &str, target: &str, key: &str) -> Value {
    let args = json!({ "app": target, "key": key });
    let _id = alice
        .apps()
        .call(source, "startWho", Some(args), None, None, None)
        .await
        .unwrap();
    crate::harness::poll::eventually(
        crate::harness::poll::EVENTUALLY,
        "the action wrote",
        || async {
            let seen = strong_view(alice, source, "enrichment", json!({ "key": key })).await;
            if seen.is_null() {
                Err(seen)
            } else {
                Ok(seen)
            }
        },
    )
    .await
}

/// An action serves who started it: a listed method the person has not granted is refused it,
/// and granted it runs as them.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_action_calls_a_listed_method_only_with_the_starters_grant() {
    let mut p = Plugin::start(&["recordWho", "whoView"], true).await;
    let (source, target) = (p.source.clone(), p.target.clone());
    let refused = acted(&p.alice, &source, &target, "refused").await;
    assert!(
        refused.as_str().unwrap().contains(DELEGATION_REQUIRED),
        "{refused}"
    );
    p.grant().await;
    p.until_alice_is_named().await;
    assert_eq!(
        acted(&p.alice, &source, &target, "granted").await,
        json!(p.as_alice())
    );
}

/// An install whose release keeps the methods it calls as the person is refused
/// `409 FEATURE_NOT_ACTIVE` while the cluster version is below `declaredXcalls`, so no path
/// proposes it to replicas that would drop them; once the version is raised it is not refused for that.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_install_keeping_methods_is_refused_below_the_cluster_version_that_brings_them() {
    let p = Plugin::start(&["recordWho"], false).await;
    let node = p.c.nodes[0].as_ref().unwrap().node.clone();
    let install = || {
        let release = serde_json::from_value(json!({
            "version": "9.0.0", "mpk": "", "mpkSize": 0, "source": "upload",
            "services": {}, "installedBy": "alice", "installedAt": 0,
            "uses": { "cal": { "package": "com.test.d-cal", "range": "^1", "methods": ["recordWho"] } },
        }))
        .unwrap();
        calimero_node::system::SystemCmd::InstallPackage {
            package: "com.test.d-plugin".into(),
            signer_id: String::new(),
            release,
        }
    };
    let e = node.sys_write(&install()).await.unwrap_err();
    assert_eq!(
        (e.status, e.code.as_str()),
        (409, "FEATURE_NOT_ACTIVE"),
        "{e}"
    );
    for c in &p.c.configs {
        calimero_node::testing::advertise_cluster_version(&c.public_url, None);
    }
    crate::harness::poll::eventually(
        crate::harness::poll::EVENTUALLY,
        "the cluster version brings the feature",
        || async {
            match node.sys_write(&install()).await {
                Err(e) if e.code == "FEATURE_NOT_ACTIVE" => Err(e.to_string()),
                _ => Ok(()),
            }
        },
    )
    .await;
}

/// A grant taken back through another node stops a message whose delivery starts on a leader
/// that has not applied the revocation yet: the grant is read after the wait for a fresh state,
/// not before it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_grant_revoked_while_the_leader_lags_stops_the_message_it_delivers() {
    let (mut p, leader, writer) = plugin_led_apart_from_root(&["recordWho"]).await;
    let (source, target) = (p.source.clone(), p.target.clone());
    p.warm_up().await;
    p.grant().await;
    p.until_alice_is_named().await;
    let dirs: Vec<_> = p.c.configs.iter().map(|c| c.data_dir.clone()).collect();
    for dir in &dirs {
        calimero_node::testing::pause_xcalls(dir, true);
    }
    let _r = who_call(
        &p.alice,
        &source,
        "relayWho",
        json!({ "app": target, "key": "stale" }),
    )
    .await;
    let behind = fall_behind(&mut p, leader, writer).await;
    let _ok = behind
        .at_writer
        .apps()
        .undelegate(&source, &target)
        .await
        .unwrap();
    for dir in &dirs {
        calimero_node::testing::pause_xcalls(dir, false);
    }
    tokio::time::sleep(Duration::from_millis(1300)).await;
    behind.catch_up();
    let dead = p.dead_letters(1).await;
    let reason = dead[0]["reason"].as_str().unwrap();
    assert!(reason.starts_with(DELEGATION_REQUIRED), "{reason}");
    assert_eq!(p.stored("stale").await, Value::Null);
}

/// A grant follows the release that runs: once an upgrade stops listing a method, a call of it
/// runs as the app whatever the person granted before.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_grant_does_not_outlive_the_method_the_release_lists() {
    let mut p = Plugin::start(&["recordWho"], true).await;
    let (source, target) = (p.source.clone(), p.target.clone());
    p.publish_plugin("1.0.1", &[]).await;
    p.grant().await;
    p.until_alice_is_named().await;
    let _upgraded = p
        .alice
        .apps()
        .upgrade(
            &source,
            typed(json!({ "version": "1.0.1" })),
            Some(&mut p.pk),
        )
        .await
        .unwrap();
    let _r = who_call(
        &p.alice,
        &source,
        "callWho",
        json!({ "app": target, "key": "after" }),
    )
    .await;
    assert_eq!(p.stored("after").await, json!(p.as_app()));
}

/// A release recorded before its methods were kept is judged by its manifest once the
/// cluster version brings the feature: the declared method is refused, the undeclared one
/// runs as the app. Below it nothing is refused, whichever node leads the source app.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_release_that_kept_no_methods_is_judged_by_its_manifest_once_the_feature_is_on() {
    let p = Plugin::start(&["recordWho"], false).await;
    let target = p.target.clone();
    let below = who_call(
        &p.alice,
        &p.source,
        "callWho",
        json!({ "app": target, "key": "below" }),
    )
    .await;
    let _ = below;
    assert_eq!(p.stored("below").await, json!(p.as_app()));
    for c in &p.c.configs {
        calimero_node::testing::advertise_cluster_version(&c.public_url, None);
    }
    let node = p.c.nodes[0].as_ref().unwrap().node.clone();
    crate::harness::poll::eventually(
        crate::harness::poll::EVENTUALLY,
        "the cluster version brings the feature",
        || async {
            let logged = node.sys(|s| s.cluster_version.clone());
            match logged.as_deref() {
                Some(v) if compare_versions(v, "1.0.2").is_ge() => Ok(()),
                _ => Err(logged),
            }
        },
    )
    .await;
    let called = p
        .refused("callWho", json!({ "app": target, "key": "sync" }))
        .await;
    assert_delegation_required(&called, &target, "recordWho");
    assert_eq!(
        who_call(&p.alice, &p.source, "askWho", json!({ "app": target })).await,
        json!(p.as_app())
    );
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
/// The node times the run itself, so a slow commit or answer on a loaded machine is not taken
/// for it.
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
    let node = &c.nodes[0].as_ref().unwrap().node;
    let before = node.call_runs().len();
    // Sent once, raw: `apps().call` sends a call again while the node answers `503`.
    let answer = alice
        .transport()
        .json(
            Request::new(Method::POST, format!("apps/{source}/intents")).json(json!({
                "method": "bumpBoth",
                "args": { "a": target, "b": target, "key": "k", "spins": 1_000_000 },
            })),
        )
        .await;
    let runs = node.call_runs().split_off(before);
    let e = answer.unwrap_err();
    assert_eq!(e.code(), Some("TIMEOUT"), "{e}");
    let [took] = runs[..] else {
        panic!("the caller ran once, not {runs:?}");
    };
    eprintln!("a {WALL:?} run waiting on two {WALL:?} calls in turn ran for {took:?}");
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

    // Checks in flight together, one from each of several apps, so the only runs built ahead
    // of the log are the service's. A request sent twice would find its token spent.
    let mut callers = vec![forms];
    for _ in 0..3 {
        let app = typed(json!({ "name": "forms", "bundle": &kv_bundle }));
        callers.push(alice.apps().create(app).await.unwrap().app_id);
    }
    let cut_ahead = || -> u64 {
        let nodes = c.nodes.iter().flatten();
        nodes.map(|n| n.node.attempts()[3]).sum()
    };
    let before = cut_ahead();
    for round in 0..60 {
        // Else the runs a cut sends straight off double, and few rounds attempt any.
        for n in c.nodes.iter().flatten() {
            n.node.forget_cuts();
        }
        let checks = callers.iter().enumerate().map(|(i, app)| {
            let args = human("v", &format!("tok-{round}-{i}"));
            alice
                .apps()
                .call(app, "setHumanTurnstile", Some(args), None, None, None)
        });
        for passed in futures_util::future::join_all(checks).await {
            let _r = passed.unwrap();
        }
        if cut_ahead() > before {
            break;
        }
    }
    assert!(cut_ahead() > before, "no attempt ahead was cut");
}
