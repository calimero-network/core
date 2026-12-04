//! Which collateral failures are a verdict on the node and which are no
//! verdict, against a local collateral source; nothing here reaches Intel.

use axum::http::{StatusCode, Uri};
use axum::Router;
use dcap_qvl::collateral::INTEL_PCS_URL;
use tokio::net::TcpListener;

use super::{
    collateral_source_from, fetch_collateral, refuse_expired_collateral,
    reject_unparseable_certification_data, source_refused_node_values,
    tcb_evaluation_data_number_of,
};
use crate::error::AttestationError;
use crate::test_support::{collateral, QUOTE};

// --- The source ---------------------------------------------------------------

/// The default must stay Intel PCS. Changing it changes which collateral a
/// node is judged against, and therefore which hosts it admits.
#[test]
fn defaults_to_intel_pcs_when_unconfigured() {
    assert_eq!(collateral_source_from(None), INTEL_PCS_URL);
}

/// An env var exported empty by a shell or container runtime means "not
/// configured", never "fetch from the empty string".
#[test]
fn blank_configuration_is_treated_as_unset() {
    for blank in ["", "   ", "\t", "\n", " \t\n "] {
        assert_eq!(
            collateral_source_from(Some(blank)),
            INTEL_PCS_URL,
            "{blank:?}"
        );
    }
}

/// An explicit endpoint wins, with the whitespace a config file or secret mount
/// leaves around it stripped.
#[test]
fn an_explicit_endpoint_wins_without_its_whitespace() {
    for configured in ["https://pccs.example.test", "  https://pccs.example.test\n"] {
        assert_eq!(
            collateral_source_from(Some(configured)),
            "https://pccs.example.test"
        );
    }
}

// --- The TCB evaluation data number --------------------------------------------

/// Shaped like the `tcbInfo` object Intel's PCS returns (and dcap-qvl stores
/// after unwrapping the signed envelope), trimmed to the fields `TcbInfo`
/// requires. 22 is what Intel served to `update=early` callers on 2026-08-11,
/// while `update=standard` served 20.
fn tcb_info_json(evaluation_data_number: u32) -> String {
    format!(
        r#"{{
          "id": "TDX",
          "version": 3,
          "issueDate": "2026-08-11T00:00:00Z",
          "nextUpdate": "2026-09-10T00:00:00Z",
          "fmspc": "B0C06F000000",
          "pceId": "0000",
          "tcbType": 0,
          "tcbEvaluationDataNumber": {evaluation_data_number},
          "tcbLevels": []
        }}"#
    )
}

/// The number is what tells two verifiers that disagree about one host from
/// two that were asked about different baselines.
#[test]
fn reads_the_evaluation_data_number_of_each_baseline() {
    assert_eq!(tcb_evaluation_data_number_of(&tcb_info_json(22)), Some(22));
    assert_eq!(tcb_evaluation_data_number_of(&tcb_info_json(20)), Some(20));
    assert_eq!(
        tcb_evaluation_data_number_of(&collateral().tcb_info),
        Some(17)
    );
}

/// Unreadable collateral reads as `None` here; `policy_valid` is what refuses it.
#[test]
fn unparseable_collateral_degrades_to_none() {
    for json in ["not json", "{}", ""] {
        assert_eq!(tcb_evaluation_data_number_of(json), None, "{json:?}");
    }
}

/// dcap-qvl stores the unwrapped `tcbInfo`; if a future version stored the
/// signed envelope instead, the number would silently go `None`.
#[test]
fn does_not_accept_the_signed_envelope() {
    let envelope = format!(r#"{{"tcbInfo": {}, "signature": "ab"}}"#, tcb_info_json(22));
    assert_eq!(tcb_evaluation_data_number_of(&envelope), None);
}

// --- Expiry --------------------------------------------------------------------

fn unix(rfc3339: &str) -> u64 {
    let at = time::OffsetDateTime::parse(rfc3339, &time::format_description::well_known::Rfc3339)
        .expect("a valid timestamp");
    u64::try_from(at.unix_timestamp()).expect("after the epoch")
}

/// `refuse_expired_collateral` must refuse with `CollateralFetchFailed`
/// naming `reason`.
fn assert_refused(result: Result<(), AttestationError>, reason: &str) {
    assert!(
        matches!(&result, Err(AttestationError::CollateralFetchFailed(m)) if m.contains(reason)),
        "expected {reason:?}, got {result:?}"
    );
}

/// The fixture's TCB info expires 2025-07-19T10:16:03Z: a source still serving
/// it after that is refused, as an unusable source rather than a verdict.
#[test]
fn collateral_past_its_next_update_is_refused() {
    for now in ["2025-07-19T10:16:04Z", "2026-11-24T00:00:00Z"] {
        assert_refused(
            refuse_expired_collateral(&collateral(), unix(now), "https://pccs.test"),
            "TCB info expired",
        );
    }
}

/// Inside both windows (the QE identity's, until 10:32:27, is the later one)
/// the collateral is current.
#[test]
fn collateral_before_its_next_update_is_current() {
    for now in ["2025-06-20T00:00:00Z", "2025-07-19T10:16:03Z"] {
        refuse_expired_collateral(&collateral(), unix(now), "https://pccs.test")
            .expect("current collateral");
    }
}

/// Each signed object has its own window: an expired QE identity is refused
/// even when the TCB info beside it is current.
#[test]
fn an_expired_qe_identity_is_refused_too() {
    let mut collateral = collateral();
    collateral.tcb_info = collateral
        .tcb_info
        .replace("2025-07-19T10:16:03Z", "2099-01-01T00:00:00Z");
    assert_refused(
        refuse_expired_collateral(&collateral, unix("2026-11-24T00:00:00Z"), "s"),
        "QE identity expired",
    );
}

/// No readable `nextUpdate` is no evidence the collateral is current.
#[test]
fn collateral_without_a_readable_next_update_is_refused() {
    let mut collateral = collateral();
    collateral.tcb_info = collateral
        .tcb_info
        .replace("2025-07-19T10:16:03Z", "next month");
    assert_refused(
        refuse_expired_collateral(&collateral, unix("2025-06-20T00:00:00Z"), "s"),
        "no readable nextUpdate",
    );
}

// --- Typing a failed fetch -------------------------------------------------------

#[tokio::test]
async fn a_well_formed_quote_passes_the_dry_run() {
    reject_unparseable_certification_data(QUOTE, INTEL_PCS_URL)
        .await
        .expect("the fixture's certification data parses");
}

/// Only a 400 or 404 to a request carrying the node's values is a verdict;
/// misconfiguration or credentials say nothing about the node.
#[test]
fn only_a_400_or_404_on_pck_cert_or_tcb_is_a_verdict() {
    let at = |status, path: &str| {
        let url = reqwest::Url::parse(&format!("https://pccs.test{path}")).expect("url");
        source_refused_node_values(Some(&(status, url)))
    };
    let pck = "/sgx/certification/v4/pckcert?qeid=00";
    assert!(at(404, pck) && at(400, pck));
    assert!(at(404, "/tdx/certification/v4/tcb?fmspc=00") && at(400, "/tdx/certification/v4/tcb"));
    assert!(!at(403, pck) && !at(401, pck) && !at(500, pck));
    assert!(
        !at(404, "/sgx/certification/v4/pckcrl") && !at(404, "/tdx/certification/v4/qe/identity")
    );
    assert!(!at(404, "/tcb/other") && !at(404, "/x/mytcb"));
    assert!(!source_refused_node_values(None));
}

/// DER of a CRL distribution points extension naming one URI. rcgen's own
/// encoder nests the name in an extra SEQUENCE that dcap-qvl does not read as
/// a full name.
fn crl_distribution_point_der(uri: &str) -> Vec<u8> {
    let wrap = |tag: u8, inner: Vec<u8>| {
        let mut out = vec![tag, u8::try_from(inner.len()).expect("short DER")];
        out.extend(inner);
        out
    };
    let name = wrap(0xa0, wrap(0xa0, wrap(0x86, uri.as_bytes().to_vec())));
    wrap(0x30, wrap(0x30, name))
}

/// A local collateral source answering each request with the status
/// `status_of` picks for its last path segment, and issuer-chain headers on
/// every answer. The chain is a root whose CRL distribution point is
/// `<source>/root.crl`, so dcap-qvl's CRL fallback stays local too.
async fn source(status_of: impl Fn(&str) -> StatusCode + Clone + Send + Sync + 'static) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("local addr"));

    let mut params = rcgen::CertificateParams::default();
    params.custom_extensions = vec![rcgen::CustomExtension::from_oid_content(
        &[2, 5, 29, 31],
        crl_distribution_point_der(&format!("{url}/root.crl")),
    )];
    let key = rcgen::KeyPair::generate().expect("key");
    let chain = params
        .self_signed(&key)
        .expect("cert")
        .pem()
        .replace('\n', "%0A");

    let app = Router::new().fallback(move |uri: Uri| {
        let status = status_of(uri.path().rsplit('/').next().unwrap_or_default());
        let chain = chain.clone();
        async move {
            let headers = [
                ("SGX-PCK-CRL-Issuer-Chain", chain.clone()),
                ("SGX-TCB-Info-Issuer-Chain", chain.clone()),
                ("SGX-Enclave-Identity-Issuer-Chain", chain),
            ];
            (status, headers, "{}")
        }
    });
    drop(tokio::spawn(
        async move { axum::serve(listener, app).await },
    ));
    url
}

/// A source answering `status` to the requests ending in one of `segments`,
/// and 200 to the rest.
async fn source_failing(segments: &'static [&'static str], status: StatusCode) -> String {
    source(move |s| {
        if segments.contains(&s) {
            status
        } else {
            StatusCode::OK
        }
    })
    .await
}

async fn fetch_error(source: &str) -> AttestationError {
    fetch_collateral(QUOTE, source)
        .await
        .expect_err("the fetch fails")
}

fn is_outage(err: &AttestationError) -> bool {
    matches!(err, AttestationError::CollateralFetchFailed(_))
}

/// The TCB info request carries the node's FMSPC: the source refusing it is a
/// verdict.
#[tokio::test]
async fn a_source_refusing_the_nodes_tcb_info_request_is_a_verdict() {
    for status in [StatusCode::NOT_FOUND, StatusCode::BAD_REQUEST] {
        let err = fetch_error(&source_failing(&["tcb"], status).await).await;
        assert!(
            matches!(err, AttestationError::QuoteVerificationFailed(_)),
            "{status}: got {err:?}"
        );
    }
}

/// Down, throttling or refusing our credentials: no verdict.
#[tokio::test]
async fn a_source_that_is_down_throttling_or_refusing_us_is_an_outage() {
    for status in [
        StatusCode::FORBIDDEN,
        StatusCode::UNAUTHORIZED,
        StatusCode::SERVICE_UNAVAILABLE,
        StatusCode::REQUEST_TIMEOUT,
        StatusCode::TOO_EARLY,
        StatusCode::TOO_MANY_REQUESTS,
    ] {
        let err = fetch_error(&source(move |_| status).await).await;
        assert!(is_outage(&err), "{status}: got {err:?}");
    }
}

/// The CRL and QE identity requests carry nothing the node chose, and the root
/// CRL's distribution point comes from the source's own header.
#[tokio::test]
async fn a_404_on_a_request_the_node_did_not_parameterise_is_an_outage() {
    let cases: [&'static [&'static str]; 3] =
        [&["pckcrl"], &["identity"], &["rootcacrl", "root.crl"]];
    for missing in cases {
        let err = fetch_error(&source_failing(missing, StatusCode::NOT_FOUND).await).await;
        assert!(is_outage(&err), "{missing:?}: got {err:?}");
    }
}

#[tokio::test]
async fn an_unreachable_source_is_an_outage() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let source = format!("http://{}", listener.local_addr().expect("local addr"));
    drop(listener);
    let err = fetch_error(&source).await;
    assert!(is_outage(&err), "got {err:?}");
}

/// The collateral client's TLS offers the hybrid post-quantum key exchange
/// first.
#[tokio::test]
async fn the_collateral_client_offers_x25519mlkem768_first() {
    let (addr, offered) = calimero_utils_tls::testing::offered_groups().await;
    let _refused = fetch_error(&format!("https://127.0.0.1:{}", addr.port())).await;
    assert_eq!(
        offered.await.unwrap().first(),
        Some(&calimero_utils_tls::testing::FIRST_OFFERED)
    );
}
