//! A client's idempotency key never starts with the prefix the node gives a page session's keys,
//! so no console key can equal a page's saved answer.

use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_key_in_the_page_namespace_is_refused_on_every_surface() {
    let mut w = open_with(true, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    set(&mut w, true).await;
    let (page, console) = member_on_page(&mut w).await;
    for (who, client) in [("page", &page), ("console", &console)] {
        let reserved = |e: calimero_client::Error, via: &str| {
            assert_eq!(
                code(&e),
                (400, "RESERVED_IDEMPOTENCY_KEY".to_owned()),
                "{who} {via}: {e}"
            );
        };
        let args = Some(json!({ "id": w.file }));
        let got = client
            .apps()
            .call(&w.app, "touchFile", args, Some("page:x"), None)
            .await;
        reserved(got.expect_err("a call"), "call");
        let got = client
            .call_with_body(&w.app, "putBody", &json!({}), Some("page:x"), vec![1; 8])
            .await;
        reserved(got.expect_err("a body call"), "body call");
    }
    assert!(log(&w).await.is_empty(), "nothing ran");
}
