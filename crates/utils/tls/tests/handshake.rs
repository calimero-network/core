//! What the shared client configuration negotiates with servers that have
//! ML-KEM and servers that do not.

#![allow(
    clippy::unwrap_used,
    reason = "a test's panic is its report; clippy.toml exempts #[test] fns, not their helpers"
)]

use calimero_utils_tls::testing::{
    offered_groups, Server, CLASSICAL, FIRST_OFFERED, HYBRID, NIST_ONLY,
};
use calimero_utils_tls::{client_config, http_client, http_client_with, web_roots_and};

/// The group `server` negotiated with a client trusting its CA.
async fn negotiated(server: &Server) -> String {
    let roots = web_roots_and(std::slice::from_ref(&server.root)).unwrap();
    let client = http_client_with(client_config(roots))
        .no_proxy()
        .build()
        .unwrap();
    let response = client.get(server.url()).send().await.unwrap();
    assert!(response.status().is_success());
    response.text().await.unwrap()
}

#[tokio::test]
async fn a_server_with_ml_kem_negotiates_x25519mlkem768() {
    let server = Server::start(HYBRID).await;
    assert_eq!(negotiated(&server).await, "X25519MLKEM768");
}

#[tokio::test]
async fn a_classical_server_still_connects_over_x25519() {
    let server = Server::start(CLASSICAL).await;
    assert_eq!(negotiated(&server).await, "X25519");
}

#[tokio::test]
async fn a_server_with_only_nist_curves_connects_over_p256() {
    let server = Server::start(NIST_ONLY).await;
    assert_eq!(negotiated(&server).await, "secp256r1");
}

#[tokio::test]
async fn the_web_roots_alone_refuse_a_private_ca() {
    let server = Server::start(HYBRID).await;
    let client = http_client().no_proxy().build().unwrap();
    assert!(client.get(server.url()).send().await.is_err());
}

#[tokio::test]
async fn the_hello_offers_the_hybrid_group_first() {
    let (addr, offered) = offered_groups().await;
    let client = http_client().no_proxy().build().unwrap();
    let _refused = client
        .get(format!("https://127.0.0.1:{}/", addr.port()))
        .send()
        .await;
    assert_eq!(offered.await.unwrap().first(), Some(&FIRST_OFFERED));
}
