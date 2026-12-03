//! The roots a client trusts for TLS on top of the built-in public ones
//! (`ca_bundle`): for nodes whose certificates come from a private or staging
//! CA, such as Let's Encrypt's staging roots on a non-production cluster.
//!
//! Every HTTP client the bindings build takes them: each node's sealed channel
//! (and its attestation fetch), a leader a `421 NOT_LEADER` names, and the
//! node directory (`Client.connect`). The roots are added, never substituted:
//! the public roots stay trusted. Core's own `calimero_client::Client` (the
//! event streams, `attestation()`, `verify_app_cluster`) builds its HTTP
//! client inside core and still trusts the public roots only.

use calimero_utils_tls::CertificateDer;
use pyo3::exceptions::PyValueError;
use pyo3::PyErr;

/// The extra roots; none is today's behaviour.
#[derive(Clone, Default)]
pub(crate) struct ExtraRoots(Vec<CertificateDer<'static>>);

impl ExtraRoots {
    /// The roots in the PEM file at `path`, none without one. A file that
    /// cannot be read is the `OSError` its failure stands for
    /// (`FileNotFoundError`, `PermissionError`); one with no certificate, or
    /// one that is not a usable root, `ValueError`. Both name the path.
    pub(crate) fn load(path: Option<&str>) -> Result<Self, PyErr> {
        let Some(path) = path else {
            return Ok(Self::default());
        };
        let pem = std::fs::read(path).map_err(|e| {
            PyErr::from(std::io::Error::new(
                e.kind(),
                format!("ca_bundle {path}: {e}"),
            ))
        })?;
        Self::from_pem(&pem)
            .map_err(|why| PyValueError::new_err(format!("ca_bundle {path}: {why}")))
    }

    /// The roots in a PEM bundle (comments and text between the certificates
    /// are skipped), each checked as a trust anchor.
    pub(crate) fn from_pem(pem: &[u8]) -> Result<Self, String> {
        let certs = calimero_utils_tls::pem_certificates(pem)
            .map_err(|e| format!("not a PEM bundle: {e}"))?;
        if certs.is_empty() {
            return Err("holds no PEM certificate".to_owned());
        }
        let _checked = calimero_utils_tls::web_roots_and(&certs)
            .map_err(|e| format!("a certificate in it is not a usable root: {e}"))?;
        Ok(Self(certs))
    }

    /// A client builder trusting the built-in roots and these, whose TLS
    /// offers the hybrid post-quantum key exchange `X25519MLKEM768` first
    /// ([Post-quantum TLS](https://calimero-network.github.io/core/protocol/encryption/#post-quantum-tls)).
    pub(crate) fn builder(&self) -> reqwest::ClientBuilder {
        let roots = calimero_utils_tls::web_roots_and(&self.0)
            // SAFETY: guaranteed by `from_pem`, which checked each root, the
            // one way roots get here.
            .expect("the extra roots were checked when loaded");
        calimero_utils_tls::http_client_with(calimero_utils_tls::client_config(roots))
    }

    /// How many roots were added.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn none_is_no_extra_root() {
        assert_eq!(ExtraRoots::load(None).map(|r| r.len()).ok(), Some(0));
    }

    #[test]
    fn text_with_no_certificate_is_refused() {
        let err = ExtraRoots::from_pem(b"not a certificate\n").err().unwrap();
        assert!(err.contains("no PEM certificate"), "{err}");
    }

    /// A node behind a private CA is reached over the hybrid key exchange,
    /// and one without ML-KEM over X25519.
    #[tokio::test]
    async fn a_node_is_reached_over_x25519mlkem768_or_else_x25519() {
        use calimero_utils_tls::testing::{Server, CLASSICAL, HYBRID};

        for (offered, expected) in [(HYBRID, "X25519MLKEM768"), (CLASSICAL, "X25519")] {
            let server = Server::start(offered).await;
            let roots = ExtraRoots::from_pem(server.root_pem.as_bytes()).unwrap();
            let client = roots.builder().no_proxy().build().unwrap();
            let answer = client.get(server.url()).send().await.unwrap();
            assert_eq!(answer.text().await.unwrap(), expected);
        }
    }

    #[test]
    fn a_broken_certificate_is_refused() {
        let pem = b"-----BEGIN CERTIFICATE-----\nAAAAAAAAAAAA\n-----END CERTIFICATE-----\n";
        assert!(ExtraRoots::from_pem(pem).is_err());
    }
}
