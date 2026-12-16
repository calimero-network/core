//! [`HttpRegistry`]: one GET against the operator's configured registry.

use std::sync::Arc;
use std::time::Duration;

use calimero_primitives::utils::loggable_url;
use eyre::bail;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::redirect::Policy;
use reqwest::{Client, Response, StatusCode};
use serde::Deserialize;
use tracing::info;
use url::Url;

use crate::status::RegistryStatus;
use crate::{artifact, base};

/// Time allowed to open the connection.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Time allowed for the whole fetch: generous for a large bundle, but bounded
/// against a host that trickles bytes forever.
const TOTAL_TIMEOUT: Duration = Duration::from_secs(300);
/// Largest artifact accepted, enforced while reading whatever
/// `Content-Length` claims.
const MAX_ARTIFACT_BYTES: u64 = 512 * 1024 * 1024;
/// Largest refusal body read, only to find its JSON `error`.
const MAX_REFUSAL_BYTES: u64 = 16 * 1024;
/// Largest `GET /api/deny-list` answer read: room for many signers' lists at the
/// registry's 10 000 entries each.
const MAX_DENY_LISTS_BYTES: u64 = 16 * 1024 * 1024;
/// The registry's signed deny-list route, under the base.
const DENY_LIST_PATH: [&str; 2] = ["api", "deny-list"];

/// The operator's package registry, addressed by `package@version`.
#[derive(Clone, Debug)]
pub struct HttpRegistry {
    base: Url,
    client: Client,
    headers: HeaderMap,
}

impl HttpRegistry {
    /// Checks `base` once, since every fetch goes to it: `https`, or plain
    /// `http` on localhost or a private network.
    ///
    /// The client follows no redirect. An artifact lives at its coordinates on
    /// this registry, so a redirect has nowhere legitimate to point, and
    /// following one would let the server pick the next host this node dials.
    pub fn new(base: Url) -> eyre::Result<Self> {
        base::check(&base)?;
        let client = Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(TOTAL_TIMEOUT)
            .redirect(Policy::none())
            .build()?;
        Ok(Self {
            base,
            client,
            headers: HeaderMap::new(),
        })
    }

    /// Sends `name: value` with every fetch.
    pub fn with_header(mut self, name: &'static str, value: &str) -> eyre::Result<Self> {
        let _previous = self
            .headers
            .insert(HeaderName::from_static(name), HeaderValue::from_str(value)?);
        Ok(self)
    }

    /// The unverified `.mpk` bytes of `package@version`.
    ///
    /// - `Ok(Some(bytes))`: the registry served it.
    /// - `Ok(None)`: the registry answered `404`; it does not publish it.
    /// - `Err`: anything else. Another status is a [`RegistryStatus`] inside
    ///   the report; coordinates that cannot address an artifact are refused
    ///   before any request, never reported as absent.
    pub async fn fetch(&self, package: &str, version: &str) -> eyre::Result<Option<Arc<[u8]>>> {
        let url = artifact::url(&self.base, package, version)?;
        info!(url = %loggable_url(&url), "fetching application from registry");

        let response = self
            .client
            .get(url.clone())
            .headers(self.headers.clone())
            .send()
            .await?;

        match response.status() {
            StatusCode::NOT_FOUND => Ok(None),
            status if status.is_success() => Ok(Some(
                read_capped(response, MAX_ARTIFACT_BYTES).await?.into(),
            )),
            status => {
                let error = refusal_error(response).await;
                Err(RegistryStatus { status, url, error }.into())
            }
        }
    }

    /// Every signer's deny-list the registry serves (`GET {base}/api/deny-list`),
    /// each document exactly as served and **unverified**: the node checks each
    /// signature, its signer and its sequence (`calimero_bundle::verify_deny_list`).
    ///
    /// - `Ok(lists)`: a `2xx` answer `{ "lists": [...] }`.
    /// - `Err`: anything else, a status as a [`RegistryStatus`] inside the report
    ///   (a `404` too: a registry that has the route always answers it).
    pub async fn deny_lists(&self) -> eyre::Result<Vec<serde_json::Value>> {
        let mut url = self.base.clone();
        {
            let mut segments = url
                .path_segments_mut()
                .map_err(|()| eyre::eyre!("registry base cannot address its deny-list"))?;
            let _ = segments.pop_if_empty().extend(DENY_LIST_PATH);
        }
        let response = self
            .client
            .get(url.clone())
            .headers(self.headers.clone())
            .send()
            .await?;
        let status = response.status();
        if !status.is_success() {
            let error = refusal_error(response).await;
            return Err(RegistryStatus { status, url, error }.into());
        }
        let body = read_capped(response, MAX_DENY_LISTS_BYTES).await?;
        let answer: DenyLists = serde_json::from_slice(&body).map_err(|e| {
            eyre::eyre!("registry deny-list answer is not {{\"lists\": [...]}}: {e}")
        })?;
        Ok(answer.lists)
    }
}

/// `GET /api/deny-list`'s answer.
#[derive(Deserialize)]
struct DenyLists {
    lists: Vec<serde_json::Value>,
}

/// The body of a refusal, as `{ "error": "..." }`.
#[derive(Deserialize)]
struct Refusal {
    error: String,
}

/// The `error` field of a refusal's JSON body, if it has one.
async fn refusal_error(response: Response) -> Option<String> {
    let body = read_capped(response, MAX_REFUSAL_BYTES).await.ok()?;
    serde_json::from_slice::<Refusal>(&body)
        .ok()
        .map(|r| r.error)
}

/// Reads the whole body, failing as soon as it would exceed `max` bytes
/// (a body of exactly `max` bytes is accepted).
async fn read_capped(mut response: Response, max: u64) -> eyre::Result<Vec<u8>> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if (body.len() + chunk.len()) as u64 > max {
            bail!("registry response exceeded the size limit of {max} bytes");
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}
