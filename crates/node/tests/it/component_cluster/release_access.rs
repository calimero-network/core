//! Releases an actor may not use, answered as missing ones, and offers that no
//! longer serve.

use super::*;
use crate::common::{run_apps, run_error};

/// A first approval names only a release its approver may use: Bob, removed from Acme,
/// keeps an instance of Acme's private 0.1.0 under a policy asking for a second approver;
/// Acme's later private 0.2.0 (sending data to a partner) answers his approval, of the app
/// or of its unit, exactly as a version that does not exist, before his passkey, so he
/// learns neither the release nor its destinations.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_first_approval_answers_a_release_its_approver_may_not_use_as_a_missing_one() {
    let key = ed25519_dalek::SigningKey::from_bytes(&[93; 32]);
    let c = Cluster::start(3).await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let (bob, mut b) = signed_up(&c, 1, "bob").await;
    let acme = new_org(&alice, "Acme").await;
    let bobco = new_org(&bob, "Bobco").await;
    join_org(&alice, &mut a, &bob, &acme, "member").await;
    let notes = "com.acme.approvednotes";
    let release = |version: &str, tag: &str, outbound: &[&str]| {
        mpk_using(
            notes,
            version,
            &variant(&kv_wasm(), tag),
            &key,
            outbound,
            Value::Null,
        )
    };
    let _ = alice
        .packages()
        .upload(release("0.1.0", "n1", &[]), Some(&acme))
        .await
        .unwrap();
    let made = bob
        .apps()
        .create(typed(
            json!({ "name": "n", "package": notes, "version": "0.1.0", "org": bobco }),
        ))
        .await
        .map(wire)
        .unwrap();
    let app = made["appId"].as_str().unwrap().to_owned();
    let policy = json!({ "autoApply": "never", "holdHours": 24, "secondApprover": true });
    let _ = bob
        .apps()
        .policy_set(&app, Some(Some(typed(policy))), Some(&mut b))
        .await
        .unwrap();
    let bob_id = account_id(&bob).await;
    let _ = alice
        .orgs()
        .remove_member(&acme, &bob_id, Some(&mut a))
        .await
        .unwrap();
    let partner = "https://secret-partner.acme.example/";
    let _ = alice
        .packages()
        .upload(release("0.2.0", "n2", &[partner]), Some(&acme))
        .await
        .unwrap();
    all_applied(&c).await;

    for unit in [None, Some(true)] {
        let approve =
            |version: &'static str| bob.apps().approve_upgrade(&app, version, None, unit, None);
        let missing = approve("0.9.0").await.unwrap_err();
        let private = approve("0.2.0").await.unwrap_err();
        assert_eq!(missing.code(), Some("NOT_INSTALLED"), "{missing}");
        assert_eq!(
            missing.to_string(),
            private.to_string().replace("0.2.0", "0.9.0")
        );
        let signed = bob
            .apps()
            .approve_upgrade(&app, "0.2.0", None, unit, Some(&mut b))
            .await
            .unwrap_err();
        assert_eq!(
            signed.to_string(),
            private.to_string(),
            "before the passkey"
        );
        assert!(!signed.to_string().contains("partner"), "{signed}");
    }
}

/// A unit's upgrade reads nothing of a release its owner may not use: Bob, removed from
/// Acme, keeps a unit of Acme's private 0.1.0; Acme's later private 0.2.0, whose `uses`
/// names a member from another private package, answers his unit upgrade exactly as a
/// version that does not exist, naming none of its members.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_unit_upgrade_answers_a_release_its_owner_may_not_use_as_a_missing_one() {
    let key = ed25519_dalek::SigningKey::from_bytes(&[91; 32]);
    let c = Cluster::start(3).await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let (bob, mut b) = signed_up(&c, 1, "bob").await;
    let acme = new_org(&alice, "Acme").await;
    let bobco = new_org(&bob, "Bobco").await;
    join_org(&alice, &mut a, &bob, &acme, "member").await;
    let kv = "com.acme.unitkv";
    let notes = "com.acme.unitnotes";
    let up = |p: &'static str, v: &'static str, tag: &'static str, uses: Value| {
        mpk_using(p, v, &variant(&kv_wasm(), tag), &key, &[], uses)
    };
    let _ = alice
        .packages()
        .upload(up(kv, "0.1.0", "k1", Value::Null), Some(&acme))
        .await
        .unwrap();
    let _ = alice
        .packages()
        .upload(
            up(
                notes,
                "0.1.0",
                "n1",
                json!({ "kv": { "package": kv, "range": "^0.1" } }),
            ),
            Some(&acme),
        )
        .await
        .unwrap();
    let made = bob
        .apps()
        .create(typed(
            json!({ "name": "n", "package": notes, "version": "0.1.0", "org": bobco }),
        ))
        .await
        .map(wire)
        .unwrap();
    let app = made["appId"].as_str().unwrap().to_owned();
    let bob_id = account_id(&bob).await;
    let _ = alice
        .orgs()
        .remove_member(&acme, &bob_id, Some(&mut a))
        .await
        .unwrap();
    let secret = json!({
        "secretmember": { "package": "com.acme.topsecret", "range": "^3", "version": "3.1.4" },
    });
    let _ = alice
        .packages()
        .upload(up(notes, "0.2.0", "n2", secret), Some(&acme))
        .await
        .unwrap();
    all_applied(&c).await;

    let missing = bob
        .apps()
        .upgrade_unit(&app, "0.9.0", None)
        .await
        .unwrap_err();
    let private = bob
        .apps()
        .upgrade_unit(&app, "0.2.0", None)
        .await
        .unwrap_err();
    assert_eq!(
        missing.to_string(),
        private.to_string().replace("0.2.0", "0.9.0")
    );
    assert!(!private.to_string().contains("topsecret"), "{private}");
    let signed = bob
        .apps()
        .upgrade_unit(&app, "0.2.0", Some(&mut b))
        .await
        .unwrap_err();
    assert_eq!(
        signed.to_string(),
        private.to_string(),
        "before the passkey"
    );
}

/// An organization run moves no app to a release its starter may not use: Bob, removed from
/// Acme, runs Bobco's instances of Acme's private N to 0.2.0, and his app is noted failed
/// exactly as for a version that does not exist.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_org_run_answers_a_release_its_starter_may_not_use_as_a_missing_one() {
    let key = ed25519_dalek::SigningKey::from_bytes(&[97; 32]);
    let c = Cluster::start(3).await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let (bob, mut b) = signed_up(&c, 1, "bob").await;
    let acme = new_org(&alice, "Acme").await;
    let bobco = new_org(&bob, "Bobco").await;
    join_org(&alice, &mut a, &bob, &acme, "member").await;
    let notes = "com.acme.runnotes";
    for v in ["0.1.0", "0.2.0"] {
        let _ = alice
            .packages()
            .upload(
                mpk_using(notes, v, &variant(&kv_wasm(), v), &key, &[], Value::Null),
                Some(&acme),
            )
            .await
            .unwrap();
    }
    let app = bob
        .apps()
        .create(typed(
            json!({ "name": "n", "package": notes, "version": "0.1.0", "org": bobco }),
        ))
        .await
        .map(wire)
        .unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();
    let bob_id = account_id(&bob).await;
    let _ = alice
        .orgs()
        .remove_member(&acme, &bob_id, Some(&mut a))
        .await
        .unwrap();
    all_applied(&c).await;

    let mut runs = Vec::new();
    for version in ["0.2.0", "0.9.0"] {
        let run = bob
            .orgs()
            .upgrade(
                &bobco,
                typed(json!({ "package": notes, "version": version })),
                Some(&mut b),
            )
            .await
            .map(wire)
            .unwrap();
        runs.push(finished_run(&bob, &bobco, run["runId"].as_str().unwrap()).await);
    }
    let (private, missing) = (&runs[0], &runs[1]);
    assert!(
        run_apps(private, "failed").contains(&json!(app)),
        "{private}"
    );
    assert_eq!(
        run_error(private, &app)
            .to_string()
            .replace("0.2.0", "0.9.0"),
        run_error(missing, &app).to_string()
    );
    let r = bob.apps().get(&app).await.map(wire).unwrap();
    assert_eq!(r["release"]["version"], json!("0.1.0"), "{r}");
}

/// `who`'s upgrade run `run` of `org`, once it finished.
async fn finished_run(who: &Client, org: &str, run: &str) -> Value {
    crate::harness::poll::eventually(
        Duration::from_secs(20),
        &format!("run {run} finished"),
        || async {
            let r = who
                .orgs()
                .upgrade_status(org, run, None, None)
                .await
                .map(wire)
                .unwrap();
            if r["finished"] == json!(true) {
                Ok(r)
            } else {
                Err(r)
            }
        },
    )
    .await
}

/// An offer that no longer serves: Mal, a member of Acme, offers Acme's private V 0.1.0 and
/// the unit N 0.1.0 in his own deployment, Bob creates an instance of each, Mal moves both
/// offers to 0.2.0, and Alice removes Mal from Acme. Bob, his passkey, his organization, V's
/// instance and N's.
async fn stale_offers(c: &Cluster) -> (Client, SoftAuthenticator, String, String, String) {
    let key = ed25519_dalek::SigningKey::from_bytes(&[92; 32]);
    let (alice, mut a) = signed_up(c, 0, "alice").await;
    let (mal, mut m) = signed_up(c, 1, "mal").await;
    let (bob, b) = signed_up(c, 2, "bob").await;
    let acme = new_org(&alice, "Acme").await;
    let bobco = new_org(&bob, "Bobco").await;
    let _malco = new_org(&mal, "Malco").await;
    join_org(&alice, &mut a, &mal, &acme, "member").await;
    let vault = "com.acme.stalevault";
    let kv = "com.acme.stalekv";
    let notes = "com.acme.stalenotes";
    let unit = json!({ "kv": { "package": kv, "range": "^0.1" } });
    for (p, v, uses) in [
        (vault, "0.1.0", Value::Null),
        (vault, "0.2.0", Value::Null),
        (kv, "0.1.0", Value::Null),
        (kv, "0.1.1", Value::Null),
        (notes, "0.1.0", unit.clone()),
        (notes, "0.2.0", unit.clone()),
    ] {
        let tag = format!("{p}{v}");
        let _ = alice
            .packages()
            .upload(
                mpk_using(p, v, &variant(&kv_wasm(), &tag), &key, &[], uses),
                Some(&acme),
            )
            .await
            .unwrap();
    }
    let d = own_deployment(&mal, &mut m).await;
    for (name, p) in [("vault", vault), ("notes", notes)] {
        let _ = mal
            .deployments()
            .offer(&d, name, p, "0.1.0", Some(&mut m))
            .await
            .unwrap();
    }
    let single = from_offer(&bob, &d, vault).await.unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();
    let instance = from_offer(&bob, &d, notes).await.unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();
    for (name, p) in [("vault", vault), ("notes", notes)] {
        let _ = mal
            .deployments()
            .offer(&d, name, p, "0.2.0", Some(&mut m))
            .await
            .unwrap();
    }
    let mal_id = account_id(&mal).await;
    let _ = alice
        .orgs()
        .remove_member(&acme, &mal_id, Some(&mut a))
        .await
        .unwrap();
    all_applied(c).await;
    (bob, b, bobco, single, instance)
}

/// An offer that no longer serves moves no instance: neither Bob's organization run nor his
/// unit's upgrade takes an instance to 0.2.0, which his unit is answered as a version his
/// deployment does not offer.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_offer_that_no_longer_serves_moves_no_instance() {
    let c = Cluster::start(3).await;
    let (bob, mut b, bobco, single, instance) = stale_offers(&c).await;
    let vault = "com.acme.stalevault";
    let e = bob
        .apps()
        .upgrade(&single, typed(json!({ "version": "0.2.0" })), Some(&mut b))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("OUTSIDE_DEPLOYMENT"), "{e}");
    let run = bob
        .orgs()
        .upgrade(
            &bobco,
            typed(json!({ "package": vault, "version": "0.2.0" })),
            Some(&mut b),
        )
        .await
        .map(wire)
        .unwrap();
    let run = finished_run(&bob, &bobco, run["runId"].as_str().unwrap()).await;
    assert!(run_apps(&run, "failed").contains(&json!(single)), "{run}");
    let stale = bob
        .apps()
        .upgrade_unit(&instance, "0.2.0", Some(&mut b))
        .await
        .unwrap_err();
    let missing = bob
        .apps()
        .upgrade_unit(&instance, "0.9.0", Some(&mut b))
        .await
        .unwrap_err();
    assert_eq!(stale.code(), Some("OUTSIDE_DEPLOYMENT"), "{stale}");
    assert_eq!(stale.to_string(), missing.to_string());
    for app in [&single, &instance] {
        let r = bob.apps().get(app).await.map(wire).unwrap();
        assert_eq!(r["release"]["version"], json!("0.1.0"), "{r}");
    }
}

/// An offer that no longer serves is no available update: Bob's instance and his unit show
/// none, and his organization's updates list neither, as when nothing newer is offered.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_offer_that_no_longer_serves_is_no_available_update() {
    let c = Cluster::start(3).await;
    let (bob, _b, bobco, single, instance) = stale_offers(&c).await;
    for app in [&single, &instance] {
        let u = bob.apps().update(app).await.map(wire).unwrap();
        assert_eq!(u["available"], Value::Null, "{u}");
    }
    let org = bob
        .orgs()
        .updates(&bobco, None, None)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(org["items"], json!([]), "{org}");
}

/// Where the operator upgrades apps, its organization run follows only an offer that still
/// serves: Bob's instance from Mal's deployment of Acme's private V stays at 0.1.0 once
/// Mal, who moved the offer to 0.2.0, is no longer in Acme.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_operators_run_follows_no_offer_that_no_longer_serves() {
    use calimero_node::system::{Authority, Governance};
    let key = ed25519_dalek::SigningKey::from_bytes(&[94; 32]);
    let c = Cluster::start_with(3, |cfg| {
        cfg.governance = Governance {
            app_upgrades: Authority::Operator,
            ..Governance::default()
        };
    })
    .await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let (mal, mut m) = signed_up(&c, 1, "mal").await;
    let (bob, _b) = signed_up(&c, 2, "bob").await;
    let acme = new_org(&alice, "Acme").await;
    let bobco = new_org(&bob, "Bobco").await;
    let _malco = new_org(&mal, "Malco").await;
    join_org(&alice, &mut a, &mal, &acme, "member").await;
    let vault = "com.acme.opsvault";
    for v in ["0.1.0", "0.2.0"] {
        let _ = alice
            .packages()
            .upload(
                mpk_using(vault, v, &variant(&kv_wasm(), v), &key, &[], Value::Null),
                Some(&acme),
            )
            .await
            .unwrap();
    }
    let d = own_deployment(&mal, &mut m).await;
    let _ = mal
        .deployments()
        .offer(&d, "vault", vault, "0.1.0", Some(&mut m))
        .await
        .unwrap();
    let app = from_offer(&bob, &d, vault).await.unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();
    let _ = mal
        .deployments()
        .offer(&d, "vault", vault, "0.2.0", Some(&mut m))
        .await
        .unwrap();
    let mal_id = account_id(&mal).await;
    let _ = alice
        .orgs()
        .remove_member(&acme, &mal_id, Some(&mut a))
        .await
        .unwrap();
    all_applied(&c).await;

    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let run = common::ops_signed(
        &ops,
        &format!("ops/orgs/{bobco}/upgrade"),
        json!({ "package": vault, "version": "0.2.0" }),
    )
    .await
    .unwrap();
    let run = finished_run(&bob, &bobco, run["runId"].as_str().unwrap()).await;
    assert!(run_apps(&run, "failed").contains(&json!(app)), "{run}");
    let r = bob.apps().get(&app).await.map(wire).unwrap();
    assert_eq!(r["release"]["version"], json!("0.1.0"), "{r}");
}
