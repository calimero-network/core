//! Download a signed release asset and verify it before handing it back.

use eyre::{bail, Result as EyreResult};
use tracing::warn;

use crate::sigstore_verify::{verify_signed_asset, WorkflowIdentity};

/// Where every mero-tee release asset is downloaded from.
pub const MERO_TEE_RELEASE_BASE: &str =
    "https://github.com/calimero-network/mero-tee/releases/download";

const FETCH_RETRIES: usize = 3;
/// Upper bound on the exponential fetch backoff. Without it a large `attempt`
/// would saturate to `u64::MAX` milliseconds; this caps the wait at a practical
/// ceiling.
const FETCH_MAX_BACKOFF_MS: u64 = 60_000;

/// The release host could not be reached (5xx, 408, 425, 429, a rate-limited 403, network)
/// after every retry: unlike a 404 or a bad signature, this says nothing about the release.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct ReleaseUnreachable(pub String);

/// Fetch `asset` from release `tag` together with its `.sig` and
/// `.bundle.json`, verify it was signed by `identity`, and return its body.
///
/// Transient failures (5xx, 408, 425, 429, a rate-limited 403, network) are retried with
/// backoff; a 404 or any other client error is final, and so is a failed verification, which is
/// never retried because a bad signature does not become good.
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

/// The release fetch client; its TLS offers X25519MLKEM768 first
/// (`calimero_utils_tls`).
fn http_client() -> EyreResult<reqwest::Client> {
    calimero_utils_tls::http_client()
        .timeout(std::time::Duration::from_secs(30))
        .user_agent("merod/1.0")
        .build()
        .map_err(|e| eyre::eyre!("Failed to create HTTP client: {}", e))
}

/// An asset with its detached signature and Sigstore bundle, not yet verified.
struct SignedBodies {
    body: String,
    signature: String,
    bundle: String,
}

impl SignedBodies {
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
            eyre::eyre!("{asset} from {tag} failed signature verification: {e}")
        })?;
        Ok(self.body)
    }
}

enum Signed {
    Published(SignedBodies),
    /// The asset itself answered 404; carries the fetch error.
    NotPublished(String),
}

/// Download `asset`, `asset.sig` and `asset.bundle.json` from `base`/`tag`.
async fn fetch_signed(
    client: &reqwest::Client,
    base: &str,
    tag: &str,
    asset: &str,
) -> EyreResult<Signed> {
    let signature_name = format!("{asset}.sig");
    let bundle_name = format!("{asset}.bundle.json");
    let names = [asset, signature_name.as_str(), bundle_name.as_str()];

    let mut last_error = String::new();
    let mut unreachable = false;
    'attempts: for attempt in 1..=FETCH_RETRIES {
        let mut bodies = Vec::with_capacity(names.len());
        for (index, name) in names.into_iter().enumerate() {
            let url = format!("{base}/{tag}/{name}");
            match fetch_release_asset(client, &url, name).await {
                AssetFetchResult::Success(body) => bodies.push(body),
                AssetFetchResult::NotFound(error) if index == 0 => {
                    return Ok(Signed::NotPublished(error));
                }
                AssetFetchResult::Transient(error) => {
                    last_error = error;
                    unreachable = true;
                    if attempt < FETCH_RETRIES {
                        warn!(attempt, retries = FETCH_RETRIES, error = %last_error, "transient release asset fetch failure, retrying");
                        tokio::time::sleep(fetch_backoff(attempt)).await;
                        continue 'attempts;
                    }
                    break 'attempts;
                }
                AssetFetchResult::NotFound(error) | AssetFetchResult::Permanent(error) => {
                    last_error = error;
                    unreachable = false;
                    break 'attempts;
                }
            }
        }
        let [body, signature, bundle]: [String; 3] = bodies
            .try_into()
            .map_err(|_| eyre::eyre!("internal: expected three release asset bodies"))?;
        return Ok(Signed::Published(SignedBodies {
            body,
            signature,
            bundle,
        }));
    }

    if unreachable {
        return Err(ReleaseUnreachable(last_error).into());
    }
    bail!("{last_error}")
}

enum AssetFetchResult {
    Success(String),
    /// 404: the release has no such asset.
    NotFound(String),
    Transient(String),
    Permanent(String),
}

/// Statuses a healthy host answers while busy or rate limiting; GitHub limits with a 403.
fn is_transient(status: reqwest::StatusCode, headers: &reqwest::header::HeaderMap) -> bool {
    let rate_limited = status == reqwest::StatusCode::FORBIDDEN
        && (headers.contains_key(reqwest::header::RETRY_AFTER)
            || headers
                .get("x-ratelimit-remaining")
                .is_some_and(|remaining| remaining.as_bytes() == b"0"));
    status.is_server_error() || matches!(status.as_u16(), 408 | 425 | 429) || rate_limited
}

async fn fetch_release_asset(
    client: &reqwest::Client,
    url: &str,
    asset_name: &str,
) -> AssetFetchResult {
    match client.get(url).send().await {
        Ok(resp) if resp.status().is_success() => match resp.text().await {
            Ok(body) => AssetFetchResult::Success(body),
            Err(err) => AssetFetchResult::Transient(format!(
                "Failed to read {asset_name} response body: {err}"
            )),
        },
        Ok(resp) => {
            let status = resp.status();
            let transient = is_transient(status, resp.headers());
            let body = resp.text().await.unwrap_or_default();
            let error = format!("Failed to fetch {asset_name}: {status} {url} {body}");
            if status == reqwest::StatusCode::NOT_FOUND {
                AssetFetchResult::NotFound(error)
            } else if transient {
                AssetFetchResult::Transient(error)
            } else {
                AssetFetchResult::Permanent(error)
            }
        }
        Err(err) => AssetFetchResult::Transient(format!("Failed to fetch {asset_name}: {err}")),
    }
}

/// Backoff before retry `attempt` (1-based): 250ms doubling, capped.
pub fn fetch_backoff(attempt: usize) -> std::time::Duration {
    let exponent = u32::try_from(attempt).unwrap_or(u32::MAX).saturating_sub(1);
    // `1 << exponent` panics once `exponent >= 64` (attempts past ~64); fall back
    // to u64::MAX so the saturating_mul below just clamps to the max backoff.
    let factor = 1_u64.checked_shl(exponent).unwrap_or(u64::MAX);
    let millis = 250_u64.saturating_mul(factor).min(FETCH_MAX_BACKOFF_MS);
    std::time::Duration::from_millis(millis)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use axum::extract::Path;
    use axum::http::StatusCode;
    use axum::routing::get;

    use super::{
        fetch_backoff, fetch_signed, http_client, ReleaseUnreachable, Signed, FETCH_MAX_BACKOFF_MS,
    };

    #[test]
    fn fetch_backoff_grows_then_caps() {
        // The first attempts grow exponentially from the 250ms base.
        assert_eq!(fetch_backoff(1).as_millis(), 250);
        assert_eq!(fetch_backoff(2).as_millis(), 500);
        assert_eq!(fetch_backoff(4).as_millis(), 2000);

        // Attempt 8 (250 * 128 = 32s) is the last value under the 60s ceiling,
        // and attempt 9 (250 * 256 = 64s) is the first clamped to it.
        let cap = u128::from(FETCH_MAX_BACKOFF_MS);
        assert_eq!(fetch_backoff(8).as_millis(), 32_000);
        assert_eq!(fetch_backoff(9).as_millis(), cap);

        // Attempt 65 (exponent 64) is the u64 shift-width boundary where
        // `checked_shl` returns None; the guards must clamp it, not panic.
        assert_eq!(fetch_backoff(65).as_millis(), cap);
        assert_eq!(fetch_backoff(usize::MAX).as_millis(), cap);
    }

    /// The release client's TLS offers the hybrid post-quantum key exchange
    /// first.
    #[tokio::test]
    async fn the_release_client_offers_x25519mlkem768_first() {
        let (addr, offered) = calimero_utils_tls::testing::offered_groups().await;
        let base = format!("https://127.0.0.1:{}", addr.port());
        let client = http_client().expect("client");
        let _refused = fetch_signed(&client, &base, "v1", "policy.json").await;
        assert_eq!(
            offered.await.expect("a hello").first(),
            Some(&calimero_utils_tls::testing::FIRST_OFFERED)
        );
    }

    /// Serve `assets` (name -> body) under `/<tag>/`; anything else is a 404.
    async fn release_server(assets: &[(&'static str, &'static str)]) -> (String, reqwest::Client) {
        let assets: HashMap<&'static str, &'static str> = assets.iter().copied().collect();
        let app = axum::Router::new().route(
            "/{tag}/{asset}",
            get(move |Path((_tag, asset)): Path<(String, String)>| {
                let body = assets.get(asset.as_str()).copied();
                async move { body.ok_or(StatusCode::NOT_FOUND) }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("listener should bind");
        let addr = listener.local_addr().expect("listener should have an addr");
        drop(tokio::spawn(async move {
            axum::serve(listener, app)
                .await
                .expect("release test server should run");
        }));
        let client = calimero_utils_tls::http_client()
            .no_proxy()
            .build()
            .expect("client should build");
        (format!("http://{addr}"), client)
    }

    #[tokio::test]
    async fn an_asset_the_release_does_not_publish_is_not_an_error() {
        let (base, client) = release_server(&[]).await;
        let signed = fetch_signed(&client, &base, "v1", "policy.json")
            .await
            .expect("a 404 on the asset itself is an answer, not a failure");
        assert!(matches!(signed, Signed::NotPublished(_)));
    }

    #[tokio::test]
    async fn a_published_asset_comes_back_with_its_signature_and_bundle() {
        let (base, client) = release_server(&[
            ("policy.json", "body"),
            ("policy.json.sig", "sig"),
            ("policy.json.bundle.json", "bundle"),
        ])
        .await;
        let Signed::Published(signed) = fetch_signed(&client, &base, "v1", "policy.json")
            .await
            .expect("all three assets are published")
        else {
            panic!("the asset is published");
        };
        assert_eq!(
            (
                signed.body.as_str(),
                signed.signature.as_str(),
                signed.bundle.as_str()
            ),
            ("body", "sig", "bundle")
        );
    }

    #[tokio::test]
    async fn a_published_asset_missing_its_signature_is_an_error() {
        let (base, client) = release_server(&[
            ("policy.json", "body"),
            ("policy.json.bundle.json", "bundle"),
        ])
        .await;
        let err = fetch_signed(&client, &base, "v1", "policy.json")
            .await
            .err()
            .expect("a half-published asset is a broken release, not an absent one");
        assert!(err.to_string().contains("policy.json.sig"), "{err}");
        assert!(
            !err.chain().any(|e| e.is::<ReleaseUnreachable>()),
            "{err:#}"
        );
    }

    #[tokio::test]
    async fn a_release_host_that_cannot_be_reached_is_unreachable_not_refused() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("listener should bind");
        let base = format!("http://{}", listener.local_addr().expect("addr"));
        drop(listener);
        let client = calimero_utils_tls::http_client()
            .no_proxy()
            .build()
            .expect("client");
        let err = fetch_signed(&client, &base, "v1", "policy.json")
            .await
            .err()
            .expect("nothing listens");
        assert!(err.chain().any(|e| e.is::<ReleaseUnreachable>()), "{err:#}");
    }

    #[tokio::test]
    async fn a_release_host_answering_503_is_unreachable() {
        let app = axum::Router::new().fallback(|| async { StatusCode::SERVICE_UNAVAILABLE });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("listener should bind");
        let base = format!("http://{}", listener.local_addr().expect("addr"));
        drop(tokio::spawn(async move {
            axum::serve(listener, app).await.expect("server");
        }));
        let client = calimero_utils_tls::http_client()
            .no_proxy()
            .build()
            .expect("client");
        let err = fetch_signed(&client, &base, "v1", "policy.json")
            .await
            .err()
            .expect("503 every time");
        assert!(err.chain().any(|e| e.is::<ReleaseUnreachable>()), "{err:#}");
    }

    #[tokio::test]
    async fn a_client_error_on_the_asset_is_a_refusal_not_unreachable() {
        let app = axum::Router::new().fallback(|| async { StatusCode::FORBIDDEN });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("listener should bind");
        let base = format!("http://{}", listener.local_addr().expect("addr"));
        drop(tokio::spawn(async move {
            axum::serve(listener, app).await.expect("server");
        }));
        let client = calimero_utils_tls::http_client()
            .no_proxy()
            .build()
            .expect("client");
        let err = fetch_signed(&client, &base, "v1", "policy.json")
            .await
            .err()
            .expect("403 is final");
        assert!(
            !err.chain().any(|e| e.is::<ReleaseUnreachable>()),
            "{err:#}"
        );
    }

    #[tokio::test]
    async fn a_timeout_or_rate_limit_answer_is_unreachable_not_refused() {
        let answers: [(StatusCode, Option<(&str, &str)>); 4] = [
            (StatusCode::REQUEST_TIMEOUT, None),
            (StatusCode::from_u16(425).expect("425"), None),
            (StatusCode::FORBIDDEN, Some(("x-ratelimit-remaining", "0"))),
            (StatusCode::FORBIDDEN, Some(("retry-after", "60"))),
        ];
        for (status, header) in answers {
            let app = axum::Router::new().fallback(move || async move {
                let mut headers = axum::http::HeaderMap::new();
                if let Some((name, value)) = header {
                    let _prev = headers.insert(name, value.parse().expect("header value"));
                }
                (status, headers)
            });
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("listener should bind");
            let base = format!("http://{}", listener.local_addr().expect("addr"));
            drop(tokio::spawn(async move {
                axum::serve(listener, app).await.expect("server");
            }));
            let client = calimero_utils_tls::http_client()
                .no_proxy()
                .build()
                .expect("client");
            let err = fetch_signed(&client, &base, "v1", "policy.json")
                .await
                .err()
                .expect("answered every time");
            assert!(
                err.chain().any(|e| e.is::<ReleaseUnreachable>()),
                "{status} {header:?}: {err:#}"
            );
        }
    }

    #[tokio::test]
    async fn a_forbidden_with_quota_left_is_still_a_refusal() {
        let app = axum::Router::new()
            .fallback(|| async { (StatusCode::FORBIDDEN, [("x-ratelimit-remaining", "4999")]) });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("listener should bind");
        let base = format!("http://{}", listener.local_addr().expect("addr"));
        drop(tokio::spawn(async move {
            axum::serve(listener, app).await.expect("server");
        }));
        let client = calimero_utils_tls::http_client()
            .no_proxy()
            .build()
            .expect("client");
        let err = fetch_signed(&client, &base, "v1", "policy.json")
            .await
            .err()
            .expect("403 is final");
        assert!(
            !err.chain().any(|e| e.is::<ReleaseUnreachable>()),
            "{err:#}"
        );
    }
}
