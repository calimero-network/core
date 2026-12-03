//! The TLS every HTTPS client in this workspace speaks: rustls on aws-lc-rs,
//! offering the hybrid post-quantum key exchange `X25519MLKEM768` first, then
//! `X25519`, `P-256` and `P-384` for a server without it.
//!
//! reqwest's built-in rustls runs on ring, which has no ML-KEM, so a client it
//! builds itself agrees its session keys over X25519 alone: whoever records the
//! connection today can read it once X25519 falls. Every client starts at
//! [`http_client`] or [`http_client_with`] instead; clippy refuses
//! `reqwest::Client::new`, `reqwest::Client::builder` and `reqwest::get`
//! elsewhere (`disallowed-methods` in the root `clippy.toml` and
//! `crates/node/clippy.toml`).
//!
//! Spec: [Post-quantum TLS](https://calimero-network.github.io/core/protocol/encryption/#post-quantum-tls)
//!
//! Guide: `crates/utils/AGENTS.md`.

use std::sync::Arc;

use rustls::crypto::aws_lc_rs::{default_provider, kx_group};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::{self, PemObject};
pub use rustls::pki_types::{CertificateDer, PrivateKeyDer};
pub use rustls::{ClientConfig, RootCertStore};

#[cfg(feature = "testing")]
pub mod testing;

/// The cryptography every client's TLS runs on: aws-lc-rs, its key exchanges
/// hybrid first. A server with `X25519MLKEM768` negotiates it; one without
/// negotiates `X25519` from the same hello (rustls sends an X25519 share beside
/// the hybrid one), and one with only the NIST curves asks again for `P-256`.
pub fn provider() -> CryptoProvider {
    CryptoProvider {
        kx_groups: vec![
            kx_group::X25519MLKEM768,
            kx_group::X25519,
            kx_group::SECP256R1,
            kx_group::SECP384R1,
        ],
        ..default_provider()
    }
}

/// The Mozilla root set, the one reqwest's `rustls-tls` builds in.
pub fn web_roots() -> RootCertStore {
    RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    }
}

/// The web roots and `extra` beside them; `extra` never replaces them.
///
/// # Errors
///
/// A certificate in `extra` is not usable as a trust anchor.
pub fn web_roots_and(extra: &[CertificateDer<'static>]) -> Result<RootCertStore, rustls::Error> {
    let mut roots = web_roots();
    for root in extra {
        roots.add(root.clone())?;
    }
    Ok(roots)
}

/// The certificates of a PEM bundle, in order; text between them is skipped.
///
/// # Errors
///
/// A PEM block that is not well-formed.
pub fn pem_certificates(pem: &[u8]) -> Result<Vec<CertificateDer<'static>>, pem::Error> {
    CertificateDer::pem_slice_iter(pem).collect()
}

/// A client configuration on [`provider`] that trusts `roots`, presents no
/// client certificate and speaks TLS 1.2 and 1.3 and HTTP/1.1.
pub fn client_config(roots: RootCertStore) -> ClientConfig {
    finish(builder(roots).with_no_client_auth())
}

/// [`client_config`] presenting the client certificate `chain` with `key`.
///
/// # Errors
///
/// `key` is not a key aws-lc-rs can sign with, or does not match `chain`.
pub fn client_config_with_identity(
    roots: RootCertStore,
    chain: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
) -> Result<ClientConfig, rustls::Error> {
    Ok(finish(builder(roots).with_client_auth_cert(chain, key)?))
}

fn builder(
    roots: RootCertStore,
) -> rustls::ConfigBuilder<ClientConfig, rustls::client::WantsClientCert> {
    ClientConfig::builder_with_provider(Arc::new(provider()))
        .with_safe_default_protocol_versions()
        // SAFETY: guaranteed by aws-lc-rs' default provider, whose cipher
        // suites cover TLS 1.2 and 1.3.
        .expect("aws-lc-rs supports TLS 1.2 and 1.3")
        .with_root_certificates(roots)
}

/// The ALPN reqwest offers with its HTTP/2 feature off, as it does here.
fn finish(mut config: ClientConfig) -> ClientConfig {
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    config
}

/// A reqwest client builder whose TLS is [`client_config`] over the web roots.
/// Everything else (timeouts, proxies, redirects, resolvers) is set on it as on
/// `reqwest::Client::builder()`; TLS settings on it (`add_root_certificate`,
/// `identity`, `tls_built_in_root_certs`) are ignored: give the roots and the
/// identity to [`http_client_with`] instead.
pub fn http_client() -> reqwest::ClientBuilder {
    http_client_with(client_config(web_roots()))
}

/// A reqwest client builder whose TLS is `config`, which should come from
/// [`client_config`] or [`client_config_with_identity`].
#[expect(
    clippy::disallowed_methods,
    reason = "the one place a reqwest client starts; it takes this crate's TLS"
)]
pub fn http_client_with(config: ClientConfig) -> reqwest::ClientBuilder {
    reqwest::Client::builder().use_preconfigured_tls(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hybrid_group_is_offered_first() {
        let names: Vec<_> = provider().kx_groups.iter().map(|g| g.name()).collect();
        assert_eq!(
            names,
            [
                rustls::NamedGroup::X25519MLKEM768,
                rustls::NamedGroup::X25519,
                rustls::NamedGroup::secp256r1,
                rustls::NamedGroup::secp384r1,
            ]
        );
    }

    #[test]
    fn reqwest_takes_the_configuration() {
        let _client = http_client().build().unwrap();
    }

    #[test]
    fn extra_roots_add_to_the_web_roots() {
        let web = web_roots().len();
        assert!(web > 100);
        assert_eq!(web_roots_and(&[]).unwrap().len(), web);
        assert!(web_roots_and(&[CertificateDer::from(vec![1, 2, 3])]).is_err());
    }

    #[test]
    fn a_pem_bundle_is_read_in_order() {
        assert!(pem_certificates(b"no certificate here\n")
            .unwrap()
            .is_empty());
        let broken = b"-----BEGIN CERTIFICATE-----\n!!!\n-----END CERTIFICATE-----\n";
        assert!(pem_certificates(broken).is_err());
    }
}
