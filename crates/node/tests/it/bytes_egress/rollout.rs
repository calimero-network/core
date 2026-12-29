//! A rolling upgrade: a joint export waits for the cluster version that brings joint accounts.

use super::*;

const BEFORE: &str = "1.0.0"; // a cluster version before joint accounts

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_joint_export_waits_for_the_cluster_version() {
    let w = open_with(true, |cfg| {
        calimero_node::testing::advertise_cluster_version(&cfg.public_url, Some(BEFORE));
    })
    .await;
    for path in ["export".to_owned(), format!("export/{}", "a".repeat(64))] {
        let req = Request::new(Method::POST, format!("apps/{}/{path}", w.app))
            .json(json!({ "jointAccount": "any" }));
        let sent = w.bob.transport().json(req).await;
        let e = sent.expect_err("a joint export, before a passkey is asked for");
        assert_eq!(
            code(&e),
            (409, "FEATURE_NOT_ACTIVE".to_owned()),
            "{path}: {e}"
        );
    }
}
