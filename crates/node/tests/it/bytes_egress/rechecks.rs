//! A call's egress is judged again after its entry commits: what closed or changed between the
//! run and the answer withholds the answer.

use super::*;

/// Parks the answer of `client`'s call after it committed, runs `between`,
/// then lets it go and returns what the caller got.
#[allow(clippy::result_large_err, reason = "the client's own error type")]
async fn answered_after(
    w: &mut World,
    client: Client,
    between: impl AsyncFnOnce(&mut World),
) -> Result<Value, calimero_client::Error> {
    let call = parked_call(w, &Arc::new(client), ("touchFile", None)).await;
    between(w).await;
    hold_answers(w, false);
    call.await.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_non_members_call_whose_egress_closed_after_its_run_is_not_answered() {
    let mut w = open(true).await;
    set(&mut w, true).await;
    let carol = w.carol.swap_remove(0);
    let got = answered_after(&mut w, carol, async |w| set(w, false).await).await;
    let e = got.expect_err("the answer is withheld");
    assert_eq!(code(&e), (404, "NOT_FOUND".to_owned()), "{e}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_members_call_whose_member_was_removed_after_its_run_is_not_answered() {
    let mut w = open(true).await;
    set(&mut w, true).await;
    let bob = std::mem::replace(&mut w.bob, w.c.client(1));
    let got = answered_after(&mut w, bob, async |w| {
        let _ok = w
            .alice
            .orgs()
            .remove_member(&w.org, &w.bob_id, Some(&mut w.alice_pk))
            .await
            .unwrap();
    })
    .await;
    let e = got.expect_err("no row was written for him, so no answer");
    assert_eq!(code(&e), (404, "NOT_FOUND".to_owned()), "{e}");
    assert!(log(&w).await.is_empty());
}

/// A guest the grants admitted at the run, and who left the list before the answer, is outside
/// by then: its call carries no row, so the answer is withheld.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_guests_call_whose_guest_was_removed_after_its_run_is_not_answered() {
    let mut w = open_inside(true).await;
    let (gus, _pk, gus_id) = guest(&mut w, "gus").await;
    with_grants(&mut w, json!([{ "kind": "account", "account": gus_id }])).await;
    set(&mut w, true).await;
    let got = answered_after(&mut w, gus, async |w| {
        hold_mirrors(&w.c, true);
        let _ok = (w.alice.apps())
            .access(&w.app, typed(json!([])))
            .await
            .unwrap();
    })
    .await;
    hold_mirrors(&w.c, false);
    let e = got.expect_err("an outsider by the answer, with no row");
    assert_eq!(code(&e), (404, "NOT_FOUND".to_owned()), "{e}");
    assert!(log(&w).await.is_empty());
}
