//! Proof that a registrant controls an origin's domain, checked where the API takes the
//! registration: apply is deterministic, so no node resolves a name while applying a log entry.
//!
//! The domain's owner publishes a TXT record at `_calimero.{host}` whose value names who it
//! authorizes (`calimero-origin=org:{org}` for an instance, `calimero-origin=package:{package}`
//! for a package). The expected value comes from the authenticated request, never from the record.

use std::fmt;
use std::time::Duration;

use futures_util::future::BoxFuture;
use serde_json::json;

use crate::error::ApiError;
use crate::origins::{is_localhost, origin_host};

/// The label a domain's proof record sits under.
pub const RECORD_LABEL: &str = "_calimero";
/// What every proof record's value starts with.
pub const VALUE_PREFIX: &str = "calimero-origin=";
/// How long a lookup may take before the registration is refused as unverifiable.
pub const LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);
/// How many TXT records of a name are read; the rest of an oversized answer is ignored.
pub const MAX_TXT_RECORDS: usize = 16;
/// The longest TXT record read, in bytes; a longer one cannot be a proof.
pub const MAX_TXT_BYTES: usize = 512;

/// The lookup could not be completed (no resolver, a network error, a server failure).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LookupFailed;

/// Resolves a name's TXT records; a name with none answers an empty list.
pub trait TxtLookup: fmt::Debug + Send + Sync {
    fn txt(&self, name: &str) -> BoxFuture<'_, Result<Vec<String>, LookupFailed>>;
}

/// Why a registration is not proven.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unproven {
    /// No record at the name carries the expected value.
    Missing,
    /// The lookup failed or ran out of time.
    Unavailable,
}

/// The name a domain's proof record sits at.
#[must_use]
pub fn record_name(host: &str) -> String {
    format!("{RECORD_LABEL}.{host}")
}

/// The value of the record that authorizes `subject` (`org:{id}`, `package:{name}`).
#[must_use]
pub fn record_value(subject: &str) -> String {
    format!("{VALUE_PREFIX}{subject}")
}

/// Check that `origin`'s domain authorizes `subject`. A `localhost` name needs none: no one else
/// can own it.
///
/// # Errors
/// [`Unproven`] when no record authorizes it, or the lookup fails or times out.
pub async fn verify(lookup: &dyn TxtLookup, origin: &str, subject: &str) -> Result<(), Unproven> {
    verify_within(lookup, origin, subject, LOOKUP_TIMEOUT).await
}

async fn verify_within(
    lookup: &dyn TxtLookup,
    origin: &str,
    subject: &str,
    limit: Duration,
) -> Result<(), Unproven> {
    let Ok(host) = origin_host(origin) else {
        return Err(Unproven::Missing);
    };
    if is_localhost(&host) {
        return Ok(());
    }
    let answer = tokio::time::timeout(limit, lookup.txt(&record_name(&host)))
        .await
        .map_err(|_| Unproven::Unavailable)?
        .map_err(|LookupFailed| Unproven::Unavailable)?;
    let want = record_value(subject);
    let proven = answer
        .iter()
        .take(MAX_TXT_RECORDS)
        .any(|txt| txt.len() <= MAX_TXT_BYTES && txt.trim() == want);
    if proven {
        Ok(())
    } else {
        Err(Unproven::Missing)
    }
}

/// The refusal for an origin that is not proven, naming the record to publish.
#[must_use]
pub fn refusal(why: &Unproven, origin: &str, subject: &str) -> ApiError {
    let host = origin_host(origin).unwrap_or_default();
    let record =
        json!({ "type": "TXT", "name": record_name(&host), "value": record_value(subject) });
    match why {
        Unproven::Missing => ApiError::new(
            422,
            "ORIGIN_NOT_PROVEN",
            "publish the TXT record in `details.record` under the origin's domain, then register again",
        ),
        Unproven::Unavailable => ApiError::new(
            503,
            "ORIGIN_PROOF_UNAVAILABLE",
            "the origin's domain could not be checked in time; try again",
        ),
    }
    .with_details(json!({ "record": record }))
}

/// The system's resolver, with the lookup bounded by [`LOOKUP_TIMEOUT`] in [`verify`].
#[derive(Debug, Clone, Copy)]
pub struct SystemDns;

impl TxtLookup for SystemDns {
    fn txt(&self, name: &str) -> BoxFuture<'_, Result<Vec<String>, LookupFailed>> {
        let name = name.to_owned();
        Box::pin(async move {
            let resolver = hickory_resolver::TokioResolver::builder_tokio()
                .and_then(hickory_resolver::ResolverBuilder::build)
                .map_err(|_| LookupFailed)?;
            match resolver.txt_lookup(name).await {
                Ok(found) => Ok(found
                    .answers()
                    .iter()
                    .filter_map(|r| match &r.data {
                        hickory_resolver::proto::rr::RData::TXT(t) => Some(
                            t.txt_data
                                .iter()
                                .map(|part| String::from_utf8_lossy(part))
                                .collect::<String>(),
                        ),
                        _ => None,
                    })
                    .collect()),
                Err(e) if e.is_no_records_found() => Ok(Vec::new()),
                Err(_) => Err(LookupFailed),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    #[derive(Debug, Default)]
    struct Zone(BTreeMap<String, Vec<String>>);

    impl TxtLookup for Zone {
        fn txt(&self, name: &str) -> BoxFuture<'_, Result<Vec<String>, LookupFailed>> {
            let found = self.0.get(name).cloned().unwrap_or_default();
            Box::pin(async move { Ok(found) })
        }
    }

    #[derive(Debug)]
    struct Hangs;

    impl TxtLookup for Hangs {
        fn txt(&self, _: &str) -> BoxFuture<'_, Result<Vec<String>, LookupFailed>> {
            Box::pin(std::future::pending())
        }
    }

    #[derive(Debug)]
    struct Fails;

    impl TxtLookup for Fails {
        fn txt(&self, _: &str) -> BoxFuture<'_, Result<Vec<String>, LookupFailed>> {
            Box::pin(async { Err(LookupFailed) })
        }
    }

    const ORIGIN: &str = "https://app.example.com";

    fn zone(records: &[&str]) -> Zone {
        let txt = records.iter().map(|r| (*r).to_owned()).collect();
        Zone(BTreeMap::from([(record_name("app.example.com"), txt)]))
    }

    #[tokio::test]
    async fn the_record_for_the_org_proves_the_origin() {
        let dns = zone(&["v=spf1 -all", "calimero-origin=org:acme"]);
        assert_eq!(verify(&dns, ORIGIN, "org:acme").await, Ok(()));
    }

    #[tokio::test]
    async fn a_missing_record_is_refused() {
        let dns = Zone::default();
        assert_eq!(
            verify(&dns, ORIGIN, "org:acme").await,
            Err(Unproven::Missing)
        );
    }

    #[tokio::test]
    async fn a_record_for_another_org_is_refused() {
        let dns = zone(&["calimero-origin=org:other"]);
        assert_eq!(
            verify(&dns, ORIGIN, "org:acme").await,
            Err(Unproven::Missing)
        );
    }

    #[tokio::test]
    async fn a_record_for_a_package_does_not_prove_an_org() {
        let dns = zone(&["calimero-origin=package:acme"]);
        assert_eq!(
            verify(&dns, ORIGIN, "org:acme").await,
            Err(Unproven::Missing)
        );
    }

    #[tokio::test]
    async fn a_record_of_a_longer_value_is_refused() {
        let dns = zone(&["calimero-origin=org:acme-evil"]);
        assert_eq!(
            verify(&dns, ORIGIN, "org:acme").await,
            Err(Unproven::Missing)
        );
    }

    #[tokio::test]
    async fn a_record_past_the_record_limit_is_ignored() {
        let mut records = vec!["noise"; MAX_TXT_RECORDS];
        records.push("calimero-origin=org:acme");
        assert_eq!(
            verify(&zone(&records), ORIGIN, "org:acme").await,
            Err(Unproven::Missing)
        );
    }

    #[tokio::test]
    async fn an_oversized_record_is_ignored() {
        let long = format!("calimero-origin=org:acme{}", " ".repeat(MAX_TXT_BYTES));
        assert_eq!(
            verify(&zone(&[&long]), ORIGIN, "org:acme").await,
            Err(Unproven::Missing)
        );
    }

    #[tokio::test]
    async fn a_failed_lookup_is_unavailable() {
        assert_eq!(
            verify(&Fails, ORIGIN, "org:acme").await,
            Err(Unproven::Unavailable)
        );
    }

    #[tokio::test]
    async fn a_lookup_that_hangs_times_out() {
        assert_eq!(
            verify_within(&Hangs, ORIGIN, "org:acme", Duration::from_millis(20)).await,
            Err(Unproven::Unavailable)
        );
    }

    #[tokio::test]
    async fn a_localhost_origin_needs_no_record() {
        let dns = Zone::default();
        assert_eq!(
            verify(&dns, "http://app.localhost:3000", "org:acme").await,
            Ok(())
        );
        assert_eq!(verify(&dns, "https://localhost", "org:acme").await, Ok(()));
    }

    #[test]
    fn the_refusal_names_the_record_to_publish() {
        let e = refusal(&Unproven::Missing, ORIGIN, "org:acme");
        assert_eq!((e.status, e.code.as_str()), (422, "ORIGIN_NOT_PROVEN"));
        assert_eq!(e.details["record"]["name"], "_calimero.app.example.com");
        assert_eq!(e.details["record"]["value"], "calimero-origin=org:acme");
        let e = refusal(&Unproven::Unavailable, ORIGIN, "org:acme");
        assert_eq!(
            (e.status, e.code.as_str()),
            (503, "ORIGIN_PROOF_UNAVAILABLE")
        );
    }
}
