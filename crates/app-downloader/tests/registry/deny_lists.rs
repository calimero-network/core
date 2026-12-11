//! `HttpRegistry::deny_lists`: every signer's list from `GET {base}/api/deny-list`,
//! handed back as served; any other answer is a fault.

use calimero_app_downloader::{HttpRegistry, RegistryStatus};
use reqwest::StatusCode;
use url::Url;

use crate::server::{answer_once, response};

fn registry(base: Url) -> HttpRegistry {
    HttpRegistry::new(base).expect("a loopback base is accepted")
}

#[tokio::test]
async fn returns_each_list_as_served_from_the_deny_list_route() {
    let body = br#"{"lists":[{"kind":"calimero.registry.deny-list","sequence":3},{"sequence":1}]}"#;
    let (base, server) = answer_once(response("200 OK", &[], body)).await;
    let base = base.join("prefix/").expect("a path on the base");

    let lists = registry(base).deny_lists().await.expect("served");
    let request = server.await.expect("served");

    assert_eq!(lists.len(), 2);
    assert_eq!(lists[0]["sequence"], 3);
    assert!(
        request.starts_with("get /prefix/api/deny-list "),
        "{request}"
    );
}

/// A registry without the route answers `404`: that is no list, a fault, never an
/// empty one, so a node keeps what it verified before.
#[tokio::test]
async fn a_404_is_a_fault_not_an_empty_list() {
    let (base, server) = answer_once(response("404 Not Found", &[], b"")).await;

    let err = registry(base)
        .deny_lists()
        .await
        .expect_err("a 404 is a fault");
    let _request = server.await;

    let status = err.downcast_ref::<RegistryStatus>().expect("a status");
    assert_eq!(status.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn an_answer_of_another_shape_is_a_fault() {
    let (base, server) = answer_once(response("200 OK", &[], br#"[]"#)).await;

    let _err = registry(base)
        .deny_lists()
        .await
        .expect_err("not {lists: [...]}");
    let _request = server.await;
}
