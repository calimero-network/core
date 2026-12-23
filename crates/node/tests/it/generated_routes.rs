//! The generated route layer (`calimero_client::routes`, from `docs/public/openapi.json`)
//! against an in-process node: a step-up route answered with the passkey given, an operator
//! route signed with the operator key, and a field whose `null` means
//! something other than its absence.

use crate::common;

use calimero_client::types::{OpsQuotasSetRequest, TeamJoin};
use calimero_sealed::file::StreamReader;
use common::{operator_sign, signed_up, Cluster};

/// `x-calimero-step-up`: without a passkey the node's `412` is the answer and nothing
/// changes; with one the generated method answers the challenge and the route runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_step_up_route_is_answered_with_the_passkey_given() {
    let c = Cluster::start(1).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let org = alice
        .orgs()
        .create("acme", None, None)
        .await
        .unwrap()
        .org_id;

    let refused = alice.orgs().delete(&org, None).await.unwrap_err();
    assert_eq!(refused.code(), Some("CONFIRM_REQUIRED"), "{refused:?}");
    assert_eq!(
        alice.orgs().get(&org, None, None).await.unwrap().name,
        "acme"
    );

    let _deleted = alice.orgs().delete(&org, Some(&mut pk)).await.unwrap();
    assert!(
        alice.orgs().get(&org, None, None).await.is_err(),
        "the org is gone"
    );
}

/// A step-up route that answers a byte stream (the whole-app export): without a passkey the
/// node's `412` is the answer; with one the generated method answers the challenge and returns
/// the stream, whose record carries the manifest.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_step_up_route_that_answers_a_stream_is_answered_with_the_passkey_given() {
    let mut w = crate::common::egress::open(false).await;

    let refused = w
        .alice
        .apps()
        .export_app(&w.app, None, None, None, None)
        .await
        .unwrap_err();
    assert_eq!(refused.code(), Some("CONFIRM_REQUIRED"), "{refused:?}");

    let bytes = w
        .alice
        .apps()
        .export_app(&w.app, None, None, None, Some(&mut w.alice_pk))
        .await
        .unwrap();
    let (mut reader, mut plain) = (StreamReader::new(), Vec::new());
    reader.push(&bytes, &mut plain).unwrap();
    let manifest = reader.record().and_then(|r| r.manifest.clone());
    assert_eq!(manifest.map(|m| m.app), Some(w.app.clone()));
    reader.finish().unwrap();
}

/// `x-calimero-operator`: without the operator's signer the node's `428` is the answer;
/// with it the generated method signs the statement the node names.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_operator_route_is_signed_with_the_operator_key() {
    let c = Cluster::start(1).await;
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let quotas = OpsQuotasSetRequest {
        max_concurrent_runs_per_org: Some(3),
        ..OpsQuotasSetRequest::default()
    };

    let refused = ops
        .ops()
        .quotas_set(quotas.clone(), None)
        .await
        .unwrap_err();
    assert_eq!(
        refused.code(),
        Some("OPERATOR_SIGNATURE_REQUIRED"),
        "{refused:?}"
    );

    let _set = ops
        .ops()
        .quotas_set(quotas, Some(&operator_sign))
        .await
        .unwrap();
    assert_eq!(
        ops.ops()
            .quotas_get()
            .await
            .unwrap()
            .max_concurrent_runs_per_org,
        3
    );
}

/// A field that may be absent or `null` (`Option<Option<T>>`): absent leaves a team where it
/// is, `null` moves it to the top of the organization.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_explicit_null_is_sent_and_an_absent_field_is_not() {
    let c = Cluster::start(1).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let org = alice
        .orgs()
        .create("acme", None, None)
        .await
        .unwrap()
        .org_id;
    let eng = alice
        .orgs()
        .team_create(&org, "eng", TeamJoin::Invite, None)
        .await
        .unwrap()
        .team_id;
    let web = alice
        .orgs()
        .team_create(&org, "web", TeamJoin::Invite, Some(&eng))
        .await
        .unwrap()
        .team_id;

    let _renamed = alice
        .orgs()
        .team_update(&org, &web, Some("frontend"), None, None, None)
        .await
        .unwrap();
    let team = alice.orgs().team_get(&org, &web).await.unwrap();
    assert_eq!(team.name, "frontend");
    assert_eq!(
        team.parent.as_deref(),
        Some(eng.as_str()),
        "absent: unchanged"
    );

    let _moved = alice
        .orgs()
        .team_update(&org, &web, None, None, Some(None), None)
        .await
        .unwrap();
    let team = alice.orgs().team_get(&org, &web).await.unwrap();
    assert_eq!(team.parent, None, "null: to the top");
}
