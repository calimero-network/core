//! Collateral: the Intel-signed certificates, CRLs, TCB info and QE identity a
//! quote is verified against, fetched from a PCS or PCCS for every
//! verification.
//!
//! What this module decides is what a failure *means*, because callers treat
//! the two kinds differently:
//!
//! - a **verdict** on the node (`QuoteParsingFailed`, `QuoteVerificationFailed`):
//!   its certification data does not parse, or the source refused a request
//!   carrying values the node chose (its PPID or FMSPC) with 400 or 404;
//! - **no verdict** (`CollateralFetchFailed`): anything else, from an outage to
//!   a source serving collateral Intel has already superseded. Fail closed.
//!
//! dcap-qvl reports fetch failures as untyped errors, so the transport records
//! the status and URL of the last response, and the meaning is read from that,
//! never from error text.
//!
//! Spec: [What the verifier checks](https://calimero-network.github.io/core/protocol/tee-attestation/#what-the-verifier-checks).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use dcap_qvl::collateral::{CollateralClient, INTEL_PCS_URL};
use dcap_qvl::configs::DefaultConfig;
use dcap_qvl::http::{HttpClient, HttpResponse};
use dcap_qvl::tcb_info::TcbInfo;
use dcap_qvl::QuoteCollateralV3;
use serde::Deserialize;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;
use tracing::{error, warn};

use crate::error::AttestationError;

#[cfg(test)]
mod tests;

/// Environment variable naming the collateral endpoint; Intel PCS when unset.
///
/// Namespaced rather than dcap-qvl's own `PCCS_URL`, whose default differs
/// (see [`collateral_source`]).
const COLLATERAL_URL_ENV: &str = "CALIMERO_TEE_COLLATERAL_URL";

/// Split across a host's addresses, so a silent one is passed over for the next.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// One collateral request; dcap-qvl's own default.
const COLLATERAL_TIMEOUT: Duration = Duration::from_secs(180);

/// Last path segment of the PCK certificate request, which carries the node's PPID.
const PCK_CERT_SEGMENT: &str = "pckcert";
/// Last path segment of the TCB info request, which carries the node's FMSPC.
const TCB_INFO_SEGMENT: &str = "tcb";

/// The endpoint this process fetches collateral from:
/// `CALIMERO_TEE_COLLATERAL_URL`, else Intel PCS.
///
/// The source decides `tcb_status`, because Intel publishes several TCB
/// baselines at once and dcap-qvl asks for none in particular; pointing a fleet
/// at one PCCS makes every node judge against the same one. The default is
/// deliberately not dcap-qvl's `CollateralClient::from_env`, which falls back
/// to Phala's PCCS and would silently move every node's source.
pub(crate) fn collateral_source() -> String {
    collateral_source_from(std::env::var(COLLATERAL_URL_ENV).ok().as_deref())
}

/// [`collateral_source`] for a given configured value, testable without
/// touching the process environment. Blank means unset.
fn collateral_source_from(configured: Option<&str>) -> String {
    configured
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(INTEL_PCS_URL)
        .to_owned()
}

/// Fetch the collateral for `quote_bytes` from `source`, and type a failure
/// as a verdict or as no verdict (see the module docs).
pub(crate) async fn fetch_collateral(
    quote_bytes: &[u8],
    source: &str,
) -> Result<QuoteCollateralV3, AttestationError> {
    let client = reqwest::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(COLLATERAL_TIMEOUT)
        .build()
        .map_err(|err| {
            error!(error = ?err, %source, "Collateral endpoint is not usable");
            AttestationError::CollateralFetchFailed(format!(
                "collateral source {source:?}: {err:?}"
            ))
        })?;
    reject_unparseable_certification_data(quote_bytes, source).await?;

    let last = Mutex::new(None);
    let http = RecordingHttp {
        client,
        last: &last,
    };
    let collateral: CollateralClient<DefaultConfig, _> = CollateralClient::new(http, source);
    collateral.fetch(quote_bytes).await.map_err(|err| {
        error!(error = ?err, %source, "Failed to fetch collateral");
        let detail = format!("collateral source {source:?}: {err:?}");
        let last = last.lock().ok().and_then(|last| last.clone());
        if source_refused_node_values(last.as_ref()) {
            AttestationError::QuoteVerificationFailed(detail)
        } else {
            AttestationError::CollateralFetchFailed(detail)
        }
    })
}

/// Dry-run the fetch with no network. dcap-qvl parses the quote's
/// certification data before its first request, so a failure before any
/// request is a malformed quote, not an outage.
async fn reject_unparseable_certification_data(
    quote_bytes: &[u8],
    source: &str,
) -> Result<(), AttestationError> {
    let requested = AtomicBool::new(false);
    let probe: CollateralClient<DefaultConfig, _> =
        CollateralClient::new(NoNetwork(&requested), source);
    match probe.fetch(quote_bytes).await {
        Err(err) if !requested.load(Ordering::Relaxed) => Err(
            AttestationError::QuoteParsingFailed(format!("certification data: {err:?}")),
        ),
        _ => Ok(()),
    }
}

/// Whether the last response was a 400 or 404 to the PCK certificate or TCB
/// info request, the two carrying values the node chose. `None` (no response,
/// or a transport error) is not.
fn source_refused_node_values(last: Option<&(u16, reqwest::Url)>) -> bool {
    let Some((status, url)) = last else {
        return false;
    };
    let segment = url.path().rsplit('/').next();
    matches!(status, 400 | 404) && matches!(segment, Some(PCK_CERT_SEGMENT | TCB_INFO_SEGMENT))
}

/// Refuse collateral Intel has superseded: TCB info or QE identity whose
/// `nextUpdate` is before `now` (seconds since the epoch), or unreadable.
///
/// Intel signs every baseline and never revokes one, so a signature cannot
/// tell current collateral from collateral a source kept serving after a newer
/// one replaced it. That is the source's failure, not the node's:
/// `CollateralFetchFailed`.
pub(crate) fn refuse_expired_collateral(
    collateral: &QuoteCollateralV3,
    now: u64,
    source: &str,
) -> Result<(), AttestationError> {
    let now = i64::try_from(now).unwrap_or(i64::MAX);
    for (name, json) in [
        ("TCB info", &collateral.tcb_info),
        ("QE identity", &collateral.qe_identity),
    ] {
        let Some(next_update) = next_update(json) else {
            return Err(AttestationError::CollateralFetchFailed(format!(
                "collateral source {source:?}: {name} has no readable nextUpdate"
            )));
        };
        if now > next_update.unix_timestamp() {
            error!(%source, %next_update, "Collateral source served expired {name}");
            return Err(AttestationError::CollateralFetchFailed(format!(
                "collateral source {source:?}: {name} expired at {next_update} (nextUpdate); \
                 the source serves superseded collateral"
            )));
        }
    }
    Ok(())
}

/// The `nextUpdate` of a signed collateral object (TCB info, QE identity).
fn next_update(json: &str) -> Option<OffsetDateTime> {
    #[derive(Deserialize)]
    struct Validity {
        #[serde(rename = "nextUpdate")]
        next_update: String,
    }
    let validity: Validity = serde_json::from_str(json).ok()?;
    OffsetDateTime::parse(&validity.next_update, &Rfc3339).ok()
}

/// Intel's `tcbEvaluationDataNumber`: which TCB baseline the collateral's
/// `tcb_status` is computed against.
///
/// The collateral holds the unwrapped `tcbInfo` object, not the signed
/// `{tcbInfo, signature}` envelope. Unreadable is `None` and logged;
/// `policy_valid` refuses a real quote whose number is `None`.
pub(crate) fn tcb_evaluation_data_number_of(tcb_info_json: &str) -> Option<u32> {
    match serde_json::from_str::<TcbInfo>(tcb_info_json) {
        Ok(info) => Some(info.tcb_evaluation_data_number),
        Err(err) => {
            warn!(error = ?err, "Could not read tcbEvaluationDataNumber from collateral");
            None
        }
    }
}

/// A transport that refuses every request and records that one was attempted.
struct NoNetwork<'a>(&'a AtomicBool);

impl HttpClient for NoNetwork<'_> {
    async fn get(&self, url: &str) -> anyhow::Result<HttpResponse> {
        self.0.store(true, Ordering::Relaxed);
        anyhow::bail!("no network in a dry run: {url}")
    }
}

/// A reqwest transport that records the status and URL of the last response
/// (`None`: no request yet, or a transport error).
struct RecordingHttp<'a> {
    client: reqwest::Client,
    last: &'a Mutex<Option<(u16, reqwest::Url)>>,
}

impl RecordingHttp<'_> {
    fn record(&self, response: Option<(u16, reqwest::Url)>) {
        if let Ok(mut last) = self.last.lock() {
            *last = response;
        }
    }
}

impl HttpClient for RecordingHttp<'_> {
    async fn get(&self, url: &str) -> anyhow::Result<HttpResponse> {
        self.record(None);
        let url = reqwest::Url::parse(url)?;
        let response = self.client.get(url.clone()).send().await?;
        let status = response.status().as_u16();
        self.record(Some((status, url)));

        let headers = response
            .headers()
            .iter()
            .map(|(name, value)| {
                let value = value
                    .to_str()
                    .map_err(|e| anyhow::anyhow!("header {name} is not ASCII: {e}"))?;
                Ok((name.as_str().to_owned(), value.to_owned()))
            })
            .collect::<anyhow::Result<BTreeMap<_, _>>>()?;
        let body = response.bytes().await?.to_vec();
        Ok(HttpResponse {
            status,
            headers,
            body,
        })
    }
}
