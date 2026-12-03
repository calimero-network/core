//! The registry route: one GET against the node's own configured base.

use std::net::Ipv4Addr;
use std::sync::Arc;

use async_trait::async_trait;
use eyre::bail;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::{Client, StatusCode, Url};
use tracing::info;
use url::Host;

use crate::registry::RegistryCoords;
use crate::source::{AppRequest, AppSource};

const TOTAL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300); // generous for large bundles, bounded against a slowloris host
const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15); // connect timeout for an artifact fetch
/// Maximum size of a fetched application artifact; bounds memory against a hostile or lying `Content-Length`.
const MAX_ARTIFACT_BYTES: u64 = 512 * 1024 * 1024;
const MAX_REFUSAL_BYTES: u64 = 16 * 1024; // a refusal's body, read only for its JSON `error`

/// The one artifact client. An artifact lives at its coordinates on the one
/// configured registry, so a redirect is refused rather than followed to
/// wherever a server names - which is the whole of this client's SSRF surface.
/// Its TLS offers X25519MLKEM768 first (`calimero_utils_tls`).
fn registry_client() -> reqwest::Result<reqwest::Client> {
    calimero_utils_tls::http_client()
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(TOTAL_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
}

/// Read an HTTP response body into memory, enforcing a hard byte cap so a
/// missing or lying `Content-Length` can't grow the buffer without bound.
async fn read_body_capped(mut response: reqwest::Response, max: u64) -> eyre::Result<Vec<u8>> {
    let mut buf = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        // `> max` means a body of exactly `max` bytes is accepted (`max` is an
        // inclusive limit) while anything larger is rejected before it is
        // buffered — the running total never exceeds `max`.
        if buf.len() as u64 + chunk.len() as u64 > max {
            bail!("application artifact exceeded size limit of {max} bytes");
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

/// Whether `url` names this machine or a private network: `localhost`, or an IP
/// literal that is loopback, private, unique-local or link-local. A bare hostname
/// other than `localhost` cannot be classified without resolving it, so it is not.
fn is_local_or_private(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(ip)) => is_local_or_private_v4(ip),
        Some(Host::Ipv6(ip)) => match ip.to_ipv4_mapped() {
            Some(mapped) => is_local_or_private_v4(mapped),
            None => ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local(),
        },
        None => false,
    }
}

fn is_local_or_private_v4(ip: Ipv4Addr) -> bool {
    ip.is_loopback() || ip.is_private() || ip.is_link_local()
}

/// A registry answer that is neither the artifact nor `404`, as its status.
#[derive(Debug)]
pub struct RegistryStatus {
    pub status: StatusCode,
    pub url: Url,
    /// The `error` of a JSON body `{ "error": ... }`, when the registry sent one.
    pub error: Option<String>,
}

#[derive(serde::Deserialize)]
struct Refusal {
    error: String,
}

impl std::fmt::Display for RegistryStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let url = calimero_primitives::utils::loggable_url(&self.url);
        write!(f, "registry returned HTTP {} for {url}", self.status)
    }
}

impl std::error::Error for RegistryStatus {}

/// The node's own configured registry, addressed by `package@version`.
#[derive(Clone, Debug)]
pub struct HttpRegistry {
    base: Url,
    client: Client,
    headers: HeaderMap,
}

impl HttpRegistry {
    /// The scheme and host are `base`'s and never vary per fetch, so they are
    /// checked here. Plain http is accepted only for a local or private host.
    pub fn new(base: Url) -> eyre::Result<Self> {
        if !matches!(base.scheme(), "http" | "https") {
            bail!(
                "unsupported registry URL scheme '{}'; only http and https are allowed",
                base.scheme()
            );
        }
        if base.scheme() == "http" && !is_local_or_private(&base) {
            bail!(
                "registry URL {base} uses plain http; use https, or an http address on \
                 localhost or a private network"
            );
        }
        Ok(Self {
            base,
            client: registry_client()?,
            headers: HeaderMap::new(),
        })
    }

    /// Sends `name: value` with every fetch.
    pub fn with_header(mut self, name: &'static str, value: &str) -> eyre::Result<Self> {
        let _prev = self
            .headers
            .insert(HeaderName::from_static(name), HeaderValue::from_str(value)?);
        Ok(self)
    }
}

#[async_trait]
impl AppSource for HttpRegistry {
    async fn fetch(&self, req: &AppRequest<'_>) -> eyre::Result<Option<Arc<[u8]>>> {
        // Unaddressable is a rejection, not an absence: reporting it as
        // "nothing published" would describe a fetch that never ran.
        let coords = RegistryCoords::new(req.package, req.version);
        let Some(url) = coords.artifact_url(&self.base) else {
            if self.base.cannot_be_a_base() {
                bail!("[registry] base_url {} cannot address artifacts", self.base);
            }
            bail!(
                "registry coordinates {}@{} cannot address an artifact",
                req.package,
                req.version
            );
        };
        info!(
            url = %calimero_primitives::utils::loggable_url(&url),
            application_id = ?req.application_id,
            "fetching application from registry"
        );

        // No host guard beyond the plain-http check in `new`: `url` is this node's own
        // configured base, which is routinely private or air-gapped.
        let response = self
            .client
            .get(url.clone())
            .headers(self.headers.clone())
            .send()
            .await?;
        if response.status() == StatusCode::NOT_FOUND {
            // Not published here yet, which the caller retries - not a fault.
            return Ok(None);
        }
        if !response.status().is_success() {
            let status = response.status();
            let error = read_body_capped(response, MAX_REFUSAL_BYTES)
                .await
                .ok()
                .and_then(|b| serde_json::from_slice::<Refusal>(&b).ok())
                .map(|r| r.error);
            return Err(RegistryStatus { status, url, error }.into());
        }
        let bytes = read_body_capped(response, MAX_ARTIFACT_BYTES).await?;
        Ok(Some(bytes.into()))
    }
}
