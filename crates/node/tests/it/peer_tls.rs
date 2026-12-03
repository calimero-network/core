//! `--tls-extra-roots`: a peer whose certificate chains to a CA outside the web
//! roots (the Let's Encrypt staging CA on a test cluster) is refused by the
//! peer client as built before, and reached once that CA is an extra root;
//! either way the peer client offers the hybrid post-quantum key exchange
//! first and still reaches a peer without it.

use calimero_node::peer_tls::{load_extra_roots, peer_client};
use calimero_utils_tls::testing::{Server, CLASSICAL, HYBRID};

fn write_pem(dir: &tempfile::TempDir, name: &str, pem: &str) -> std::path::PathBuf {
    let path = dir.path().join(name);
    std::fs::write(&path, pem).unwrap();
    path
}

#[tokio::test]
async fn a_peer_under_an_extra_root_is_refused_without_it_and_reached_with_it() {
    let server = Server::start(HYBRID).await;
    let dir = tempfile::tempdir().unwrap();

    let web_roots_only = peer_client(&[]).unwrap().no_proxy().build().unwrap();
    let refused = web_roots_only.get(server.url()).send().await;
    assert!(
        refused.is_err(),
        "a CA outside the web roots must not be trusted by default"
    );

    let roots = load_extra_roots(&write_pem(&dir, "roots.pem", &server.root_pem)).unwrap();
    assert_eq!(roots.len(), 1);
    let with_root = peer_client(&roots).unwrap().no_proxy().build().unwrap();
    let answer = with_root.get(server.url()).send().await.unwrap();
    assert_eq!(answer.status(), 200);
    assert_eq!(answer.text().await.unwrap(), "X25519MLKEM768");
}

#[tokio::test]
async fn a_peer_without_ml_kem_is_reached_over_x25519() {
    let server = Server::start(CLASSICAL).await;
    let client = peer_client(std::slice::from_ref(&server.root))
        .unwrap()
        .no_proxy()
        .build()
        .unwrap();
    let answer = client.get(server.url()).send().await.unwrap();
    assert_eq!(answer.text().await.unwrap(), "X25519");
}

#[test]
fn an_extra_roots_file_without_a_certificate_stops_the_node() {
    let dir = tempfile::tempdir().unwrap();
    let empty = write_pem(&dir, "empty.pem", "");
    let err = load_extra_roots(&empty).unwrap_err().to_string();
    assert!(err.contains("holds no certificate"), "{err}");

    let not_pem = write_pem(&dir, "notes.txt", "these are not certificates\n");
    let err = load_extra_roots(&not_pem).unwrap_err().to_string();
    assert!(err.contains("holds no certificate"), "{err}");

    let missing = dir.path().join("missing.pem");
    let err = load_extra_roots(&missing).unwrap_err().to_string();
    assert!(err.contains("cannot read"), "{err}");

    let broken = write_pem(
        &dir,
        "broken.pem",
        "-----BEGIN CERTIFICATE-----\nnot base64 at all!\n-----END CERTIFICATE-----\n",
    );
    assert!(load_extra_roots(&broken).is_err());
}
