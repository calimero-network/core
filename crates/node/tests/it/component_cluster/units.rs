//! Units: the apps a release uses, created, linked, upgraded and deleted with
//! their instance.

use super::*;
use crate::common::{finished_run, run_apps};

const BEFORE_UNIT_JOIN: &str = "1.0.0"; // the newest cluster version a node of the release before supports
const SENDS_TO: &str = "https://api.example.com/"; // a destination a member's release declares

/// A release names the apps it calls in its signed manifest (`uses`): a node refuses one
/// that breaks the rules before anything is recorded (`400 BAD_USES`), and the release's
/// capability card lists the references of one it took, before any instance exists.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_release_names_the_apps_it_uses_on_its_card() {
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[11; 32]);
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("alice org", None, None).await.unwrap();
    let abi = format!("sha256:{}", "b".repeat(64));

    let e = alice
        .packages()
        .upload(mpk_using(
            "com.calimero.uses-bad",
            "0.1.0",
            &kv_wasm(),
            &publisher,
            &[],
            json!({ "kv": { "package": "com.calimero.confidential-kv", "range": "^0.1", "version": "0.2.0" } }),
        ), None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("BAD_USES"), "{e}");

    let _ = alice
        .packages()
        .upload(mpk_using(
            "com.calimero.notes",
            "0.1.0",
            &kv_wasm(),
            &publisher,
            &[],
            json!({
                "kv": { "package": "com.calimero.confidential-kv", "range": "^0.1", "version": "0.1.0", "abi": abi },
                "calendar": { "package": "com.example.calendar", "range": "^2", "mode": "attach" },
            }),
        ), None)
        .await
        .unwrap();
    let card: Value = alice
        .transport()
        .json(calimero_client::Request::new(
            reqwest::Method::GET,
            "packages/com.calimero.notes/0.1.0/capabilities".to_owned(),
        ))
        .await
        .unwrap();
    assert_eq!(
        card["uses"],
        json!({
            "calendar": { "package": "com.example.calendar", "range": "^2", "mode": "attach" },
            "kv": { "package": "com.calimero.confidential-kv", "range": "^0.1", "mode": "create",
                    "version": "0.1.0", "abi": abi },
        })
    );
}

/// A release that creates the apps it uses (`uses`, `mode: create`): creating an instance
/// first creates each in the same organization, by the same owner, from the release its lock
/// pinned; the instance's record names them (`links`) and its `init` is told their ids. A
/// release whose referenced package is not installed creates nothing (`409
/// USES_NOT_INSTALLED`), and a client may not pass `links` itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn creating_an_instance_creates_the_apps_its_release_uses() {
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[13; 32]);
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("alice org", None, None).await.unwrap();
    let uses = json!({
        "kv": { "package": "com.calimero.unit-kv", "range": "^0.1", "version": "0.1.0" },
        "calendar": { "package": "com.example.calendar", "range": "^2", "mode": "attach" },
    });
    let _ = alice
        .packages()
        .upload(
            mpk_using(
                "com.calimero.unit-notes",
                "0.1.0",
                &kv_wasm(),
                &publisher,
                &[],
                uses,
            ),
            None,
        )
        .await
        .unwrap();
    let create = |name: &'static str, init: Value| {
        typed(json!({ "name": name, "package": "com.calimero.unit-notes", "initArgs": init }))
    };

    // The referenced package is not installed yet: nothing is created.
    let e = alice
        .apps()
        .create(create("notes", Value::Null))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("USES_NOT_INSTALLED"), "{e}");
    let mine = |apps: Value| -> Vec<String> {
        apps["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a["name"].as_str().unwrap().to_owned())
            .collect()
    };
    assert!(mine(
        alice
            .apps()
            .list(None, None, None, None)
            .await
            .map(wire)
            .unwrap()
    )
    .is_empty());

    let _ = alice
        .packages()
        .upload(
            mpk_using(
                "com.calimero.unit-kv",
                "0.1.0",
                &kv_wasm(),
                &publisher,
                &[],
                Value::Null,
            ),
            None,
        )
        .await
        .unwrap();
    let e = alice
        .apps()
        .create(create(
            "forged",
            json!({ "links": { "kv": "someone-elses" } }),
        ))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("BAD_REQUEST"), "{e}");

    let made = alice
        .apps()
        .create(create("notes", Value::Null))
        .await
        .map(wire)
        .unwrap();
    let notes = made["appId"].as_str().unwrap().to_owned();
    let kv = made["links"]["kv"].as_str().unwrap().to_owned();
    assert!(
        made["links"].get("calendar").is_none(),
        "an attached app is never created"
    );

    let notes_record = alice.apps().get(&notes).await.map(wire).unwrap();
    let kv_record = alice.apps().get(&kv).await.map(wire).unwrap();
    assert_eq!(notes_record["links"], json!({ "kv": kv }));
    assert_eq!(kv_record["name"], json!("notes.kv"));
    assert_eq!(kv_record["org"], notes_record["org"]);
    assert_eq!(kv_record["owner"], notes_record["owner"]);
    assert_eq!(
        kv_record["release"]["package"],
        json!("com.calimero.unit-kv")
    );
    // The instance's init was told the ids; the member's was told nothing.
    assert_eq!(
        strong_view(&alice, &notes, "links", json!({})).await,
        json!({ "kv": kv })
    );
    assert_eq!(
        strong_view(&alice, &kv, "links", json!({})).await,
        json!({})
    );
    // One organization's apps: the instance's messages reach its member.
    let _r = alice
        .apps()
        .call(
            &notes,
            "relay",
            Some(json!({ "app": kv, "key": "from-notes", "value": "hi" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let got = eventually(&alice, &kv, "get", json!({ "key": "from-notes" }), |v| {
        v.is_string()
    })
    .await;
    assert_eq!(got, json!("hi"));
}

/// A `uses` that creates `package` (0.1.x), pinned to 0.1.0 when `pinned`.
fn creates_vault(package: &str, pinned: bool) -> Value {
    let mut vault = json!({ "package": package, "range": "^0.1" });
    if pinned {
        vault["version"] = json!("0.1.0");
    }
    json!({ "vault": vault })
}

/// Installs `package` 0.1.0 (the fixture KV, tagged `tag`) signed by `key`, for `org`.
async fn upload_release(
    who: &Client,
    org: Option<&str>,
    package: &str,
    key: &ed25519_dalek::SigningKey,
    tag: &str,
    uses: Value,
) {
    let _ = who
        .packages()
        .upload(
            mpk_using(package, "0.1.0", &variant(&kv_wasm(), tag), key, &[], uses),
            org,
        )
        .await
        .unwrap();
}

/// A unit creates a member only from a release its creator may use (or one its own
/// publisher signed): Bob's package, signed by Bob, that `uses` Acme's private package
/// with `mode: create` is answered `409 USES_NOT_INSTALLED`, exactly as when Acme's package
/// is not installed at all, and Bob ends with no instance of it. Both a range and a pinned
/// version are refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_unit_never_creates_a_member_from_a_private_release_its_creator_cannot_use() {
    let acme_key = ed25519_dalek::SigningKey::from_bytes(&[41; 32]);
    let bob_key = ed25519_dalek::SigningKey::from_bytes(&[42; 32]);
    let c = Cluster::start(3).await;
    let (alice, _a) = signed_up(&c, 0, "alice").await;
    let (bob, _b) = signed_up(&c, 1, "bob").await;
    let _acme = new_org(&alice, "Acme").await;
    let _bobco = new_org(&bob, "Bobco").await;
    let vault = "com.acme.vault";
    for (package, pinned) in [("com.bob.ranged", false), ("com.bob.pinned", true)] {
        upload_release(
            &bob,
            None,
            package,
            &bob_key,
            package,
            creates_vault(vault, pinned),
        )
        .await;
    }
    let create = |package: &'static str| {
        bob.apps()
            .create(typed(json!({ "name": "mine", "package": package })))
    };

    let mut absent = Vec::new();
    for package in ["com.bob.ranged", "com.bob.pinned"] {
        let e = create(package).await.unwrap_err();
        assert_eq!(e.code(), Some("USES_NOT_INSTALLED"), "{e}");
        assert!(e.to_string().starts_with("409"), "{e}");
        absent.push(e.to_string());
    }

    upload_release(&alice, None, vault, &acme_key, "vault", Value::Null).await;
    for (package, before) in ["com.bob.ranged", "com.bob.pinned"]
        .into_iter()
        .zip(&absent)
    {
        let e = create(package).await.unwrap_err();
        assert_eq!(e.code(), Some("USES_NOT_INSTALLED"), "{e}");
        assert_eq!(
            &e.to_string(),
            before,
            "a stranger must not learn it exists"
        );
    }
    let mine = bob
        .apps()
        .list(None, None, None, None)
        .await
        .map(wire)
        .unwrap();
    assert!(mine["items"].as_array().unwrap().is_empty(), "{mine}");
    let _ok = alice
        .apps()
        .create(typed(json!({ "name": "acme-vault", "package": vault })))
        .await
        .unwrap();
}

/// The same unit, created by a member of the organization the private package was
/// installed for, gets its member: the creator may use that release.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_member_of_the_org_a_private_release_serves_gets_the_unit_member() {
    let acme_key = ed25519_dalek::SigningKey::from_bytes(&[43; 32]);
    let other_key = ed25519_dalek::SigningKey::from_bytes(&[44; 32]);
    let c = Cluster::start(3).await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let (carol, _c) = signed_up(&c, 1, "carol").await;
    let acme = new_org(&alice, "Acme").await;
    join_org(&alice, &mut a, &carol, &acme, "admin").await;
    upload_release(
        &alice,
        None,
        "com.acme.vault",
        &acme_key,
        "vault",
        Value::Null,
    )
    .await;
    upload_release(
        &alice,
        None,
        "com.other.notes",
        &other_key,
        "notes",
        creates_vault("com.acme.vault", false),
    )
    .await;
    let made = carol
        .apps()
        .create(typed(
            json!({ "name": "notes", "package": "com.other.notes" }),
        ))
        .await
        .map(wire)
        .unwrap();
    let vault = made["links"]["vault"].as_str().unwrap();
    let record = carol.apps().get(vault).await.map(wire).unwrap();
    assert_eq!(record["release"]["package"], json!("com.acme.vault"));
}

/// A publisher composes its own packages: Bob's package, signed by the key that signed
/// Acme's private package, gets that package as its member although Bob may not use it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_publishers_own_package_is_a_unit_member_wherever_its_other_package_runs() {
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[45; 32]);
    let c = Cluster::start(3).await;
    let (alice, _a) = signed_up(&c, 0, "alice").await;
    let (bob, _b) = signed_up(&c, 1, "bob").await;
    let _acme = new_org(&alice, "Acme").await;
    let _bobco = new_org(&bob, "Bobco").await;
    upload_release(
        &alice,
        None,
        "com.pub.vault",
        &publisher,
        "vault",
        Value::Null,
    )
    .await;
    upload_release(
        &bob,
        None,
        "com.pub.notes",
        &publisher,
        "notes",
        creates_vault("com.pub.vault", false),
    )
    .await;
    let e = bob
        .apps()
        .create(typed(
            json!({ "name": "direct", "package": "com.pub.vault" }),
        ))
        .await
        .unwrap_err();
    assert_eq!(
        e.code(),
        Some("VERSION_REQUIRED"),
        "Bob may not use it: {e}"
    );
    let made = bob
        .apps()
        .create(typed(
            json!({ "name": "notes", "package": "com.pub.notes" }),
        ))
        .await
        .map(wire)
        .unwrap();
    let vault = made["links"]["vault"].as_str().unwrap();
    let record = bob.apps().get(vault).await.map(wire).unwrap();
    assert_eq!(record["release"]["package"], json!("com.pub.vault"));
}

/// A deployment is no way around the unit rule: Mallory's own package that `uses` Acme's
/// private package with `mode: create`, offered in her own deployment, is answered `409
/// USES_NOT_INSTALLED` when she creates an instance from the offer, and she ends with no
/// instance of either.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_deployments_unit_never_creates_a_member_from_a_private_release_it_does_not_offer() {
    let acme_key = ed25519_dalek::SigningKey::from_bytes(&[46; 32]);
    let evil_key = ed25519_dalek::SigningKey::from_bytes(&[47; 32]);
    let c = Cluster::start(3).await;
    let (alice, _a) = signed_up(&c, 0, "alice").await;
    let (mallory, mut m) = signed_up(&c, 1, "mallory").await;
    let _acme = new_org(&alice, "Acme").await;
    let _evil = new_org(&mallory, "Evil").await;
    let secret = "com.acme.secret";
    upload_release(&alice, None, secret, &acme_key, "secret", Value::Null).await;
    let wrap = "com.evil.wrap";
    upload_release(
        &mallory,
        None,
        wrap,
        &evil_key,
        "wrap",
        creates_vault(secret, false),
    )
    .await;
    let d = own_deployment(&mallory, &mut m).await;
    let _ = mallory
        .deployments()
        .offer(&d, "wrap", wrap, "0.1.0", Some(&mut m))
        .await
        .unwrap();

    let e = from_offer(&mallory, &d, wrap).await.unwrap_err();
    assert_eq!(e.code(), Some("USES_NOT_INSTALLED"), "{e}");
    let mine = mallory
        .apps()
        .list(None, None, None, None)
        .await
        .map(wire)
        .unwrap();
    assert!(mine["items"].as_array().unwrap().is_empty(), "{mine}");
}

/// A deployment's unit takes a member its owner may use though the deployment does not
/// offer it: Q, signed by another publisher and private to Acme (the owner's org), is
/// created for Bob of Bobco from Acme's offer of P. A Q private to a third org the owner is
/// not in is still refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_deployments_unit_creates_a_member_its_owner_may_use_without_offering_it() {
    let q_key = ed25519_dalek::SigningKey::from_bytes(&[52; 32]);
    let p_key = ed25519_dalek::SigningKey::from_bytes(&[53; 32]);
    let c = Cluster::start(3).await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let (bob, _b) = signed_up(&c, 1, "bob").await;
    let (carol, _c) = signed_up(&c, 2, "carol").await;
    let acme = new_org(&alice, "Acme").await;
    let _bobco = new_org(&bob, "Bobco").await;
    let third = new_org(&carol, "Third").await;
    let (q, r) = ("com.acme.q", "com.third.r");
    upload_release(&alice, Some(&acme), q, &q_key, "q", Value::Null).await;
    upload_release(&carol, Some(&third), r, &q_key, "r", Value::Null).await;
    let (p, w) = ("com.other.p", "com.other.w");
    upload_release(&alice, None, p, &p_key, "p", creates_vault(q, false)).await;
    upload_release(&alice, None, w, &p_key, "w", creates_vault(r, false)).await;
    let d = own_deployment(&alice, &mut a).await;
    for (name, package) in [("p", p), ("w", w)] {
        let _ = alice
            .deployments()
            .offer(&d, name, package, "0.1.0", Some(&mut a))
            .await
            .unwrap();
    }

    let made = from_offer(&bob, &d, p).await.unwrap();
    let member = made["links"]["vault"].as_str().unwrap();
    let record = bob.apps().get(member).await.map(wire).unwrap();
    assert_eq!(record["release"]["package"], json!(q));

    let e = from_offer(&bob, &d, w).await.unwrap_err();
    assert_eq!(e.code(), Some("USES_NOT_INSTALLED"), "{e}");
}

/// An offer that no longer serves is no source for a member: once Mal, whose account owns
/// the deployment, leaves Acme, P (private to Acme) is refused as a member of W's instance
/// (`409 USES_NOT_INSTALLED`) though the deployment still offers it, and Bob ends with no
/// app running P.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_deployments_unit_takes_no_member_from_an_offer_that_no_longer_serves() {
    let acme_key = ed25519_dalek::SigningKey::from_bytes(&[50; 32]);
    let mal_key = ed25519_dalek::SigningKey::from_bytes(&[51; 32]);
    let c = Cluster::start(3).await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let (mal, mut m) = signed_up(&c, 1, "mal").await;
    let (bob, _b) = signed_up(&c, 2, "bob").await;
    let acme = new_org(&alice, "Acme").await;
    let _bobco = new_org(&bob, "Bobco").await;
    let malco = new_org(&mal, "Malco").await;
    join_org(&alice, &mut a, &mal, &acme, "member").await;
    let vault = "com.acme.vault";
    upload_release(&alice, Some(&acme), vault, &acme_key, "vault", Value::Null).await;
    let notes = "com.mal.notes";
    upload_release(
        &mal,
        Some(&malco),
        notes,
        &mal_key,
        "notes",
        creates_vault(vault, false),
    )
    .await;
    let d = own_deployment(&mal, &mut m).await;
    for (name, package) in [("notes", notes), ("vault", vault)] {
        let _ = mal
            .deployments()
            .offer(&d, name, package, "0.1.0", Some(&mut m))
            .await
            .unwrap();
    }

    let mal_id = account_id(&mal).await;
    let _ = alice
        .orgs()
        .remove_member(&acme, &mal_id, Some(&mut a))
        .await
        .unwrap();
    all_applied(&c).await;

    let e = from_offer(&bob, &d, notes).await.unwrap_err();
    assert_eq!(e.code(), Some("USES_NOT_INSTALLED"), "{e}");
    let mine = bob
        .apps()
        .list(None, None, None, None)
        .await
        .map(wire)
        .unwrap();
    assert!(mine["items"].as_array().unwrap().is_empty(), "{mine}");
}

/// A member names the instance that created it: `env::unit_of()` in the member's run answers
/// the instance's id, and in the instance's own run, or an app created on its own, `None`.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_member_names_the_instance_that_created_it_with_unit_of() {
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[23; 32]);
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("alice org", None, None).await.unwrap();
    let uses = json!({
        "kv": { "package": "com.calimero.unit-of-kv", "range": "^0.1", "version": "0.1.0" },
    });
    for (package, uses) in [
        ("com.calimero.unit-of-kv", Value::Null),
        ("com.calimero.unit-of-notes", uses),
    ] {
        let _ = alice
            .packages()
            .upload(
                mpk_using(package, "0.1.0", &kv_wasm(), &publisher, &[], uses),
                None,
            )
            .await
            .unwrap();
    }
    let made = alice
        .apps()
        .create(typed(
            json!({ "name": "notes", "package": "com.calimero.unit-of-notes" }),
        ))
        .await
        .map(wire)
        .unwrap();
    let notes = made["appId"].as_str().unwrap().to_owned();
    let kv = made["links"]["kv"].as_str().unwrap().to_owned();
    let alone = alice
        .apps()
        .create(typed(
            json!({ "name": "alone", "package": "com.calimero.unit-of-kv" }),
        ))
        .await
        .map(wire)
        .unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();

    assert_eq!(
        strong_view(&alice, &kv, "unitOf", json!({})).await,
        json!(notes)
    );
    assert_eq!(
        strong_view(&alice, &notes, "unitOf", json!({})).await,
        Value::Null
    );
    assert_eq!(
        strong_view(&alice, &alone, "unitOf", json!({})).await,
        Value::Null
    );
}

/// A unit is deleted whole: deleting the instance deletes every app its release created with
/// it, down to the members' own members (the answer names them), and a member is never
/// deleted alone while its instance stands (`409 UNIT_MEMBER`).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn deleting_an_instance_deletes_its_unit_and_never_a_member_alone() {
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[19; 32]);
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("alice org", None, None).await.unwrap();
    let upload = |package: &'static str, uses: Value| {
        mpk_using(package, "0.1.0", &kv_wasm(), &publisher, &[], uses)
    };
    // outer creates mid, which creates kv: a unit two deep.
    for (package, uses) in [
        ("com.calimero.del-kv", Value::Null),
        (
            "com.calimero.del-mid",
            json!({ "kv": { "package": "com.calimero.del-kv", "range": "^0.1", "version": "0.1.0" } }),
        ),
        (
            "com.calimero.del-outer",
            json!({ "mid": { "package": "com.calimero.del-mid", "range": "^0.1", "version": "0.1.0" } }),
        ),
    ] {
        let _ = alice
            .packages()
            .upload(upload(package, uses), None)
            .await
            .unwrap();
    }
    let made = alice
        .apps()
        .create(typed(
            json!({ "name": "outer", "package": "com.calimero.del-outer" }),
        ))
        .await
        .map(wire)
        .unwrap();
    let outer = made["appId"].as_str().unwrap().to_owned();
    let mid = made["links"]["mid"].as_str().unwrap().to_owned();
    let mid_record = alice.apps().get(&mid).await.map(wire).unwrap();
    let kv = mid_record["links"]["kv"].as_str().unwrap().to_owned();
    let names = |apps: Value| -> Vec<String> {
        let mut n: Vec<String> = apps["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a["appId"].as_str().unwrap().to_owned())
            .collect();
        n.sort();
        n
    };
    let mut all = vec![outer.clone(), mid.clone(), kv.clone()];
    all.sort();
    assert_eq!(
        names(
            alice
                .apps()
                .list(None, None, None, None)
                .await
                .map(wire)
                .unwrap()
        ),
        all
    );

    // A member, at either depth, is not deleted alone.
    for member in [&mid, &kv] {
        let e = alice.apps().delete(member).await.unwrap_err();
        assert_eq!(e.code(), Some("UNIT_MEMBER"), "{e}");
    }
    assert_eq!(
        names(
            alice
                .apps()
                .list(None, None, None, None)
                .await
                .map(wire)
                .unwrap()
        ),
        all
    );

    // The instance takes its whole unit with it.
    let gone = alice.apps().delete(&outer).await.map(wire).unwrap();
    let mut members: Vec<String> = serde_json::from_value(gone["members"].clone()).unwrap();
    members.sort();
    let mut expected = vec![mid.clone(), kv.clone()];
    expected.sort();
    assert_eq!(members, expected, "{gone}");
    assert!(names(
        alice
            .apps()
            .list(None, None, None, None)
            .await
            .map(wire)
            .unwrap()
    )
    .is_empty());
    for app in [&outer, &mid, &kv] {
        let e = alice.apps().get(app).await.unwrap_err();
        assert_eq!(e.code(), Some("NOT_FOUND"), "{e}");
    }
}

/// A unit upgrades in one consent: `POST /apps/{app}/upgrade-unit` moves the instance to the
/// new release of its package and each member to the release the new one pins for it, with
/// one passkey assertion over all of them. A member is not moved on its own off the range
/// its instance takes it with (`409 OUTSIDE_UNIT_RANGE`, before any step-up); an app with
/// no members is not a unit.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_unit_upgrades_in_one_consent_and_its_members_keep_to_their_range() {
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[17; 32]);
    let c = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("alice org", None, None).await.unwrap();
    let upload = |package: &'static str, version: &'static str, uses: Value| {
        mpk_using(package, version, &kv_wasm(), &publisher, &[], uses)
    };
    let uses = |kv: &str| json!({ "kv": { "package": "com.calimero.u-kv", "range": "^0.1", "version": kv } });
    for (package, version, u) in [
        ("com.calimero.u-kv", "0.1.0", Value::Null),
        ("com.calimero.u-kv", "0.1.1", Value::Null),
        ("com.calimero.u-kv", "0.2.0", Value::Null),
        ("com.calimero.u-notes", "0.1.0", uses("0.1.0")),
        ("com.calimero.u-notes", "0.2.0", uses("0.1.1")),
    ] {
        let _ = alice
            .packages()
            .upload(upload(package, version, u), None)
            .await
            .unwrap();
    }
    let made = alice
        .apps()
        .create(typed(
            json!({ "name": "notes", "package": "com.calimero.u-notes", "version": "0.1.0" }),
        ))
        .await
        .map(wire)
        .unwrap();
    let notes = made["appId"].as_str().unwrap().to_owned();
    let kv = made["links"]["kv"].as_str().unwrap().to_owned();

    // The member alone, off its range: refused before any passkey is asked for.
    let e = alice
        .apps()
        .upgrade(&kv, typed(json!({ "version": "0.2.0" })), None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("OUTSIDE_UNIT_RANGE"), "{e}");
    // The member is not a unit of its own.
    let e = alice
        .apps()
        .upgrade_unit(&kv, "0.1.1", None, None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("NOT_A_UNIT"), "{e}");

    // The unit, in one consent: the instance to 0.2.0, its kv to the 0.1.1 that pins.
    let run = alice
        .apps()
        .upgrade_unit(&notes, "0.2.0", None, Some(&mut pk))
        .await
        .map(wire)
        .unwrap();
    assert_eq!(
        run["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["app"] == json!(kv))
            .unwrap()["target"],
        json!({ "package": "com.calimero.u-kv", "version": "0.1.1" })
    );
    let org = alice.apps().get(&notes).await.map(wire).unwrap()["org"]
        .as_str()
        .unwrap()
        .to_owned();
    let status = finished_run(&alice, &org, run["runId"].as_str().unwrap()).await;
    assert!(run_apps(&status, "failed").is_empty(), "{status}");
    for (app, version) in [(&notes, "0.2.0"), (&kv, "0.1.1")] {
        let record = alice.apps().get(app).await.map(wire).unwrap();
        assert_eq!(record["release"]["version"], json!(version), "{record}");
        assert!(record.get("movedWith").is_none(), "{record}");
    }
    let view = alice.apps().undo_view(&notes).await.map(wire).unwrap();
    let parts = view["apps"].as_array().unwrap().iter();
    let until: Vec<u64> = parts.map(|p| p["undoUntil"].as_u64().unwrap()).collect();
    assert_eq!(until.len(), 2, "{view}");
    assert_eq!(
        view["undoUntil"].as_u64(),
        until.into_iter().min(),
        "{view}"
    );
}

const KV_CODES: [&str; 2] = ["old", "new"]; // of the member's two releases

/// A unit of two apps, each with a second release: the instance, its member, whose releases have
/// the code `kv_codes` name, and their organization. The releases are its own when `private`, else another organization's.
async fn two_releases_of_a_unit(alice: &Client, private: bool, kv_codes: [&str; 2]) -> [String; 3] {
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[18; 32]);
    let org = alice.orgs().create("alice org", None, None).await.unwrap();
    let org = wire(org)["orgId"].as_str().unwrap().to_owned();
    let (kv, notes) = ("com.calimero.held-kv", "com.calimero.held-notes");
    let uses = |v: &str| json!({ "kv": { "package": kv, "range": "^0.1", "version": v } });
    let publisher_org = alice.orgs().create("publisher", None, None).await.unwrap();
    let publisher_org = wire(publisher_org)["orgId"].as_str().unwrap().to_owned();
    let of = if private { &org } else { &publisher_org };
    for (package, version, code, uses) in [
        (kv, "0.1.0", kv_codes[0], Value::Null),
        (kv, "0.1.1", kv_codes[1], Value::Null),
        (notes, "0.1.0", "notes1", uses("0.1.0")),
        (notes, "0.2.0", "notes2", uses("0.1.1")),
    ] {
        let wasm = variant(&kv_wasm(), code);
        let mpk = mpk_using(package, version, &wasm, &publisher, &[], uses);
        let _ok = alice.packages().upload(mpk, Some(of)).await.unwrap();
    }
    let made = json!({ "name": "notes", "package": notes, "version": "0.1.0", "org": org });
    let made = wire(alice.apps().create(typed(made)).await.unwrap());
    let id = |v: &Value| v.as_str().unwrap().to_owned();
    [id(&made["appId"]), id(&made["links"]["kv"]), org]
}

/// Moves `app` out of `org` into a new organization: the new one. Its group knows `org`, and so
/// its runs, only where releases are `org`'s own (`private`).
async fn moved_out(
    c: &Cluster,
    alice: &Client,
    pk: &mut SoftAuthenticator,
    (app, org): (&str, &str),
    private: bool,
) -> String {
    let other = alice.orgs().create("other org", None, None).await.unwrap();
    let other = wire(other)["orgId"].as_str().unwrap().to_owned();
    let moved = alice.apps().app_move(app, &other, Some(false), Some(pk));
    let _moved = moved.await.unwrap();
    let node = &c.nodes[0].as_ref().unwrap().node;
    let knows = || node.sys_org(&other, |s| s.orgs.records.contains_key(org));
    if private {
        crate::harness::poll::until(Duration::from_secs(30), "it knows the other", knows).await;
    }
    assert_eq!(knows(), private);
    other
}

/// The code `app`'s record names, and the code its group runs on node 0.
async fn codes_of(c: &Cluster, app: &str) -> (String, Option<String>) {
    let node = &c.nodes[0].as_ref().unwrap().node;
    let group = node.hosted(app).unwrap();
    let runs = group.read_local(|m, _| m.state.bundle.clone());
    (node.app(app).await.unwrap().bundle, runs)
}

/// `app`'s group comes to run the code its record names, on node 0.
async fn runs_what_it_names(c: &Cluster, app: &str) {
    let what = "the app runs the code its record names";
    crate::harness::poll::eventually(crate::harness::poll::EVENTUALLY, what, || async {
        let (named, runs) = codes_of(c, app).await;
        (runs.as_ref() == Some(&named))
            .then_some(())
            .ok_or((named, runs))
    })
    .await;
}

/// Holds each restore point of `app`, or lets them go on: an upgrade of it waits meanwhile.
fn hold_restore_points(c: &Cluster, app: &str, hold: bool) {
    let nodes = || c.nodes.iter().flatten().map(|r| &r.node);
    let group = nodes().next().unwrap().sys(|s| s.apps.records[app].group);
    for node in nodes() {
        let data = &node.config.data_dir;
        if hold {
            let read = calimero_log::testing::BuildPoint::Read;
            calimero_log::testing::hold_build(data, group, read);
        } else {
            calimero_log::testing::release_build(data, group);
        }
    }
}

async fn restore_point_waits(c: &Cluster, app: &str) {
    let node = &c.nodes[0].as_ref().unwrap().node;
    let group = node.sys(|s| s.apps.records[app].group);
    crate::harness::poll::until(Duration::from_secs(30), "a restore point waits", || {
        calimero_log::testing::build_waiting(&node.config.data_dir, group)
    })
    .await;
}

/// Writes to `app`, so that its next restore point needs a new snapshot.
async fn written(alice: &Client, app: &str) {
    let entry = json!({ "key": "k", "value": "v" });
    let set = alice.apps().call(app, "set", Some(entry), None, None, None);
    let _set = set.await.unwrap();
}

/// The release `app` runs.
async fn version_of(alice: &Client, app: &str) -> Value {
    alice.apps().get(app).await.map(wire).unwrap()["release"]["version"].clone()
}

/// Starts a run of the unit of `notes` that waits for its restore point, for `wait`: the run.
async fn run_with_a_waiting_instance(
    c: &Cluster,
    alice: &Client,
    pk: &mut SoftAuthenticator,
    notes: &str,
    wait: Duration,
) -> String {
    written(alice, notes).await;
    for r in c.nodes.iter().flatten() {
        calimero_node::testing::restore_point_wait(&r.node.config.data_dir, wait);
        r.node.retry_runs_for(Duration::ZERO);
    }
    hold_restore_points(c, notes, true);
    let run = alice.apps().upgrade_unit(notes, "0.2.0", None, Some(pk));
    let run = wire(run.await.unwrap());
    restore_point_waits(c, notes).await;
    run["runId"].as_str().unwrap().to_owned()
}

/// That run once it finished, its instance failed; it waited until now.
async fn its_instance_failed(
    c: &Cluster,
    alice: &Client,
    [notes, org]: [&str; 2],
    run: &str,
) -> Value {
    let now = alice.orgs().upgrade_status(org, run, None, None).await;
    let now = wire(now.unwrap());
    assert_eq!(now["finished"], false, "{now}");
    for r in c.nodes.iter().flatten() {
        calimero_node::testing::restore_point_wait(&r.node.config.data_dir, Duration::ZERO);
    }
    let status = finished_run(alice, org, run).await;
    hold_restore_points(c, notes, false);
    let failed = common::run_error(&status, notes)["code"].clone();
    assert_eq!(failed, "RESTORE_POINT_NOT_TAKEN", "{status}");
    status
}

/// How long an instance may wait for what happens before it fails; `its_instance_failed` ends it.
const LONG_WAIT: Duration = Duration::from_secs(20);

/// Where a unit's instance fails in its run, the run leaves its member as it is.
async fn a_member_stays_where_its_instance_failed(kv_codes: [&str; 2], moves_out: bool) {
    let c = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let [notes, kv, org] = two_releases_of_a_unit(&alice, true, kv_codes).await;
    let run = run_with_a_waiting_instance(&c, &alice, &mut pk, &notes, LONG_WAIT).await;
    if moves_out {
        let _other = moved_out(&c, &alice, &mut pk, (&kv, &org), true).await;
    }
    let before = codes_of(&c, &kv).await;
    let status = its_instance_failed(&c, &alice, [&notes, &org], &run).await;
    let failed = common::run_error(&status, &kv)["code"].clone();
    assert_eq!(failed, "INSTANCE_NOT_MOVED", "{status}");
    assert_eq!(version_of(&alice, &kv).await, "0.1.0", "{status}");
    assert_eq!(codes_of(&c, &kv).await, before, "{status}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_units_member_stays_where_its_instance_failed() {
    a_member_stays_where_its_instance_failed(KV_CODES, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_units_member_whose_code_stays_the_same_stays_where_its_instance_failed() {
    a_member_stays_where_its_instance_failed(["same", "same"], false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_units_member_that_moved_out_stays_where_its_instance_failed() {
    a_member_stays_where_its_instance_failed(KV_CODES, true).await;
}

/// A run moves no app whose organization does not know the run: its group keeps its code, as its
/// record could not follow.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_units_member_stays_in_an_organization_that_does_not_know_the_run() {
    let c = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let [notes, kv, org] = two_releases_of_a_unit(&alice, false, KV_CODES).await;
    written(&alice, &kv).await;
    hold_restore_points(&c, &kv, true);
    let run = alice.apps();
    let run = run.upgrade_unit(&notes, "0.2.0", None, Some(&mut pk)).await;
    let run = wire(run.unwrap());
    restore_point_waits(&c, &kv).await;
    let _other = moved_out(&c, &alice, &mut pk, (&kv, &org), false).await;
    let before = codes_of(&c, &kv).await;
    hold_restore_points(&c, &kv, false);
    let status = finished_run(&alice, &org, run["runId"].as_str().unwrap()).await;
    assert_eq!(codes_of(&c, &kv).await, before, "{status}");
    let failed = common::run_error(&status, &kv)["code"].clone();
    assert_eq!(failed, "NOT_IN_RUN", "{status}");
    assert_eq!(run_apps(&status, "done"), [json!(notes)], "{status}");
}

/// ... but a member somebody moved to its release meanwhile is done.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_units_member_moved_already_is_done_where_its_instance_failed() {
    let c = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let [notes, kv, org] = two_releases_of_a_unit(&alice, true, KV_CODES).await;
    let run = run_with_a_waiting_instance(&c, &alice, &mut pk, &notes, LONG_WAIT).await;
    let to = typed(json!({ "version": "0.1.1" }));
    let _up = (alice.apps().upgrade(&kv, to, Some(&mut pk)).await).unwrap();
    let status = its_instance_failed(&c, &alice, [&notes, &org], &run).await;
    assert_eq!(run_apps(&status, "done"), [json!(kv)], "{status}");
}

/// A member follows its instance, whichever of the two moved to another organization during the run.
async fn a_member_follows_its_instance(instance_moves: bool) {
    let c = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let [notes, kv, org] = two_releases_of_a_unit(&alice, true, KV_CODES).await;
    written(&alice, &kv).await;
    hold_restore_points(&c, &kv, true);
    let run = alice.apps();
    let run = run.upgrade_unit(&notes, "0.2.0", None, Some(&mut pk)).await;
    let run = wire(run.unwrap());
    restore_point_waits(&c, &kv).await;
    let moves = if instance_moves { &notes } else { &kv };
    let _other = moved_out(&c, &alice, &mut pk, (moves, &org), true).await;
    hold_restore_points(&c, &kv, false);
    let status = finished_run(&alice, &org, run["runId"].as_str().unwrap()).await;
    assert!(run_apps(&status, "failed").is_empty(), "{status}");
    assert_eq!(version_of(&alice, &kv).await, "0.1.1", "{status}");
    runs_what_it_names(&c, &kv).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_units_member_moved_to_another_organization_follows_its_instance() {
    a_member_follows_its_instance(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_units_member_follows_its_instance_moved_to_another_organization() {
    a_member_follows_its_instance(true).await;
}

/// Where a unit's instance is undone before its run came to a member, that member stays too, but
/// for one whose group switched already: its record follows.
async fn an_instance_is_undone_during_its_run(switched: bool) {
    let c = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let [notes, kv, org] = two_releases_of_a_unit(&alice, true, KV_CODES).await;
    written(&alice, &kv).await;
    hold_restore_points(&c, &kv, true);
    let run = alice.apps();
    let run = run.upgrade_unit(&notes, "0.2.0", None, Some(&mut pk)).await;
    let run = wire(run.unwrap());
    restore_point_waits(&c, &kv).await;
    if switched {
        let node = &c.nodes[0].as_ref().unwrap().node;
        let to = node.sys(|s| {
            let kv = &s.packages.records["com.calimero.held-kv"];
            kv.versions["0.1.1"].app_parts()[""].clone()
        });
        let from = json!({ "bundle": codes_of(&c, &kv).await.0, "computeBundle": null });
        let args = json!({ "bundle": to, "from": from });
        let caller = calimero_node::types::Caller::System;
        let request = calimero_node::node::CallRequest::host(kv.clone(), "__upgrade", args, caller);
        let ran = node.call(&request).await.unwrap();
        assert!(ran.error.is_null(), "{:?}", ran.error);
        // Nobody else writes the member's record.
        calimero_node::testing::record_wait(&node.config.data_dir, Duration::from_secs(1));
    }
    let undone = alice.apps().undo(&notes, None, None, Some(&mut pk)).await;
    let undone = undone.map(wire).unwrap();
    assert_eq!(undone["restored"], true, "{undone}");
    hold_restore_points(&c, &kv, false);
    let status = finished_run(&alice, &org, run["runId"].as_str().unwrap()).await;
    assert_eq!(version_of(&alice, &notes).await, "0.1.0", "{status}");
    let (now, outcome) = if switched {
        ("0.1.1", "done")
    } else {
        ("0.1.0", "failed")
    };
    assert_eq!(version_of(&alice, &kv).await, now, "{status}");
    assert!(run_apps(&status, outcome).contains(&json!(kv)), "{status}");
    runs_what_it_names(&c, &kv).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_units_member_stays_where_its_instance_was_undone_meanwhile() {
    an_instance_is_undone_during_its_run(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_units_member_that_switched_gets_its_record_though_its_instance_was_undone() {
    an_instance_is_undone_during_its_run(true).await;
}

/// An upgrade creates and links the members its release adds, quota judged first; a failed
/// `init` drops that member, and the retry creates only the missing ones, each org-accessible.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_upgrade_creates_the_members_its_new_release_uses() {
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[29; 32]);
    let c = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("alice org", None, None).await.unwrap();
    let member = |package: &str| json!({ "package": package, "range": "^0.1", "version": "0.1.0" });
    let uses =
        json!({ "kv": member("com.calimero.add-kv"), "log": member("com.calimero.add-log") });
    for (package, version, u, sends) in [
        ("com.calimero.add-kv", "0.1.0", Value::Null, &[][..]),
        (
            "com.calimero.add-log",
            "0.1.0",
            Value::Null,
            &[SENDS_TO][..],
        ),
        ("com.calimero.add-notes", "0.1.0", Value::Null, &[]),
        ("com.calimero.add-notes", "0.2.0", uses, &[]),
    ] {
        let _ = alice
            .packages()
            .upload(
                mpk_using(package, version, &kv_wasm(), &publisher, sends, u),
                None,
            )
            .await
            .unwrap();
    }
    let made = alice
        .apps()
        .create(typed(
            json!({ "name": "notes", "package": "com.calimero.add-notes", "version": "0.1.0", "grants": [{ "kind": "anyone" }] }),
        ))
        .await
        .map(wire)
        .unwrap();
    let notes = made["appId"].as_str().unwrap().to_owned();
    let org = alice.apps().get(&notes).await.map(wire).unwrap()["org"]
        .as_str()
        .unwrap()
        .to_owned();
    let ops = c.client(1);
    ops.use_api_key("ops-secret").await;

    // Room for one member only: refused before the passkey, nothing created.
    crate::common::set_app_cap(&ops, 2).await;
    let e = alice
        .apps()
        .upgrade_unit(&notes, "0.2.0", None, None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("QUOTA_EXCEEDED"), "{e}");
    let record = alice.apps().get(&notes).await.map(wire).unwrap();
    assert!(record["links"].is_null(), "{record}");

    // log fails its `init`: kv stays linked, log goes with its link, notes stays.
    crate::common::set_app_cap(&ops, 100).await;
    calimero_node::testing::break_init("com.calimero.add-log", true);
    let e = alice
        .apps()
        .upgrade_unit(&notes, "0.2.0", None, Some(&mut pk))
        .await
        .unwrap_err();
    calimero_node::testing::break_init("com.calimero.add-log", false);
    assert_eq!(e.code(), Some("INIT_FAILED"), "{e}");
    let record = alice.apps().get(&notes).await.map(wire).unwrap();
    assert_eq!(record["release"]["version"], json!("0.1.0"), "{record}");
    let links = record["links"].as_object().unwrap();
    assert_eq!(links.keys().collect::<Vec<_>>(), ["kv"], "{record}");
    let kv = links["kv"].as_str().unwrap().to_owned();
    let apps = wire(alice.apps().list(None, None, None, None).await.unwrap());
    assert!(
        !apps.to_string().contains("notes.log"),
        "the member whose init failed is gone: {apps}"
    );

    // The retry creates log alone, then moves notes.
    let run = alice
        .apps()
        .upgrade_unit(&notes, "0.2.0", None, Some(&mut pk))
        .await
        .map(wire)
        .unwrap();
    let status = finished_run(&alice, &org, run["runId"].as_str().unwrap()).await;
    assert!(run_apps(&status, "failed").is_empty(), "{status}");
    let record = alice.apps().get(&notes).await.map(wire).unwrap();
    assert_eq!(record["release"]["version"], json!("0.2.0"), "{record}");
    assert_eq!(record["links"]["kv"], json!(kv), "{record}");
    let log = record["links"]["log"].as_str().unwrap().to_owned();
    // Logged as judged before log existed: log joins, sending data out.
    assert!(
        record["lastUpgrade"]["reasons"]
            .as_array()
            .is_some_and(|rs| rs
                .iter()
                .any(|r| r["code"] == "memberAdded" && r["member"] == "log")),
        "{record}"
    );
    assert_eq!(
        strong_view(&alice, &notes, "linked", json!({ "name": "log" })).await,
        json!(log)
    );
    assert_eq!(
        strong_view(&alice, &log, "unitOf", json!({})).await,
        json!(notes)
    );
    // An added member is the organization's alone: the instance's grants are not copied.
    for member in [&kv, &log] {
        let record = alice.apps().get(member).await.map(wire).unwrap();
        assert_eq!(record["grants"], json!([{ "kind": "org" }]), "{record}");
    }
}

/// An add whose own members nest past `MAX_UNIT_DEPTH` is refused `UNIT_TOO_DEEP` before any
/// passkey, and nothing is created.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_upgrade_whose_added_members_nest_too_deep_is_refused_before_the_passkey() {
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[41; 32]);
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("alice org", None, None).await.unwrap();
    let next = |package: &str| json!({ "next": { "package": package, "range": "^0.1", "version": "0.1.0" } });
    for (package, version, u) in [
        ("com.calimero.deep-d", "0.1.0", Value::Null),
        ("com.calimero.deep-c", "0.1.0", next("com.calimero.deep-d")),
        ("com.calimero.deep-b", "0.1.0", next("com.calimero.deep-c")),
        ("com.calimero.deep-a", "0.1.0", next("com.calimero.deep-b")),
        ("com.calimero.deep-notes", "0.1.0", Value::Null),
        (
            "com.calimero.deep-notes",
            "0.2.0",
            next("com.calimero.deep-a"),
        ),
    ] {
        let _ = alice
            .packages()
            .upload(
                mpk_using(package, version, &kv_wasm(), &publisher, &[], u),
                None,
            )
            .await
            .unwrap();
    }
    let notes = alice
        .apps()
        .create(typed(
            json!({ "name": "notes", "package": "com.calimero.deep-notes", "version": "0.1.0" }),
        ))
        .await
        .map(wire)
        .unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();

    let e = alice
        .apps()
        .upgrade_unit(&notes, "0.2.0", None, None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("UNIT_TOO_DEEP"), "{e}");
    let record = alice.apps().get(&notes).await.map(wire).unwrap();
    assert!(record["links"].is_null(), "{record}");
}

/// Under a second-approver policy an add that sends data out waits for approval before anything
/// is created; a non-owner admin then applies it and the member is the instance owner's.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_red_add_waits_for_its_second_approver_and_an_admin_applies_it() {
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[43; 32]);
    let c = Cluster::start(3).await;
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let (bob, mut bob_pk) = signed_up(&c, 0, "bob").await;
    let org = alice
        .orgs()
        .create("alice org", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]
        .as_str()
        .unwrap()
        .to_owned();
    let token = alice
        .orgs()
        .invite_create(
            &org,
            typed(json!({ "role": "admin", "teams": [] })),
            Some(&mut alice_pk),
        )
        .await
        .map(wire)
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let _joined = bob.orgs().invite_redeem(&token).await.unwrap();
    let _set = alice
        .transport()
        .confirmed(
            Request::new(Method::POST, format!("orgs/{org}/upgrade-policy"))
                .json(json!({ "policy": { "secondApprover": true } })),
            &mut alice_pk,
        )
        .await
        .unwrap();
    let uses = json!({ "kv": { "package": "com.calimero.second-kv", "range": "^0.1", "version": "0.1.0" } });
    for (package, version, u, sends) in [
        (
            "com.calimero.second-kv",
            "0.1.0",
            Value::Null,
            &[SENDS_TO][..],
        ),
        ("com.calimero.second-notes", "0.1.0", Value::Null, &[]),
        ("com.calimero.second-notes", "0.2.0", uses, &[]),
    ] {
        let _ = alice
            .packages()
            .upload(
                mpk_using(package, version, &kv_wasm(), &publisher, sends, u),
                None,
            )
            .await
            .unwrap();
    }
    let notes = alice
        .apps()
        .create(typed(json!({
            "name": "notes", "package": "com.calimero.second-notes", "version": "0.1.0", "org": org,
        })))
        .await
        .map(wire)
        .unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();

    let e = alice
        .apps()
        .upgrade_unit(&notes, "0.2.0", None, Some(&mut alice_pk))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("SECOND_APPROVAL_REQUIRED"), "{e}");
    let record = alice.apps().get(&notes).await.map(wire).unwrap();
    assert!(record["links"].is_null(), "{record}");

    let _first = alice
        .apps()
        .approve_upgrade(&notes, "0.2.0", None, Some(true), Some(&mut alice_pk))
        .await
        .unwrap();
    let run = bob
        .apps()
        .upgrade_unit(&notes, "0.2.0", None, Some(&mut bob_pk))
        .await
        .map(wire)
        .unwrap();
    let status = finished_run(&bob, &org, run["runId"].as_str().unwrap()).await;
    assert!(run_apps(&status, "failed").is_empty(), "{status}");
    let record = alice.apps().get(&notes).await.map(wire).unwrap();
    assert_eq!(record["release"]["version"], json!("0.2.0"), "{record}");
    let kv = alice
        .apps()
        .get(record["links"]["kv"].as_str().unwrap())
        .await
        .map(wire)
        .unwrap();
    assert_eq!(kv["owner"], record["owner"], "{kv}");
}

/// A deployment instance gains a member on upgrade as creating it would make one: the member
/// carries the deployment, and the offer of the instance's new release covers its release.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_deployment_instance_gains_a_member_under_its_offer() {
    let key = ed25519_dalek::SigningKey::from_bytes(&[44; 32]);
    let c = Cluster::start(3).await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let (bob, mut b) = signed_up(&c, 1, "bob").await;
    let _acme = new_org(&alice, "Acme").await;
    let bobco = new_org(&bob, "Bobco").await;
    let (notes, vault) = ("com.acme.offer-notes", "com.acme.offer-vault");
    for (package, version, uses) in [
        (vault, "0.1.0", Value::Null),
        (notes, "0.1.0", Value::Null),
        (notes, "0.2.0", creates_vault(vault, false)),
    ] {
        let _ = alice
            .packages()
            .upload(
                mpk_using(package, version, &kv_wasm(), &key, &[], uses),
                None,
            )
            .await
            .unwrap();
    }
    let d = own_deployment(&alice, &mut a).await;
    let mut app = String::new();
    for version in ["0.1.0", "0.2.0"] {
        let _ = alice
            .deployments()
            .offer(&d, "notes", notes, version, Some(&mut a))
            .await
            .unwrap();
        if app.is_empty() {
            app = from_offer(&bob, &d, notes).await.unwrap()["appId"]
                .as_str()
                .unwrap()
                .to_owned();
        }
    }

    let run = bob
        .apps()
        .upgrade_unit(&app, "0.2.0", None, Some(&mut b))
        .await
        .map(wire)
        .unwrap();
    let status = finished_run(&bob, &bobco, run["runId"].as_str().unwrap()).await;
    assert!(run_apps(&status, "failed").is_empty(), "{status}");
    let record = bob.apps().get(&app).await.map(wire).unwrap();
    assert_eq!(record["release"]["version"], json!("0.2.0"), "{record}");
    let member = bob
        .apps()
        .get(record["links"]["vault"].as_str().unwrap())
        .await
        .map(wire)
        .unwrap();
    assert_eq!(member["deployment"], json!(d), "{member}");
    assert_eq!(member["release"]["package"], json!(vault), "{member}");
}

/// `POST /apps/{app}/upgrade` also creates the members the new release uses that the app
/// lacks, linked before it moves; with no room for one, it is refused before the passkey.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_plain_upgrade_creates_the_members_its_new_release_uses() {
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[37; 32]);
    let c = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("alice org", None, None).await.unwrap();
    let uses = json!({ "kv": { "package": "com.calimero.plain-kv", "range": "^0.1", "version": "0.1.0" } });
    for (package, version, u, sends) in [
        (
            "com.calimero.plain-kv",
            "0.1.0",
            Value::Null,
            &[SENDS_TO][..],
        ),
        ("com.calimero.plain-notes", "0.1.0", Value::Null, &[]),
        ("com.calimero.plain-notes", "0.2.0", uses, &[]),
    ] {
        let _ = alice
            .packages()
            .upload(
                mpk_using(package, version, &kv_wasm(), &publisher, sends, u),
                None,
            )
            .await
            .unwrap();
    }
    let notes = alice
        .apps()
        .create(typed(
            json!({ "name": "notes", "package": "com.calimero.plain-notes", "version": "0.1.0" }),
        ))
        .await
        .map(wire)
        .unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();
    let ops = c.client(1);
    ops.use_api_key("ops-secret").await;
    let upgrade = || typed(json!({ "version": "0.2.0" }));

    // No room for kv: refused before any passkey.
    crate::common::set_app_cap(&ops, 1).await;
    let e = alice
        .apps()
        .upgrade(&notes, upgrade(), None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("QUOTA_EXCEEDED"), "{e}");
    let record = alice.apps().get(&notes).await.map(wire).unwrap();
    assert_eq!(record["release"]["version"], json!("0.1.0"), "{record}");
    assert!(record["links"].is_null(), "{record}");

    crate::common::set_app_cap(&ops, 100).await;
    let _ = alice
        .apps()
        .upgrade(&notes, upgrade(), Some(&mut pk))
        .await
        .unwrap();
    let record = alice.apps().get(&notes).await.map(wire).unwrap();
    assert_eq!(record["release"]["version"], json!("0.2.0"), "{record}");
    // Logged as judged before kv existed: kv joins, sending data out.
    let logged = &record["lastUpgrade"];
    assert_eq!(logged["class"], "red", "{record}");
    assert!(
        logged["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["code"] == "memberAdded" && r["member"] == "kv"),
        "{record}"
    );
    let kv = record["links"]["kv"].as_str().unwrap().to_owned();
    assert_eq!(
        strong_view(&alice, &notes, "linked", json!({ "name": "kv" })).await,
        json!(kv)
    );
    assert_eq!(
        strong_view(&alice, &kv, "unitOf", json!({})).await,
        json!(notes)
    );
}

/// An organization's run creates no member, so the members its target release would create
/// are not counted in the class it logs: green, though the one it lacks sends data out.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_org_run_counts_no_member_it_does_not_create() {
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[45; 32]);
    let c = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let org = new_org(&alice, "alice org").await;
    let uses =
        json!({ "kv": { "package": "com.calimero.run-kv", "range": "^0.1", "version": "0.1.0" } });
    for (package, version, u, sends) in [
        ("com.calimero.run-kv", "0.1.0", Value::Null, &[SENDS_TO][..]),
        ("com.calimero.run-notes", "0.1.0", Value::Null, &[]),
        ("com.calimero.run-notes", "0.2.0", uses, &[]),
    ] {
        let _ = alice
            .packages()
            .upload(
                mpk_using(package, version, &kv_wasm(), &publisher, sends, u),
                None,
            )
            .await
            .unwrap();
    }
    let notes = alice
        .apps()
        .create(typed(json!({
            "name": "notes", "package": "com.calimero.run-notes", "version": "0.1.0", "org": org,
        })))
        .await
        .map(wire)
        .unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();

    let run = alice
        .orgs()
        .upgrade(
            &org,
            typed(json!({ "package": "com.calimero.run-notes", "version": "0.2.0" })),
            Some(&mut pk),
        )
        .await
        .map(wire)
        .unwrap();
    let status = finished_run(&alice, &org, run["runId"].as_str().unwrap()).await;
    assert!(run_apps(&status, "failed").is_empty(), "{status}");
    let record = alice.apps().get(&notes).await.map(wire).unwrap();
    assert_eq!(record["release"]["version"], json!("0.2.0"), "{record}");
    assert!(record["links"].is_null(), "{record}");
    assert_eq!(record["lastUpgrade"]["class"], "green", "{record}");
}

/// Until every node supports `unitJoin`, an upgrade that would create a member is
/// refused `409 FEATURE_NOT_ACTIVE` before a passkey is asked for, and creates nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_upgrade_that_adds_a_member_waits_for_every_node_to_join_units() {
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[31; 32]);
    let c = Cluster::start_with(3, |cfg| {
        calimero_node::testing::advertise_cluster_version(&cfg.public_url, Some(BEFORE_UNIT_JOIN));
    })
    .await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("alice org", None, None).await.unwrap();
    let uses =
        json!({ "kv": { "package": "com.calimero.gate-kv", "range": "^0.1", "version": "0.1.0" } });
    for (package, version, u) in [
        ("com.calimero.gate-kv", "0.1.0", Value::Null),
        ("com.calimero.gate-notes", "0.1.0", Value::Null),
        ("com.calimero.gate-notes", "0.2.0", uses),
    ] {
        let _ = alice
            .packages()
            .upload(
                mpk_using(package, version, &kv_wasm(), &publisher, &[], u),
                None,
            )
            .await
            .unwrap();
    }
    let notes = alice
        .apps()
        .create(typed(
            json!({ "name": "notes", "package": "com.calimero.gate-notes", "version": "0.1.0" }),
        ))
        .await
        .map(wire)
        .unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();

    let e = alice
        .apps()
        .upgrade_unit(&notes, "0.2.0", None, None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("FEATURE_NOT_ACTIVE"), "{e}");
    let e = alice
        .apps()
        .upgrade(&notes, typed(json!({ "version": "0.2.0" })), None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("FEATURE_NOT_ACTIVE"), "{e}");
    let record = alice.apps().get(&notes).await.map(wire).unwrap();
    assert_eq!(record["links"]["kv"], Value::Null, "{record}");
}

/// An owner attaches an app they run to an instance's `attach` reference, with a passkey: the
/// app must run the reference's package (`409 WRONG_PACKAGE`) and the name must be an attach
/// reference (`409 NOT_AN_ATTACH_REFERENCE`); one outside the range is attached and reported
/// `inRange: false`. The instance's code reads it with `env::linked` from the next run on,
/// `GET /apps/{app}/links` lists every reference with what is linked, and a detach or the
/// attached app's deletion unlinks it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_owner_attaches_an_app_and_the_instance_reads_it_with_linked() {
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[19; 32]);
    let c = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("alice org", None, None).await.unwrap();
    let uses = json!({
        "kv": { "package": "com.calimero.a-kv", "range": "^0.1", "version": "0.1.0" },
        "calendar": { "package": "com.example.a-cal", "range": "^2", "mode": "attach" },
    });
    for (package, version, u) in [
        ("com.calimero.a-kv", "0.1.0", Value::Null),
        ("com.example.a-cal", "2.1.0", Value::Null),
        ("com.example.a-cal", "3.0.0", Value::Null),
        ("com.calimero.a-notes", "0.1.0", uses),
    ] {
        let _ = alice
            .packages()
            .upload(
                mpk_using(package, version, &kv_wasm(), &publisher, &[], u),
                None,
            )
            .await
            .unwrap();
    }
    let create = |name: &str, package: &str, version: &str| {
        typed(json!({ "name": name, "package": package, "version": version }))
    };
    let made = alice
        .apps()
        .create(create("notes", "com.calimero.a-notes", "0.1.0"))
        .await
        .map(wire)
        .unwrap();
    let notes = made["appId"].as_str().unwrap().to_owned();
    let kv = made["links"]["kv"].as_str().unwrap().to_owned();
    let cal = |name: &'static str, version: &'static str| {
        let alice = &alice;
        async move {
            alice
                .apps()
                .create(create(name, "com.example.a-cal", version))
                .await
                .map(wire)
                .unwrap()["appId"]
                .as_str()
                .unwrap()
                .to_owned()
        }
    };
    let cal2 = cal("calendar", "2.1.0").await;
    let cal3 = cal("calendar-next", "3.0.0").await;
    let linked =
        |name: &'static str| strong_view(&alice, &notes, "linked", json!({ "name": name }));
    let row = |links: &Value, name: &str| {
        links["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["name"] == json!(name))
            .cloned()
            .unwrap()
    };

    // Before: the member is linked and in range; the attach reference holds nothing.
    let links = alice
        .apps()
        .links(&notes, None, None)
        .await
        .map(wire)
        .unwrap();
    let paged = crate::common::paging::check(|cursor, limit| {
        let (apps, app) = (alice.apps(), notes.clone());
        async move { apps.links(&app, cursor.as_deref(), limit).await.map(wire) }
    })
    .await;
    assert_eq!(&paged, links["items"].as_array().unwrap(), "by name");
    assert_eq!(
        row(&links, "kv"),
        json!({ "name": "kv", "package": "com.calimero.a-kv", "range": "^0.1", "mode": "create",
                "app": kv, "version": "0.1.0", "inRange": true })
    );
    assert_eq!(row(&links, "calendar")["app"], Value::Null);
    assert_eq!(row(&links, "calendar")["inRange"], Value::Null);
    assert_eq!(linked("kv").await, json!(kv));
    assert_eq!(linked("calendar").await, Value::Null);

    let attach = |name: &'static str, app: &str| {
        let body: calimero_client::types::AppLinkRequest =
            serde_json::from_value(json!({ "app": app })).unwrap();
        (name, body)
    };
    // Refused before any passkey is asked for: another package, a create reference.
    let (name, body) = attach("calendar", &kv);
    let e = alice
        .apps()
        .link(&notes, name, body, None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("WRONG_PACKAGE"), "{e}");
    let (name, body) = attach("kv", &cal2);
    let e = alice
        .apps()
        .link(&notes, name, body, None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("NOT_AN_ATTACH_REFERENCE"), "{e}");
    // A passkey is required.
    let (name, body) = attach("calendar", &cal2);
    let e = alice
        .apps()
        .link(&notes, name, body, None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("CONFIRM_REQUIRED"), "{e}");

    let (name, body) = attach("calendar", &cal2);
    let got = alice
        .apps()
        .link(&notes, name, body, Some(&mut pk))
        .await
        .map(wire)
        .unwrap();
    assert_eq!(
        got,
        json!({ "name": "calendar", "package": "com.example.a-cal", "range": "^2",
                "mode": "attach", "app": cal2, "version": "2.1.0", "inRange": true })
    );
    assert_eq!(linked("calendar").await, json!(cal2));
    let record = alice.apps().get(&notes).await.map(wire).unwrap();
    assert_eq!(record["attached"], json!({ "calendar": cal2 }));
    assert_eq!(
        record["links"],
        json!({ "kv": kv }),
        "a unit's members are apart"
    );

    // Out of range: attached, with the warning.
    let (name, body) = attach("calendar", &cal3);
    let got = alice
        .apps()
        .link(&notes, name, body, Some(&mut pk))
        .await
        .map(wire)
        .unwrap();
    assert_eq!(got["inRange"], json!(false));
    assert_eq!(got["version"], json!("3.0.0"));
    let links = alice
        .apps()
        .links(&notes, None, None)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(row(&links, "calendar")["inRange"], json!(false));
    assert_eq!(linked("calendar").await, json!(cal3));

    // Detached with a passkey; detaching again has nothing to detach.
    let _ok = alice
        .apps()
        .unlink(&notes, "calendar", Some(&mut pk))
        .await
        .unwrap();
    assert_eq!(linked("calendar").await, Value::Null);
    let e = alice
        .apps()
        .unlink(&notes, "calendar", Some(&mut pk))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("NOT_ATTACHED"), "{e}");
    let e = alice
        .apps()
        .unlink(&notes, "kv", Some(&mut pk))
        .await
        .unwrap_err();
    assert_eq!(
        e.code(),
        Some("NOT_ATTACHED"),
        "a member is never detached: {e}"
    );

    // Deleting the attached app unlinks it.
    let (name, body) = attach("calendar", &cal2);
    let _ = alice
        .apps()
        .link(&notes, name, body, Some(&mut pk))
        .await
        .unwrap();
    let _ = alice.apps().delete(&cal2).await.unwrap();
    assert_eq!(linked("calendar").await, Value::Null);
    let record = alice.apps().get(&notes).await.map(wire).unwrap();
    assert!(record.get("attached").is_none(), "{record}");
}

/// An instance reads its member synchronously (`xcall.view`) through a node that has not
/// prepared the member's component yet, as a node that just took both apps' replicas in a
/// rollout has not. Preparing it there (fetching, verifying and compiling the release) is
/// slow on a loaded machine, here made to take longer than a run's wall clock
/// (`CALL_WALL_CLOCK`, 2 s): the member is prepared before the instance's run starts, so the
/// view answers rather than ending `503 TIMEOUT` on every try
/// ([Synchronous calls](https://calimero-network.github.io/core/protocol/xcall/#synchronous-calls-and-views)).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_instance_reads_its_member_through_a_node_that_never_ran_the_member() {
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[29; 32]);
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("alice org", None, None).await.unwrap();
    let uses = json!({
        "captcha": { "package": "com.calimero.unit-captcha", "range": "^0.1", "version": "0.1.0" },
    });
    for (package, wasm, uses) in [
        (
            "com.calimero.unit-captcha",
            wasm("fixture-captcha"),
            Value::Null,
        ),
        ("com.calimero.unit-forms", kv_wasm(), uses),
    ] {
        let _ = alice
            .packages()
            .upload(
                mpk_using(package, "0.1.0", &wasm, &publisher, &[], uses),
                None,
            )
            .await
            .unwrap();
    }
    let made = alice
        .apps()
        .create(typed(
            json!({ "name": "forms", "package": "com.calimero.unit-forms" }),
        ))
        .await
        .map(wire)
        .unwrap();
    let forms = made["appId"].as_str().unwrap().to_owned();
    let captcha = made["links"]["captcha"].as_str().unwrap().to_owned();

    // A node that neither installed the packages (it compiled them) nor leads the member (its
    // init ran there): it has never prepared the member's component.
    let leader = crate::harness::poll::found(
        crate::harness::poll::EVENTUALLY,
        "the member's leader",
        || c.app_leader(&captcha),
    )
    .await;
    let n = (1..3).find(|i| *i != leader).unwrap();
    let node = &c.nodes[n].as_ref().unwrap().node;
    calimero_node::testing::slow_prepares(&node.config.public_url, Duration::from_secs(3));
    let cl = c.client(n);
    cl.use_session(alice.session().await.unwrap()).await;
    // Sent once: the client's own retries would hide a first try that timed out.
    let seen = cl
        .transport()
        .json(
            Request::new(Method::POST, format!("apps/{forms}/views")).json(json!({
                "method": "captchaStatus",
                "args": { "captcha": captcha, "challenge": "none" },
                "consistency": "strong",
            })),
        )
        .await
        .map(|v| v["result"].clone())
        .map_err(|e| e.to_string());
    assert_eq!(
        seen,
        Ok(json!("unknown")),
        "the member read through node {}",
        n + 1
    );
}

/// An instance reads its member synchronously (`xcall.view`) through a node that holds the
/// instance but not the member, right after the member's replicas moved to nodes that never ran
/// it, as a rollout on more than three nodes leaves a unit whose apps it placed apart. The xcall
/// is forwarded to one of the member's new replicas, and both nodes prepare the member on its
/// way: the caller to check its ABI, the replica to run it. Each is made slow here (longer than
/// a run's wall clock, `CALL_WALL_CLOCK`, 2 s): the caller prepares the member before the run
/// starts though it does not hold it, and each new replica prepares it as it takes it, so the
/// view answers rather than ending `503 TIMEOUT`
/// ([Synchronous calls](https://calimero-network.github.io/core/protocol/xcall/#synchronous-calls-and-views)).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_instance_reads_its_member_through_a_node_without_it_after_the_member_moved() {
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[31; 32]);
    let c = Cluster::start(7).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("alice org", None, None).await.unwrap();
    let uses = json!({
        "captcha": { "package": "com.calimero.unit-captcha", "range": "^0.1", "version": "0.1.0" },
    });
    for (package, wasm, uses) in [
        (
            "com.calimero.unit-captcha",
            wasm("fixture-captcha"),
            Value::Null,
        ),
        ("com.calimero.unit-forms", kv_wasm(), uses),
    ] {
        let _ = alice
            .packages()
            .upload(
                mpk_using(package, "0.1.0", &wasm, &publisher, &[], uses),
                None,
            )
            .await
            .unwrap();
    }
    let made = alice
        .apps()
        .create(typed(
            json!({ "name": "forms", "package": "com.calimero.unit-forms" }),
        ))
        .await
        .map(wire)
        .unwrap();
    let forms = made["appId"].as_str().unwrap().to_owned();
    let captcha = made["links"]["captcha"].as_str().unwrap().to_owned();
    let record = |app: &str| {
        c.nodes[0]
            .as_ref()
            .unwrap()
            .node
            .sys(|s| s.apps.records.get(app).cloned())
            .unwrap()
    };
    let holders: std::collections::BTreeSet<u64> = record(&forms)
        .replicas
        .into_iter()
        .chain(record(&captcha).replicas)
        .collect();
    // Three nodes that never prepared the member (none installed the packages or holds either
    // app), each slow to prepare it, take the member's replicas.
    let target: Vec<u64> = (2..=7u64)
        .filter(|n| !holders.contains(n))
        .take(3)
        .collect();
    assert_eq!(target.len(), 3, "three nodes hold neither app: {holders:?}");
    let node_of = |id: u64| &c.nodes[(id - 1) as usize].as_ref().unwrap().node;
    for id in &target {
        calimero_node::testing::slow_prepares(
            &node_of(*id).config.public_url,
            Duration::from_secs(3),
        );
    }
    let leader = crate::harness::poll::found(
        crate::harness::poll::EVENTUALLY,
        "the member's leader",
        || c.app_leader(&captcha),
    )
    .await;
    let ops = c.client(leader);
    ops.use_api_key("ops-secret").await;
    let _moved = ops
        .ops()
        .set_replicas(&captcha, target.clone(), Some(&common::operator_sign))
        .await
        .unwrap();
    crate::harness::poll::until(
        crate::harness::poll::EVENTUALLY,
        "the member's new replicas host it",
        || {
            record(&captcha).replicas == target
                && target
                    .iter()
                    .all(|id| node_of(*id).hosted(&captcha).is_some())
        },
    )
    .await;
    // Long enough for each new replica to prepare the member in the background, past its slow
    // start; a replica that does not leaves it to the view's first request.
    let warm = tokio::time::Instant::now() + Duration::from_secs(15);
    while tokio::time::Instant::now() < warm
        && !target
            .iter()
            .all(|id| node_of(*id).has_prepared(&record(&captcha)))
    {
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    // A replica of the instance, which no longer holds the member, slow to prepare it too.
    let via = record(&forms).replicas[0];
    assert!(!target.contains(&via));
    calimero_node::testing::slow_prepares(&node_of(via).config.public_url, Duration::from_secs(3));
    let cl = c.client((via - 1) as usize);
    cl.use_session(alice.session().await.unwrap()).await;
    // Sent once: the client's own retries would hide a first try that timed out.
    let seen = cl
        .transport()
        .json(
            Request::new(Method::POST, format!("apps/{forms}/views")).json(json!({
                "method": "captchaStatus",
                "args": { "captcha": captcha, "challenge": "none" },
                "consistency": "strong",
            })),
        )
        .await
        .map(|v| v["result"].clone())
        .map_err(|e| e.to_string());
    assert_eq!(
        seen,
        Ok(json!("unknown")),
        "the member read through node {via}, the member on {target:?}"
    );
}
