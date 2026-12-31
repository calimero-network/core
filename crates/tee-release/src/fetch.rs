//! Download a signed release asset and verify it before handing it back.
//!
//! An asset is fetched as three files from the release, `<asset>`,
//! `<asset>.sig` and `<asset>.bundle.json`, and only returned once
//! `sigstore_verify` accepts them. Every HTTP answer falls in one of three
//! classes:
//!
//! | Answer | Class | What the caller sees |
//! | --- | --- | --- |
//! | 2xx | found | the body, once verified |
//! | 404 on the asset itself | not published | an error, or `Ok(None)` from [`fetch_verified_asset_if_published`] |
//! | 5xx, 408, 425, 429, a rate-limited 403, a network error | transient | retried, then [`ReleaseUnreachable`] |
//! | anything else, or a 404 on `.sig`/`.bundle.json` | refused | an error, never retried |

use std::time::Duration;

use eyre::{bail, eyre, Result as EyreResult};
use reqwest::header::{HeaderMap, RETRY_AFTER};
use reqwest::{Client, ClientBuilder, StatusCode};
use tracing::warn;

use crate::sigstore_verify::{verify_signed_asset, WorkflowIdentity};

#[cfg(test)]
mod tests;

/// Where every mero-tee release asset is downloaded from.
pub const MERO_TEE_RELEASE_BASE: &str =
    "https://github.com/calimero-network/mero-tee/releases/download";

/// Attempts per asset, including the first.
const FETCH_ATTEMPTS: usize = 3;
/// The first retry waits this long; each later one doubles it.
const FETCH_BASE_BACKOFF: Duration = Duration::from_millis(250);
/// No retry waits longer than this.
const FETCH_MAX_BACKOFF: Duration = Duration::from_secs(60);
/// Split across a host's addresses, so a silent one is passed over for the next.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// One request, from connecting to reading the body.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// The release host could not be reached (5xx, 408, 425, 429, a rate-limited
/// 403, network) after every retry, or the Sigstore trust root could not be
/// fetched. Unlike a 404 or a bad signature, this says nothing about the
/// release, so a caller may treat it as "try later" rather than "refused".
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct ReleaseUnreachable(pub String);

/// Fetch `asset` from release `tag` together with its `.sig` and
/// `.bundle.json`, verify it was signed by `identity`, and return its body.
///
/// Transient failures are retried with backoff; a 404 or any other client
/// error is final, and so is a failed verification, because a bad signature
/// does not become good.
pub async fn fetch_verified_asset(
    tag: &str,
    asset: &str,
    identity: &WorkflowIdentity,
) -> EyreResult<String> {
    match fetch_signed(&http_client()?, MERO_TEE_RELEASE_BASE, tag, asset).await? {
        Signed::Published(signed) => signed.verify(tag, asset, identity).await,
        Signed::NotPublished(error) => bail!("{error}"),
    }
}

/// [`fetch_verified_asset`], except that a release which does not publish
/// `asset` at all (a 404 on the asset itself) is `Ok(None)` rather than an
/// error, so a caller can fall back to another asset.
///
/// Only the asset's own 404 means "not published". A published asset whose
/// `.sig` or `.bundle.json` is missing is still an error: it is a broken
/// release, not a reason to try a different file.
pub async fn fetch_verified_asset_if_published(
    tag: &str,
    asset: &str,
    identity: &WorkflowIdentity,
) -> EyreResult<Option<String>> {
    match fetch_signed(&http_client()?, MERO_TEE_RELEASE_BASE, tag, asset).await? {
        Signed::Published(signed) => signed.verify(tag, asset, identity).await.map(Some),
        Signed::NotPublished(_) => Ok(None),
    }
}

fn http_client_builder() -> ClientBuilder {
    Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(REQUEST_TIMEOUT)
        .user_agent("merod/1.0")
}

fn http_client() -> EyreResult<Client> {
    http_client_builder()
        .build()
        .map_err(|e| eyre!("Failed to create HTTP client: {e}"))
}

/// What a release holds under an asset's name.
enum Signed {
    /// The asset with its signature and bundle, not yet verified.
    Published(SignedFiles),
    /// The asset itself answered 404; carries that error.
    NotPublished(String),
}

/// An asset with its detached signature and Sigstore bundle, not yet verified.
struct SignedFiles {
    body: String,
    signature: String,
    bundle: String,
}

impl SignedFiles {
    /// The body, once its signature and bundle verify under `identity`.
    async fn verify(
        self,
        tag: &str,
        asset: &str,
        identity: &WorkflowIdentity,
    ) -> EyreResult<String> {
        verify_signed_asset(
            self.body.as_bytes(),
            &self.signature,
            &self.bundle,
            identity,
        )
        .await
        .map_err(|e| {
            if e.is::<ReleaseUnreachable>() {
                return e;
            }
            eyre!("{asset} from {tag} failed signature verification: {e}")
        })?;
        Ok(self.body)
    }
}

/// Why one attempt at the three files failed.
enum AttemptFailed {
    /// Worth retrying: the host was busy, rate limiting or unreachable.
    Transient(String),
    /// Final: retrying would get the same answer.
    Refused(String),
}

/// Download `asset`, `asset.sig` and `asset.bundle.json` from `base`/`tag`,
/// retrying the whole set on a transient failure.
async fn fetch_signed(client: &Client, base: &str, tag: &str, asset: &str) -> EyreResult<Signed> {
    let mut attempt = 1;
    loop {
        match fetch_signed_once(client, base, tag, asset).await {
            Ok(signed) => return Ok(signed),
            Err(AttemptFailed::Refused(error)) => bail!("{error}"),
            Err(AttemptFailed::Transient(error)) if attempt >= FETCH_ATTEMPTS => {
                return Err(ReleaseUnreachable(error).into());
            }
            Err(AttemptFailed::Transient(error)) => {
                warn!(attempt, attempts = FETCH_ATTEMPTS, %error, "transient release asset fetch failure, retrying");
                tokio::time::sleep(fetch_backoff(attempt)).await;
                attempt += 1;
            }
        }
    }
}

/// One attempt at the three files. A 404 on the asset itself is an answer
/// ([`Signed::NotPublished`]); on its signature or bundle it is a refusal.
async fn fetch_signed_once(
    client: &Client,
    base: &str,
    tag: &str,
    asset: &str,
) -> Result<Signed, AttemptFailed> {
    let get = |name: String| async move {
        let url = format!("{base}/{tag}/{name}");
        get_file(client, &url, &name).await
    };

    let body = match get(asset.to_owned()).await {
        Answer::NotFound(error) => return Ok(Signed::NotPublished(error)),
        answer => answer.into_body()?,
    };
    let signature = get(format!("{asset}.sig")).await.into_body()?;
    let bundle = get(format!("{asset}.bundle.json")).await.into_body()?;

    Ok(Signed::Published(SignedFiles {
        body,
        signature,
        bundle,
    }))
}

/// How the release host answered for one file.
enum Answer {
    Found(String),
    NotFound(String),
    Transient(String),
    Refused(String),
}

impl Answer {
    /// The body, or why there is none; a 404 counts as a refusal here.
    fn into_body(self) -> Result<String, AttemptFailed> {
        match self {
            Self::Found(body) => Ok(body),
            Self::Transient(error) => Err(AttemptFailed::Transient(error)),
            Self::NotFound(error) | Self::Refused(error) => Err(AttemptFailed::Refused(error)),
        }
    }
}

/// GET one file and classify the answer.
async fn get_file(client: &Client, url: &str, name: &str) -> Answer {
    let response = match client.get(url).send().await {
        Ok(response) => response,
        Err(err) if err.is_connect() => return Answer::Transient(cannot_connect(name, &err)),
        Err(err) => return Answer::Transient(format!("Failed to fetch {name}: {err}")),
    };

    let status = response.status();
    if status.is_success() {
        return match response.text().await {
            Ok(body) => Answer::Found(body),
            Err(err) => Answer::Transient(format!("Failed to read {name} response body: {err}")),
        };
    }

    let transient = is_transient(status, response.headers());
    let body = response.text().await.unwrap_or_default();
    let error = format!("Failed to fetch {name}: {status} {url} {body}");
    if status == StatusCode::NOT_FOUND {
        Answer::NotFound(error)
    } else if transient {
        Answer::Transient(error)
    } else {
        Answer::Refused(error)
    }
}

/// What to check when no connection could be made. After a redirect the error
/// still names the first URL, so the message covers the second host too.
fn cannot_connect(name: &str, err: &reqwest::Error) -> String {
    let host = err
        .url()
        .and_then(|url| url.host_str())
        .unwrap_or("the release host");
    let mut cause: &dyn std::error::Error = err;
    while let Some(source) = cause.source() {
        cause = source;
    }
    format!(
        "Failed to fetch {name}: could not connect to {host}, or to the host it redirects \
         downloads to (GitHub uses *.githubusercontent.com). Check that your network, firewall \
         and DNS allow both, then try again ({cause})"
    )
}

/// Statuses a healthy host answers while busy or rate limiting. GitHub rate
/// limits with a 403 that carries `Retry-After` or `x-ratelimit-remaining: 0`;
/// a 403 without either is a real refusal.
fn is_transient(status: StatusCode, headers: &HeaderMap) -> bool {
    let rate_limited = status == StatusCode::FORBIDDEN
        && (headers.contains_key(RETRY_AFTER)
            || headers
                .get("x-ratelimit-remaining")
                .is_some_and(|remaining| remaining.as_bytes() == b"0"));
    status.is_server_error() || matches!(status.as_u16(), 408 | 425 | 429) || rate_limited
}

/// Backoff before retry `attempt` (1-based): [`FETCH_BASE_BACKOFF`] doubling,
/// capped at [`FETCH_MAX_BACKOFF`]. Saturates rather than overflowing for any
/// `attempt`.
fn fetch_backoff(attempt: usize) -> Duration {
    let doublings = u32::try_from(attempt.saturating_sub(1)).unwrap_or(u32::MAX);
    let factor = 1_u32.checked_shl(doublings).unwrap_or(u32::MAX);
    FETCH_BASE_BACKOFF
        .saturating_mul(factor)
        .min(FETCH_MAX_BACKOFF)
}
