//! Proof that a registrant controls an origin's domain, checked where the API takes the
//! registration: apply is deterministic, so no node resolves a name while applying a log entry.
//!
//! The domain's owner publishes a TXT record at `_calimero.{host}` whose value names who it
//! authorizes (`calimero-origin=org:{org}` for an instance, `calimero-origin=package:{package}`
//! for a package). The expected value comes from the authenticated request, never from the record.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use tokio::sync::Semaphore;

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

/// How many lookups a node runs at once; past it a registration is refused as busy.
pub const MAX_CONCURRENT_LOOKUPS: usize = 8;
/// What a busy or failed lookup tells the caller to wait, in seconds.
pub const RETRY_AFTER_SECS: u32 = 5;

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
    /// The node's lookups are all in use.
    Busy,
}

/// The name a domain's proof record sits at.
#[must_use]
pub fn record_name(host: &str) -> String {
    format!("{RECORD_LABEL}.{host}")
}

/// [`record_name`] fully qualified, so a resolver never tries its search domains.
#[must_use]
pub fn fqdn(host: &str) -> String {
    format!("{}.", record_name(host.trim_end_matches('.')))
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
    let answer = tokio::time::timeout(limit, lookup.txt(&fqdn(&host)))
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
    match why {
        Unproven::Missing => ApiError::new(
            422,
            "ORIGIN_NOT_PROVEN",
            &format!(
                "publish the record `TXT {} {}` under the origin's domain, then register again",
                record_name(&host),
                record_value(subject)
            ),
        ),
        Unproven::Unavailable | Unproven::Busy => ApiError::new(
            503,
            "ORIGIN_PROOF_UNAVAILABLE",
            "the origin's domain could not be checked now; try again",
        )
        .with_retry_after(RETRY_AFTER_SECS),
    }
}

/// A node's way to prove origins: a resolver and the bound on lookups in flight.
#[derive(Clone, Debug)]
pub struct OriginDns {
    lookup: Arc<dyn TxtLookup>,
    slots: Arc<Semaphore>,
}

impl OriginDns {
    #[must_use]
    pub fn new(lookup: Arc<dyn TxtLookup>) -> Self {
        Self::with_slots(lookup, MAX_CONCURRENT_LOOKUPS)
    }

    #[must_use]
    pub fn with_slots(lookup: Arc<dyn TxtLookup>, slots: usize) -> Self {
        Self {
            lookup,
            slots: Arc::new(Semaphore::new(slots)),
        }
    }

    /// The system's resolver, read once here.
    ///
    /// # Errors
    /// [`LookupFailed`] when the system's DNS configuration cannot be read.
    pub fn system() -> Result<Self, LookupFailed> {
        Ok(Self::new(Arc::new(SystemDns::new()?)))
    }

    /// [`verify`] under the node's cap; a `localhost` name takes no slot.
    ///
    /// # Errors
    /// [`Unproven`], [`Unproven::Busy`] when every slot is taken.
    pub async fn verify(&self, origin: &str, subject: &str) -> Result<(), Unproven> {
        let local = origin_host(origin).is_ok_and(|h| is_localhost(&h));
        let _slot = if local {
            None
        } else {
            Some(
                Arc::clone(&self.slots)
                    .try_acquire_owned()
                    .map_err(|_| Unproven::Busy)?,
            )
        };
        verify(self.lookup.as_ref(), origin, subject).await
    }
}

/// The system's resolver, built once; each lookup is bounded by [`LOOKUP_TIMEOUT`] in [`verify`].
#[derive(Clone)]
pub struct SystemDns(hickory_resolver::TokioResolver);

impl fmt::Debug for SystemDns {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SystemDns")
    }
}

impl SystemDns {
    /// # Errors
    /// [`LookupFailed`] when the system's DNS configuration cannot be read.
    pub fn new() -> Result<Self, LookupFailed> {
        hickory_resolver::TokioResolver::builder_tokio()
            .and_then(hickory_resolver::ResolverBuilder::build)
            .map(Self)
            .map_err(|_| LookupFailed)
    }
}

impl TxtLookup for SystemDns {
    fn txt(&self, name: &str) -> BoxFuture<'_, Result<Vec<String>, LookupFailed>> {
        let name = name.to_owned();
        Box::pin(async move {
            match self.0.txt_lookup(name).await {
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
        Zone(BTreeMap::from([(fqdn("app.example.com"), txt)]))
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
        assert!(e
            .message
            .contains("TXT _calimero.app.example.com calimero-origin=org:acme"));
        let e = refusal(&Unproven::Unavailable, ORIGIN, "org:acme");
        assert_eq!(
            (e.status, e.code.as_str()),
            (503, "ORIGIN_PROOF_UNAVAILABLE")
        );
    }

    #[test]
    fn the_name_looked_up_is_fully_qualified_once() {
        assert_eq!(fqdn("app.example.com"), "_calimero.app.example.com.");
        assert_eq!(fqdn("app.example.com."), "_calimero.app.example.com.");
    }

    #[derive(Debug, Default)]
    struct Counts(std::sync::atomic::AtomicUsize);

    impl TxtLookup for Counts {
        fn txt(&self, _: &str) -> BoxFuture<'_, Result<Vec<String>, LookupFailed>> {
            let _n = self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async { Ok(vec!["calimero-origin=org:acme".to_owned()]) })
        }
    }

    #[tokio::test]
    async fn a_full_node_refuses_the_next_proof_without_a_lookup() {
        let counts = Arc::new(Counts::default());
        let dns = OriginDns::with_slots(counts.clone(), 1);
        let held = Arc::clone(&dns.slots).try_acquire_owned().unwrap();
        assert_eq!(dns.verify(ORIGIN, "org:acme").await, Err(Unproven::Busy));
        assert_eq!(counts.0.load(std::sync::atomic::Ordering::SeqCst), 0);
        let e = refusal(&Unproven::Busy, ORIGIN, "org:acme");
        assert_eq!((e.status, e.retry_after), (503, Some(RETRY_AFTER_SECS)));
        drop(held);
        assert_eq!(dns.verify(ORIGIN, "org:acme").await, Ok(()));
        assert_eq!(dns.verify("http://a.localhost:1", "org:x").await, Ok(()));
    }
}
