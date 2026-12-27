//! The egress switch: an owner's hard guarantee that an app's code cannot send the data
//! it reads out of the cluster. The TEE keeps the data from the operator and from
//! Calimero, not from the app's own code, which may send it to any host its manifest
//! declares and its organization approved. With egress off, for the organization or one
//! instance, no request leaves for the apps it covers, whatever was approved; only an
//! owner or admin turns it off, and back on only on the node's consent page.
//!
//! Builds the `apps/fixture-kv` component (see `harness/cluster.rs`).

use calimero_client::types::OrgRole;
use calimero_client::{Client, Passkey, Request};
use calimero_identity::testing::SoftAuthenticator;
use reqwest::Method;
use serde_json::{json, Value};

use crate::component_cluster::{eventually, mpk_bound, mpk_declaring};
use crate::consent_page::{origin, Page};
use crate::harness::{home_org, kv_wasm, signed_up, typed, wire, Cluster, ORIGIN};

pub(crate) const PREFIX: &str = "https://echo.outbound.test/v1/";
pub(crate) const PACKAGE: &str = "com.calimero.v2-kv";

/// The operator's outbound service: the echo host allowed, and the fixture's secret bound to it.
fn echo_service() -> Option<std::sync::Arc<calimero_outbound::OutboundService>> {
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[7; 32]);
    let signer = calimero_bundle::derive_signer_id_did_key(publisher.verifying_key().as_bytes());
    let settings = calimero_outbound::OutboundSettings {
        enabled: true,
        hosts: vec!["echo.outbound.test".to_owned()],
        testing: Some(calimero_outbound::OutboundTestSettings {
            echo: true,
            turnstile: false,
            // The fixture's `enrich` names `ECHO_KEY`.
            secrets: [(
                "ECHO_KEY".to_owned(),
                calimero_outbound::TestSecretSettings {
                    value: "s3cret-value".to_owned(),
                    packages: vec![PACKAGE.to_owned()],
                    signers: vec![signer],
                    hosts: vec!["echo.outbound.test".to_owned()],
                },
            )]
            .into(),
        }),
        ..calimero_outbound::OutboundSettings::default()
    };
    calimero_outbound::OutboundService::from_settings(&settings).unwrap()
}

/// A cluster whose operator allows the echo host, and Alice with a release of [`PACKAGE`]
/// that declares it, installed for her organization.
async fn outbound_cluster() -> (Cluster, Client, SoftAuthenticator) {
    outbound_cluster_binding(None).await
}

/// [`outbound_cluster`], its release binding the key as `secrets` say.
async fn outbound_cluster_binding(
    secrets: Option<std::collections::BTreeMap<String, calimero_bundle::BundleSecret>>,
) -> (Cluster, Client, SoftAuthenticator) {
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[7; 32]);
    let service = echo_service();
    let c = Cluster::start_with(3, |cfg| cfg.outbound.clone_from(&service)).await;
    let (alice, pk) = signed_up(&c, 0, "alice").await;
    let org = home_org(&alice).await;
    let _ = alice
        .packages()
        .upload(
            mpk_bound(
                PACKAGE,
                "0.1.0",
                (&kv_wasm(), None),
                &publisher,
                &[PREFIX],
                secrets,
                Value::Null,
                (None, None),
            ),
            Some(&org),
        )
        .await
        .unwrap();
    (c, alice, pk)
}

/// [`outbound_cluster`] with Alice's instance of the release, its key set, with the prefix
/// approved by her organization.
pub(crate) async fn approved_app() -> (Cluster, Client, SoftAuthenticator, String, String) {
    approved_app_binding(None).await
}

/// [`approved_app`], its release binding the key as `secrets` say.
pub(crate) async fn approved_app_binding(
    secrets: Option<std::collections::BTreeMap<String, calimero_bundle::BundleSecret>>,
) -> (Cluster, Client, SoftAuthenticator, String, String) {
    let (c, alice, mut pk) = outbound_cluster_binding(secrets).await;
    let org = home_org(&alice).await;
    let app = alice
        .apps()
        .create(typed(
            json!({ "name": "kv", "package": PACKAGE, "org": org }),
        ))
        .await
        .map(wire)
        .unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();
    let _ = alice
        .orgs()
        .outbound_approval(
            &org,
            PACKAGE,
            Some(typed(json!("manifest"))),
            Some(false),
            Some(&mut pk),
        )
        .await
        .unwrap();
    (c, alice, pk, org, app)
}

/// Alice's instance of the fixture on `c`: from a release declaring `prefixes`, or from a
/// bare bundle no release signed when that is `None`. Nothing is approved.
async fn unapproved_app(c: &Cluster, prefixes: Option<&[&str]>) -> (Client, String) {
    let (alice, _pk) = signed_up(c, 0, "alice").await;
    let created = match prefixes {
        Some(prefixes) => {
            let publisher = ed25519_dalek::SigningKey::from_bytes(&[7; 32]);
            let org = home_org(&alice).await;
            let _ = alice
                .packages()
                .upload(
                    mpk_declaring(PACKAGE, "0.1.0", &kv_wasm(), &publisher, prefixes),
                    Some(&org),
                )
                .await
                .unwrap();
            json!({ "name": "kv", "package": PACKAGE, "org": org })
        }
        None => {
            let bundle = alice
                .packages()
                .bundle_put(kv_wasm())
                .await
                .map(|b| b.hash)
                .unwrap();
            json!({ "name": "kv", "bundle": bundle })
        }
    };
    let app = alice.apps().create(typed(created)).await.map(wire).unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();
    (alice, app)
}

/// What the app's action reads when its request is refused for want of a gate: the plain
/// reason, not the host's error type around it.
fn assert_plain_reason(refused: &str, reason: &str) {
    assert!(refused.contains(reason), "{refused}");
    assert!(!refused.contains("InternalError"), "{refused}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_is_told_when_the_operator_has_not_turned_outbound_on() {
    let c = Cluster::start(3).await;
    let (alice, app) = unapproved_app(&c, Some(&[PREFIX])).await;
    let refused = enrich(&alice, &app, "acme").await.unwrap_err();
    assert_plain_reason(
        &refused,
        "this node's operator has not turned on outbound requests",
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_is_told_when_it_runs_no_signed_release() {
    let service = echo_service();
    let c = Cluster::start_with(3, |cfg| cfg.outbound.clone_from(&service)).await;
    let (alice, app) = unapproved_app(&c, None).await;
    let refused = enrich(&alice, &app, "acme").await.unwrap_err();
    assert_plain_reason(&refused, "this app runs no signed release");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_is_told_when_its_release_declares_no_outbound_prefix() {
    let service = echo_service();
    let c = Cluster::start_with(3, |cfg| cfg.outbound.clone_from(&service)).await;
    let (alice, app) = unapproved_app(&c, Some(&[])).await;
    let refused = enrich(&alice, &app, "acme").await.unwrap_err();
    assert_plain_reason(&refused, "its signed release declares no outbound prefix");
}

/// Run the app's `enrich` action for `key` (set to `value` first): `Ok` with what the echo
/// host answered, or `Err` with the reason the action failed.
async fn enrich(cl: &Client, app: &str, key: &str) -> Result<String, String> {
    let _set = cl
        .apps()
        .call(
            app,
            "set",
            Some(json!({ "key": key, "value": format!("{key}.com") })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let id = cl
        .apps()
        .call(
            app,
            "startEnrich",
            Some(json!({ "key": key })),
            None,
            None,
            None,
        )
        .await
        .unwrap()
        .result
        .as_str()
        .unwrap()
        .to_owned();
    // Done once the enrichment is written, or once this action's failure is.
    let mine = |f: &Value| f["enrich"].as_str().is_some_and(|f| f.starts_with(&id));
    let state = crate::harness::poll::eventually(
        crate::harness::poll::EVENTUALLY,
        "the action ends",
        || async {
            let got = eventually(cl, app, "enrichment", json!({ "key": key }), |_| true).await;
            let failed = eventually(cl, app, "actionFailures", json!({}), |_| true).await;
            if got.is_string() || mine(&failed) {
                Ok((got, failed))
            } else {
                Err((got, failed))
            }
        },
    )
    .await;
    match state {
        (Value::String(got), _) => Ok(got),
        (_, failed) => Err(failed["enrich"].as_str().unwrap().to_owned()),
    }
}

/// `POST path` with `body`, its passkey step-up answered with `pk` when given.
#[allow(
    clippy::result_large_err,
    reason = "the client's own error, passed through for the test to read its code"
)]
pub(crate) async fn post(
    cl: &Client,
    path: &str,
    body: Value,
    pk: Option<&mut SoftAuthenticator>,
) -> Result<Value, calimero_client::Error> {
    let req = Request::new(Method::POST, path).json(body);
    match pk {
        Some(pk) => cl.transport().confirmed(req, pk).await,
        None => cl.transport().json(req).await,
    }
}

/// A sign-in on node `i` with `pk` whose one passkey assertion also approves `then`: the
/// session's answer, with what each follow-up answered.
async fn sign_in_approving(
    c: &Cluster,
    i: usize,
    pk: &mut SoftAuthenticator,
    then: Value,
) -> Value {
    let client = c.client(i);
    let begin = client
        .transport()
        .json(Request::new(Method::POST, "auth/passkey/login/begin").json(json!({ "then": then })))
        .await
        .unwrap();
    assert_eq!(begin["options"]["userVerification"], "required", "{begin}");
    let challenge =
        calimero_identity::from_b64url(begin["options"]["challenge"].as_str().unwrap()).unwrap();
    let assertion = pk.get(&challenge);
    let finish = json!({ "challengeId": begin["challengeId"], "assertion": assertion });
    client
        .transport()
        .json(Request::new(Method::POST, "auth/passkey/login/finish").json(finish))
        .await
        .unwrap()
}

/// One passkey prompt signs in and approves the host a release declares, in an existing
/// organization or in one the sign-in makes; a member without MANAGE_PACKAGE gets the
/// session and a refused approval.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn one_sign_in_prompt_approves_the_outbound_host() {
    let (c, alice, mut pk) = outbound_cluster().await;
    let org = home_org(&alice).await;
    let approve = |mut item: Value| {
        item["package"] = json!(PACKAGE);
        item["prefixes"] = json!([PREFIX]);
        json!([{ "approveOutbound": item }])
    };

    let s = sign_in_approving(&c, 1, &mut pk, approve(json!({ "org": org }))).await;
    assert!(s["sessionToken"].is_string(), "{s}");
    assert_eq!(
        s["then"][0]["result"]["approval"]["prefixes"],
        json!([PREFIX]),
        "{s}"
    );
    let o = get(&alice, &format!("orgs/{org}")).await;
    assert!(
        !o["outboundApprovals"].as_object().unwrap().is_empty(),
        "{o}"
    );

    let s = sign_in_approving(&c, 2, &mut pk, approve(json!({ "newOrg": "acme-tools" }))).await;
    let made = s["then"][0]["org"].as_str().unwrap().to_owned();
    assert_eq!(
        s["then"][0]["result"]["approval"]["prefixes"],
        json!([PREFIX]),
        "{s}"
    );
    let o = get(&alice, &format!("orgs/{made}")).await;
    assert_eq!(o["name"], "acme-tools", "{o}");
    assert!(
        !o["outboundApprovals"].as_object().unwrap().is_empty(),
        "{o}"
    );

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
    let s = sign_in_approving(&c, 0, &mut bob_pk, approve(json!({ "org": org }))).await;
    assert!(s["sessionToken"].is_string(), "{s}");
    assert!(
        s["then"][0]["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("MANAGE_PACKAGE")),
        "{s}"
    );
}

/// Begin answers a challenge for a package the node does not have, as for one it has, so an
/// unauthenticated caller learns nothing of what is installed; the follow-up is refused after.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_sign_in_judges_its_package_only_once_signed_in() {
    let (c, alice, mut pk) = outbound_cluster().await;
    let org = home_org(&alice).await;
    let then = json!([{ "approveOutbound": {
        "org": org, "package": "com.calimero.not-installed", "prefixes": [PREFIX],
    } }]);

    let s = sign_in_approving(&c, 0, &mut pk, then).await;
    assert!(s["sessionToken"].is_string(), "{s}");
    assert_eq!(s["then"][0]["error"]["status"], 404, "{s}");
    let o = get(&alice, &format!("orgs/{org}")).await;
    assert!(
        o["outboundApprovals"].as_object().unwrap().is_empty(),
        "{o}"
    );
}

/// On a node behind the system log the follow-up is answered `503`, not that there is no such package.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_sign_in_on_a_node_behind_calls_no_package_unknown() {
    let c = Cluster::start(3).await;
    let node = |i: usize| &c.nodes[i].as_ref().unwrap().node;
    let behind = (1..3)
        .find(|i| !node(*i).system.status().is_leader)
        .unwrap();
    let (alice, mut pk) = signed_up(&c, behind, "alice").await;
    let org = home_org(&alice).await;
    // Its sign-in writes no counter, which would wait for the held log.
    pk.stop_counting();
    let then = json!([{ "approveOutbound": {
        "org": org, "package": "com.calimero.not-installed", "prefixes": [PREFIX],
    } }]);
    let dir = &node(behind).config.data_dir;
    let root = calimero_node::node::SYSTEM_GROUP;
    calimero_log::testing::hold_apply(dir, root);
    let _bob = signed_up(&c, 0, "bob").await;
    let s = sign_in_approving(&c, behind, &mut pk, then).await;
    calimero_log::testing::release_apply(dir, root);
    assert!(s["sessionToken"].is_string(), "{s}");
    assert_eq!(s["then"][0]["error"]["status"], 503, "{s}");
}

async fn get(cl: &Client, path: &str) -> Value {
    cl.transport()
        .json(Request::new(Method::GET, path))
        .await
        .unwrap()
}

/// The reproduction: an app whose organization approved its host sends to it; with the
/// organization's egress off the same request is refused `EgressOff`, the approval still
/// recorded, and the organization approves nothing new. A plain member cannot turn egress
/// off, and nobody turns it back on outside the consent page.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn egress_off_refuses_an_approved_host_whatever_the_approval() {
    let (c, alice, mut pk, org, app) = approved_app().await;

    // On (the default): the approved request goes out.
    let got = enrich(&alice, &app, "acme").await.unwrap();
    assert!(got.starts_with("200 "), "{got}");

    // A plain member may not change the switch.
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
    let e = post(
        &bob,
        &format!("orgs/{org}/egress"),
        json!({ "egress": false }),
        Some(&mut bob_pk),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code(), Some("FORBIDDEN"), "{e}");

    // The owner turns it off, with her passkey.
    let off = post(
        &alice,
        &format!("orgs/{org}/egress"),
        json!({ "egress": false }),
        Some(&mut pk),
    )
    .await
    .unwrap();
    assert_eq!(off["orgEgressOff"], true, "{off}");

    // The same approved request is refused now, on every replica the action may run on.
    let refused = enrich(&alice, &app, "beta").await.unwrap_err();
    assert_plain_reason(&refused, "EgressOff: its organization turned egress off");

    // The approval is still recorded, and stays overridden; a new one is refused.
    let o = get(&alice, &format!("orgs/{org}")).await;
    assert_eq!(o["egressOff"], true, "{o}");
    assert!(
        !o["outboundApprovals"].as_object().unwrap().is_empty(),
        "{o}"
    );
    let e = alice
        .orgs()
        .outbound_approval(
            &org,
            PACKAGE,
            Some(typed(json!("manifest"))),
            Some(true),
            Some(&mut pk),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("EGRESS_OFF"), "{e}");
    let refused = enrich(&alice, &app, "gamma").await.unwrap_err();
    assert!(refused.contains("EgressOff"), "{refused}");

    // The capability card says so.
    let card = get(&alice, &format!("apps/{app}/egress")).await;
    assert_eq!(card["egress"], "off", "{card}");
    assert_eq!(card["offBy"], "organization", "{card}");
    assert_eq!(
        card["summary"],
        "This app cannot send data outside the cluster: its egress is off."
    );
    assert_eq!(card["destinations"], json!([PREFIX]), "{card}");

    // Turning it back on is the consent page's alone, even for the owner.
    let e = post(
        &alice,
        &format!("orgs/{org}/egress"),
        json!({ "egress": true }),
        Some(&mut pk),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code(), Some("CONSENT_PAGE_REQUIRED"), "{e}");
}

/// One instance's switch: off, that instance sends nothing while the organization's
/// others still may. Turning it back on is a red change on the consent page, which takes
/// the person's passkey step-up there; then the instance sends again.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_instances_egress_is_turned_off_and_back_on_only_on_the_page() {
    let (c, alice, mut pk, org, app) = approved_app().await;

    let off = post(
        &alice,
        &format!("apps/{app}/egress"),
        json!({ "egress": false }),
        Some(&mut pk),
    )
    .await
    .unwrap();
    assert_eq!(
        (off["app"].as_str(), &off["orgEgressOff"]),
        (Some(app.as_str()), &json!(false))
    );
    let refused = enrich(&alice, &app, "acme").await.unwrap_err();
    assert_plain_reason(&refused, "EgressOff: the instance turned egress off");
    let card = get(&alice, &format!("apps/{app}/egress")).await;
    assert_eq!(
        (&card["egress"], &card["offBy"]),
        (&json!("off"), &json!("instance"))
    );
    // The organization's own switch is still on.
    assert_eq!(
        get(&alice, &format!("orgs/{org}")).await["egressOff"],
        false
    );

    // On again: asked from the page, shown as red, and the page's approve asks for the
    // passkey (412) before anything changes.
    let made = post(
        &alice,
        "consent/requests",
        json!({
            "kind": "setEgress",
            "subject": { "org": org, "app": app, "egress": true },
            "returnTo": format!("{ORIGIN}/settings"),
        }),
        None,
    )
    .await
    .unwrap();
    let page = Page::new(made["url"].as_str().unwrap());
    let model = page.model().await;
    assert_eq!(model["kind"], "setEgress", "{model}");
    assert_eq!(model["egress"]["class"], "red", "{model}");
    assert_eq!(model["attention"][0]["flag"], "egressOn", "{model}");
    assert_eq!(
        model["attention"][0]["items"],
        json!(["echo.outbound.test"]),
        "{model}"
    );
    let (code, asked) = page.post("approve", json!({})).await;
    assert_eq!(code, 412, "{asked}");
    assert_eq!(asked["error"], "CONFIRM_REQUIRED");
    assert_eq!(
        get(&alice, &format!("apps/{app}/egress")).await["egress"],
        "off",
        "nothing changed before the passkey"
    );
    let mut page_key = SoftAuthenticator::with_key(&pk, "localhost", &origin(&c.urls[0]));
    let ((code, done), args) = page.approve(&c, &mut page_key).await;
    assert_eq!(code, 200, "{done}");
    assert_eq!(
        args,
        json!({ "app": app, "egress": true, "__method": "__set_egress" })
    );
    let got = enrich(&alice, &app, "beta").await.unwrap();
    assert!(got.starts_with("200 "), "{got}");
}

/// A package the operator manages is the operator's alone to enable, in every organization:
/// once it manages the package, the organization's own approval no longer lets its instance
/// call out, and an owner's approval is refused `403 OPERATOR_MANAGED` on every path (the
/// route, the consent page, a sign-in's follow-up). The operator's cluster-wide approval, though
/// owners hold outbound approvals here, lets an instance in any of the owner's organizations
/// call out; an organization's egress switch still turns its own instance off.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn only_the_operator_enables_a_package_it_manages_in_every_organization() {
    let (c, alice, mut pk, org, app) = approved_app().await;
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[7; 32]);
    let signer = calimero_bundle::derive_signer_id_did_key(publisher.verifying_key().as_bytes());
    let other = alice
        .orgs()
        .create("other org", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]
        .as_str()
        .unwrap()
        .to_owned();
    let elsewhere = alice
        .apps()
        .create(typed(
            json!({ "name": "kv", "package": PACKAGE, "org": other }),
        ))
        .await
        .map(wire)
        .unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();
    let not_approved = |refused: &str| {
        assert!(
            refused.contains("AwaitingApproval") || refused.contains("NotApproved"),
            "{refused}"
        );
    };
    let got = enrich(&alice, &app, "a").await.unwrap();
    assert!(got.starts_with("200 "), "{got}");
    not_approved(&enrich(&alice, &elsewhere, "a").await.unwrap_err());

    // The operator manages it, signed; owners still hold outbound approvals here.
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let ops_post = async |path: &str, body: Value| {
        ops.transport()
            .approved(
                Request::new(Method::POST, path).json(body),
                None,
                Some(&crate::common::operator_sign),
            )
            .await
    };
    let e = ops_post("ops/outbound", json!({ "package": PACKAGE }))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("FORBIDDEN"), "not managed yet: {e}");
    let managed = ops_post(
        "ops/managed-packages",
        json!({ "package": PACKAGE, "signer": signer }),
    )
    .await
    .unwrap();
    assert_eq!(
        managed,
        json!({ "managedPackages": { PACKAGE: signer } }),
        "{managed}"
    );
    let listed = ops
        .transport()
        .json(Request::new(Method::GET, "ops/managed-packages"))
        .await
        .unwrap();
    assert_eq!(
        listed,
        json!({ "items": [{ "package": PACKAGE, "signer": signer }], "next": null })
    );

    // The organization's approval no longer reaches its instance.
    not_approved(&enrich(&alice, &app, "b").await.unwrap_err());

    // No owner approves it: the route, the consent page and a sign-in's follow-up.
    let e = alice
        .orgs()
        .outbound_approval(
            &org,
            PACKAGE,
            Some(typed(json!("manifest"))),
            Some(true),
            Some(&mut pk),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("OPERATOR_MANAGED"), "{e}");
    assert!(
        matches!(e, calimero_client::Error::Api { status: 403, .. }),
        "{e}"
    );
    let e = alice
        .consent()
        .page_create(typed(json!({
            "kind": "outbound",
            "scope": "account",
            "subject": { "package": PACKAGE, "prefixes": [PREFIX] },
            "returnTo": format!("{ORIGIN}/back"),
        })))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("OPERATOR_MANAGED"), "{e}");
    let then =
        json!([{ "approveOutbound": { "org": org, "package": PACKAGE, "prefixes": [PREFIX] } }]);
    let s = sign_in_approving(&c, 1, &mut pk, then).await;
    assert!(s["sessionToken"].is_string(), "{s}");
    assert_eq!(s["then"][0]["error"]["error"], "OPERATOR_MANAGED", "{s}");

    // The operator's approval: an instance in each organization calls out.
    let approved = ops_post("ops/outbound", json!({ "package": PACKAGE }))
        .await
        .unwrap();
    assert_eq!(
        approved["approval"]["prefixes"],
        json!([PREFIX]),
        "{approved}"
    );
    for (instance, key) in [(&app, "c"), (&elsewhere, "c")] {
        let got = enrich(&alice, instance, key).await.unwrap();
        assert!(got.starts_with("200 "), "{got}");
    }

    // An organization's egress switch still turns its own instance off, and no other.
    let _off = post(
        &alice,
        &format!("orgs/{other}/egress"),
        json!({ "egress": false }),
        Some(&mut pk),
    )
    .await
    .unwrap();
    let refused = enrich(&alice, &elsewhere, "d").await.unwrap_err();
    assert!(refused.contains("EgressOff"), "{refused}");
    let got = enrich(&alice, &app, "d").await.unwrap();
    assert!(got.starts_with("200 "), "{got}");
}
