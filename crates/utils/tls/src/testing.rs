//! DEV/TEST ONLY: TLS servers on loopback that report the key exchange a
//! client offered or negotiated, so each crate can prove its own clients go
//! through [`crate::http_client`].

use std::net::SocketAddr;
use std::sync::Arc;

use rcgen::{BasicConstraints, CertificateParams, IsCa, KeyPair};
use rustls::crypto::aws_lc_rs::kx_group;
use rustls::crypto::{CryptoProvider, SupportedKxGroup};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::server::Acceptor;
use rustls::NamedGroup;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio_rustls::{LazyConfigAcceptor, TlsAcceptor};

/// The groups a server with ML-KEM offers, hybrid first.
pub const HYBRID: &[&dyn SupportedKxGroup] = &[kx_group::X25519MLKEM768, kx_group::X25519];

/// The groups a server without ML-KEM offers.
pub const CLASSICAL: &[&dyn SupportedKxGroup] = &[kx_group::X25519];

/// A server with only the NIST curves, which the client's hello carries no
/// share for, so it is asked again (a `HelloRetryRequest`).
pub const NIST_ONLY: &[&dyn SupportedKxGroup] = &[kx_group::SECP256R1, kx_group::SECP384R1];

/// An HTTPS server on `127.0.0.1` (named `localhost` and `127.0.0.1` in its
/// certificate) under a CA of its own, answering every request with `200` and
/// the name of the key exchange group the connection negotiated, such as
/// `X25519MLKEM768`.
pub struct Server {
    pub addr: SocketAddr,
    /// The CA its certificate chains to; a client trusts it as an extra root.
    pub root: CertificateDer<'static>,
    /// [`Self::root`] in PEM.
    pub root_pem: String,
}

impl Server {
    /// Starts the server on the current tokio runtime, offering `groups`.
    ///
    /// # Panics
    ///
    /// The certificate cannot be made or the port cannot be bound.
    pub async fn start(groups: &[&'static dyn SupportedKxGroup]) -> Self {
        let mut ca_params = CertificateParams::new(Vec::<String>::new()).expect("CA params");
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let ca_key = KeyPair::generate().expect("CA key");
        let ca = ca_params.self_signed(&ca_key).expect("CA certificate");
        let leaf_key = KeyPair::generate().expect("leaf key");
        let leaf = CertificateParams::new(vec!["localhost".to_owned(), "127.0.0.1".to_owned()])
            .expect("leaf params")
            .signed_by(&leaf_key, &ca, &ca_key)
            .expect("leaf certificate");

        let provider = CryptoProvider {
            kx_groups: groups.to_vec(),
            ..rustls::crypto::aws_lc_rs::default_provider()
        };
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(provider))
            .with_safe_default_protocol_versions()
            .expect("TLS versions")
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from(leaf.der().to_vec())],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_key.serialize_der())),
            )
            .expect("server certificate");
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local address");
        drop(tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                drop(tokio::spawn(async move {
                    let Ok(mut tls) = acceptor.accept(tcp).await else {
                        return;
                    };
                    let group = tls
                        .get_ref()
                        .1
                        .negotiated_key_exchange_group()
                        .map(|group| format!("{:?}", group.name()))
                        .unwrap_or_default();
                    let mut buf = [0_u8; 8192];
                    let _read = tls.read(&mut buf).await;
                    let response = format!(
                        "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{group}",
                        group.len()
                    );
                    let _written = tls.write_all(response.as_bytes()).await;
                    let _closed = tls.shutdown().await;
                }));
            }
        }));
        Self {
            addr,
            root: CertificateDer::from(ca.der().to_vec()),
            root_pem: ca.pem(),
        }
    }

    /// `https://localhost:{port}/`.
    pub fn url(&self) -> String {
        format!("https://localhost:{}/", self.addr.port())
    }
}

/// A listener on `127.0.0.1` that reads the first TLS hello sent to it and
/// closes the connection: for a client that trusts the web roots alone, which
/// no local server can chain to. Answers the address and the groups the hello
/// offered, in the client's order.
///
/// # Panics
///
/// The port cannot be bound.
pub async fn offered_groups() -> (SocketAddr, oneshot::Receiver<Vec<NamedGroup>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local address");
    let (tx, rx) = oneshot::channel();
    drop(tokio::spawn(async move {
        let Ok((tcp, _)) = listener.accept().await else {
            return;
        };
        let Ok(start) = LazyConfigAcceptor::new(Acceptor::default(), tcp).await else {
            return;
        };
        let groups = start
            .client_hello()
            .named_groups()
            .map(<[NamedGroup]>::to_vec)
            .unwrap_or_default();
        let _sent = tx.send(groups);
    }));
    (addr, rx)
}

/// The group a hybrid-first client offers first.
pub const FIRST_OFFERED: NamedGroup = NamedGroup::X25519MLKEM768;
