//! `fetch_signed` against a local axum server: which answers mean "not
//! published", "unreachable" and "refused". Nothing here reaches GitHub.

use std::collections::HashMap;
use std::time::Duration;

use axum::extract::Path;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::get;
use axum::Router;
use reqwest::Client;
use tokio::net::TcpListener;

use super::{fetch_backoff, fetch_signed, ReleaseUnreachable, Signed, FETCH_MAX_BACKOFF};

/// Serve `app` on a free local port; returns its base URL and a client that
/// bypasses any proxy.
async fn serve(app: Router) -> (String, Client) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listener should bind");
    let base = format!("http://{}", listener.local_addr().expect("local addr"));
    drop(tokio::spawn(async move {
        axum::serve(listener, app).await.expect("test server runs");
    }));
    (base, client())
}

fn client() -> Client {
    calimero_utils_tls::http_client()
        .no_proxy()
        .build()
        .expect("client builds")
}

/// Serve `assets` (name -> body) under `/<tag>/`; anything else is a 404.
async fn release(assets: &[(&'static str, &'static str)]) -> (String, Client) {
    let assets: HashMap<_, _> = assets.iter().copied().collect();
    serve(Router::new().route(
        "/{tag}/{asset}",
        get(move |Path((_tag, asset)): Path<(String, String)>| {
            let body = assets.get(asset.as_str()).copied();
            async move { body.ok_or(StatusCode::NOT_FOUND) }
        }),
    ))
    .await
}

/// A host that answers every request with `status` and `headers`.
async fn answering(
    status: StatusCode,
    headers: &[(&'static str, &'static str)],
) -> (String, Client) {
    let mut map = HeaderMap::new();
    for (name, value) in headers {
        let _ = map.insert(*name, value.parse().expect("header value"));
    }
    serve(Router::new().fallback(move || {
        let map = map.clone();
        async move { (status, map) }
    }))
    .await
}

/// Fetch `policy.json` from release `v1` and expect an error.
async fn fetch_error(base: &str, client: &Client) -> eyre::Report {
    match fetch_signed(client, base, "v1", "policy.json").await {
        Ok(_) => panic!("the fetch should fail"),
        Err(err) => err,
    }
}

fn is_unreachable(err: &eyre::Report) -> bool {
    err.chain().any(|e| e.is::<ReleaseUnreachable>())
}

#[test]
fn fetch_backoff_grows_then_caps() {
    assert_eq!(fetch_backoff(1), Duration::from_millis(250));
    assert_eq!(fetch_backoff(2), Duration::from_millis(500));
    assert_eq!(fetch_backoff(4), Duration::from_secs(2));

    // 250ms * 128 = 32s is the last value under the cap; 250ms * 256 is over.
    assert_eq!(fetch_backoff(8), Duration::from_secs(32));
    assert_eq!(fetch_backoff(9), FETCH_MAX_BACKOFF);

    // Past the shift width of the multiplier, it saturates rather than panics.
    assert_eq!(fetch_backoff(33), FETCH_MAX_BACKOFF);
    assert_eq!(fetch_backoff(65), FETCH_MAX_BACKOFF);
    assert_eq!(fetch_backoff(usize::MAX), FETCH_MAX_BACKOFF);
}

#[tokio::test]
async fn an_asset_the_release_does_not_publish_is_not_an_error() {
    let (base, client) = release(&[]).await;
    let signed = fetch_signed(&client, &base, "v1", "policy.json")
        .await
        .expect("a 404 on the asset itself is an answer, not a failure");
    assert!(matches!(signed, Signed::NotPublished(_)));
}

#[tokio::test]
async fn a_published_asset_comes_back_with_its_signature_and_bundle() {
    let (base, client) = release(&[
        ("policy.json", "body"),
        ("policy.json.sig", "sig"),
        ("policy.json.bundle.json", "bundle"),
    ])
    .await;
    let Signed::Published(files) = fetch_signed(&client, &base, "v1", "policy.json")
        .await
        .expect("all three files are published")
    else {
        panic!("the asset is published");
    };
    assert_eq!(
        (
            files.body.as_str(),
            files.signature.as_str(),
            files.bundle.as_str()
        ),
        ("body", "sig", "bundle")
    );
}

#[tokio::test]
async fn a_published_asset_missing_its_signature_is_refused() {
    let (base, client) = release(&[
        ("policy.json", "body"),
        ("policy.json.bundle.json", "bundle"),
    ])
    .await;
    let err = fetch_error(&base, &client).await;
    assert!(err.to_string().contains("policy.json.sig"), "{err}");
    assert!(
        !is_unreachable(&err),
        "a broken release is not an outage: {err:#}"
    );
}

#[tokio::test]
async fn a_release_host_that_cannot_be_reached_is_unreachable() {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listener should bind");
    let base = format!("http://{}", listener.local_addr().expect("local addr"));
    drop(listener);

    let err = fetch_error(&base, &client()).await;
    assert!(is_unreachable(&err), "{err:#}");
}

#[tokio::test]
async fn a_busy_or_rate_limiting_host_is_unreachable() {
    let answers: [(StatusCode, &[(&str, &str)]); 5] = [
        (StatusCode::SERVICE_UNAVAILABLE, &[]),
        (StatusCode::REQUEST_TIMEOUT, &[]),
        (StatusCode::TOO_EARLY, &[]),
        (StatusCode::FORBIDDEN, &[("x-ratelimit-remaining", "0")]),
        (StatusCode::FORBIDDEN, &[("retry-after", "60")]),
    ];
    for (status, headers) in answers {
        let (base, client) = answering(status, headers).await;
        let err = fetch_error(&base, &client).await;
        assert!(is_unreachable(&err), "{status} {headers:?}: {err:#}");
    }
}

#[tokio::test]
async fn a_forbidden_that_is_not_a_rate_limit_is_refused() {
    let answers: [&[(&str, &str)]; 2] = [&[], &[("x-ratelimit-remaining", "4999")]];
    for headers in answers {
        let (base, client) = answering(StatusCode::FORBIDDEN, headers).await;
        let err = fetch_error(&base, &client).await;
        assert!(!is_unreachable(&err), "403 {headers:?}: {err:#}");
    }
}

/// The release client's TLS offers the hybrid post-quantum key exchange
/// first.
#[tokio::test]
async fn the_release_client_offers_x25519mlkem768_first() {
    let (addr, offered) = calimero_utils_tls::testing::offered_groups().await;
    let base = format!("https://127.0.0.1:{}", addr.port());
    let client = super::http_client().expect("client");
    let _refused = super::fetch_signed(&client, &base, "v1", "policy.json").await;
    assert_eq!(
        offered.await.expect("a hello").first(),
        Some(&calimero_utils_tls::testing::FIRST_OFFERED)
    );
}
