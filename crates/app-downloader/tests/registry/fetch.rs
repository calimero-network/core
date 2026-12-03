//! `HttpRegistry::fetch`: bytes, `Ok(None)` for not published, `Err` for every
//! other answer.

use calimero_app_downloader::{HttpRegistry, RegistryStatus};
use reqwest::StatusCode;
use url::Url;

use crate::server::{answer_once, response, ARTIFACT_PATH, PACKAGE, VERSION};

fn registry(base: Url) -> HttpRegistry {
    HttpRegistry::new(base).expect("a loopback base is accepted")
}

#[tokio::test]
async fn returns_the_artifact_bytes_verbatim_from_the_artifact_path() {
    let bundle = b"a bundle, verbatim";
    let (base, server) = answer_once(response("200 OK", &[], bundle)).await;

    let fetched = registry(base)
        .fetch(PACKAGE, VERSION)
        .await
        .expect("a served artifact is not a fault");
    let request = server.await.expect("served");

    assert_eq!(fetched.as_deref(), Some(bundle.as_slice()));
    assert!(
        request.starts_with(&format!("get {} ", ARTIFACT_PATH.to_lowercase())),
        "{request}"
    );
}

/// Not published there is an answer, not a fault.
#[tokio::test]
async fn a_404_is_none() {
    let (base, server) = answer_once(response("404 Not Found", &[], b"")).await;

    let fetched = registry(base)
        .fetch(PACKAGE, VERSION)
        .await
        .expect("a 404 is not a fault");
    let _request = server.await;

    assert!(fetched.is_none());
}

/// The node reads the status and the JSON `error` to decide what to tell the
/// installer, so both must survive inside the report.
#[tokio::test]
async fn another_status_is_a_registry_status_with_the_refusal_error() {
    let body = br#"{"error":"account_not_linked"}"#;
    let (base, server) = answer_once(response("403 Forbidden", &[], body)).await;

    let err = registry(base)
        .fetch(PACKAGE, VERSION)
        .await
        .expect_err("a 403 is a fault");
    let _request = server.await;

    let status = err
        .downcast_ref::<RegistryStatus>()
        .expect("the report carries the status");
    assert_eq!(status.status, StatusCode::FORBIDDEN);
    assert_eq!(status.error.as_deref(), Some("account_not_linked"));
}

/// Following a redirect would let the server choose the next host this node
/// dials; it is reported as its status instead.
#[tokio::test]
async fn a_redirect_is_refused_not_followed() {
    let location = ["location: http://127.0.0.1:1/evil"];
    let (base, server) = answer_once(response("302 Found", &location, b"")).await;

    let err = registry(base)
        .fetch(PACKAGE, VERSION)
        .await
        .expect_err("a redirect is refused");
    let _request = server.await;

    let status = err.downcast_ref::<RegistryStatus>().expect("a status");
    assert_eq!(status.status, StatusCode::FOUND);
}

/// A header the caller adds goes with the fetch; a base without userinfo
/// sends no credential.
#[tokio::test]
async fn sends_the_headers_it_was_given_and_no_credential() {
    let (base, server) = answer_once(response("200 OK", &[], b"")).await;

    let _fetched = registry(base)
        .with_header("x-calimero-install-account", "acc1")
        .expect("a valid header")
        .fetch(PACKAGE, VERSION)
        .await
        .expect("served");
    let request = server.await.expect("captured");

    assert!(
        request.contains("x-calimero-install-account: acc1"),
        "{request}"
    );
    assert!(!request.contains("authorization"), "{request}");
}

/// Unaddressable coordinates are a caller bug: refused before any request
/// (the base below has nothing listening) and never reported as absent.
#[tokio::test]
async fn unaddressable_coordinates_are_refused_before_dialling() {
    let nowhere: Url = "http://127.0.0.1:1/".parse().expect("valid url");

    let err = registry(nowhere)
        .fetch(PACKAGE, "1.0.0/../../secret")
        .await
        .expect_err("an unaddressable coordinate is a fault");

    assert!(
        err.to_string().contains("1.0.0/../../secret"),
        "the error names the coordinate, got: {err}"
    );
}

/// The registry client's TLS offers the hybrid post-quantum key exchange
/// first, so an artifact fetched today stays closed to whoever later breaks
/// X25519.
#[tokio::test]
async fn the_registry_client_offers_x25519mlkem768_first() {
    let (addr, offered) = calimero_utils_tls::testing::offered_groups().await;
    let base: Url = format!("https://127.0.0.1:{}/", addr.port())
        .parse()
        .unwrap();
    let _refused = registry(base).fetch(PACKAGE, VERSION).await;
    assert_eq!(
        offered.await.unwrap().first(),
        Some(&calimero_utils_tls::testing::FIRST_OFFERED)
    );
}
