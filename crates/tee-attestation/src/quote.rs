//! TDX quotes: the serializable `Quote` attestation documents carry, and the
//! parsing every other module reads raw quote bytes through.
//!
//! `Quote` holds a parsed quote's fields (`raw`) with every byte field hex-encoded. Its
//! JSON shape is a wire format: unchanged from v1's `calimero-server-primitives`
//! (`admin::Quote`), and read by mero-kms and mero-tee.
//!
//! Spec: [The attestation document](https://calimero-network.github.io/core/protocol/tee-attestation/#the-attestation-document).

use serde::{Deserialize, Serialize};

use crate::error::AttestationError;

mod raw;
#[cfg(test)]
mod tests;

use raw::RawCertification;
pub(crate) use raw::RawQuote;

/// A TDX quote, hex-encoded for transport.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Quote {
    pub header: QuoteHeader,
    pub body: QuoteBody,
    pub signature: String,
    pub attestation_key: String,
    pub certification_data: CertificationData,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuoteHeader {
    pub version: u16,
    pub attestation_key_type: u16,
    pub tee_type: u32,
    pub qe_vendor_id: String,
    pub user_data: String,
}

/// The TD report: who the TD is (measurements) and what it committed to
/// (`reportdata`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuoteBody {
    /// TDX version: `"1.0"` or `"1.5"`.
    pub tdx_version: String,
    /// TEE Trusted Computing Base Security Version Number (16 bytes).
    pub tee_tcb_svn: String,
    /// Measurement of the SEAM module (48 bytes).
    pub mrseam: String,
    /// Measurement of the SEAM signer (48 bytes).
    pub mrsignerseam: String,
    /// SEAM attributes (8 bytes).
    pub seamattributes: String,
    /// TD attributes (8 bytes); bit 0 is `DEBUG`.
    pub tdattributes: String,
    /// Extended features available mask (8 bytes).
    pub xfam: String,
    /// Measurement of the TD's initial contents: the firmware (48 bytes).
    pub mrtd: String,
    /// Measurement of configuration (48 bytes).
    pub mrconfigid: String,
    /// Measurement of owner (48 bytes).
    pub mrowner: String,
    /// Measurement of owner configuration (48 bytes).
    pub mrownerconfig: String,
    /// Runtime measurement register 0: firmware configuration (48 bytes).
    pub rtmr0: String,
    /// Runtime measurement register 1: kernel (48 bytes).
    pub rtmr1: String,
    /// Runtime measurement register 2: kernel command line and initrd (48 bytes).
    pub rtmr2: String,
    /// Runtime measurement register 3: the image's runtime role (48 bytes).
    pub rtmr3: String,
    /// Report data (64 bytes): `nonce[32] || binding[32]`.
    pub reportdata: String,
    /// Second TEE TCB SVN (16 bytes), TDX 1.5+.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tee_tcb_svn_2: Option<String>,
    /// Measurement of the service TD (48 bytes), TDX 1.5+.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mrservicetd: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QeReportCertificationDataInfo {
    /// QE report (384 bytes).
    pub qe_report: String,
    /// ECDSA signature.
    pub signature: String,
    /// QE authentication data.
    pub qe_authentication_data: String,
    /// The inner certification data's type, e.g. `PckCertChain`.
    pub certification_data_type: String,
    /// The inner certification data.
    pub certification_data: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "camelCase")]
pub enum CertificationData {
    #[serde(rename = "pckIdPpidPlainCpusvnPcesvn")]
    PckIdPpidPlainCpusvnPcesvn(String),
    #[serde(rename = "pckIdPpidRSA2048CpusvnPcesvn")]
    PckIdPpidRSA2048CpusvnPcesvn(String),
    #[serde(rename = "pckIdPpidRSA3072CpusvnPcesvn")]
    PckIdPpidRSA3072CpusvnPcesvn(String),
    #[serde(rename = "pckLeafCert")]
    PckLeafCert(String),
    #[serde(rename = "pckCertChain")]
    PckCertChain(String),
    #[serde(rename = "qeReportCertificationData")]
    QeReportCertificationData(QeReportCertificationDataInfo),
    #[serde(rename = "platformManifest")]
    PlatformManifest(String),
}

impl TryFrom<RawQuote> for Quote {
    type Error = String;

    fn try_from(quote: RawQuote) -> Result<Self, Self::Error> {
        let b = &quote.body;
        let [rtmr0, rtmr1, rtmr2, rtmr3] = &b.rtmr;
        let body = QuoteBody {
            tdx_version: if b.td15 { "1.5" } else { "1.0" }.to_owned(),
            tee_tcb_svn: hex::encode(b.tee_tcb_svn),
            mrseam: hex::encode(b.mrseam),
            mrsignerseam: hex::encode(b.mrsignerseam),
            seamattributes: hex::encode(b.seamattributes),
            tdattributes: hex::encode(b.tdattributes),
            xfam: hex::encode(b.xfam),
            mrtd: hex::encode(b.mrtd),
            mrconfigid: hex::encode(b.mrconfigid),
            mrowner: hex::encode(b.mrowner),
            mrownerconfig: hex::encode(b.mrownerconfig),
            rtmr0: hex::encode(rtmr0),
            rtmr1: hex::encode(rtmr1),
            rtmr2: hex::encode(rtmr2),
            rtmr3: hex::encode(rtmr3),
            reportdata: hex::encode(b.reportdata),
            tee_tcb_svn_2: b.tee_tcb_svn_2.map(hex::encode),
            mrservicetd: b.mrservicetd.map(hex::encode),
        };
        let h = &quote.header;
        let header = QuoteHeader {
            version: h.version,
            attestation_key_type: h.attestation_key_type,
            tee_type: h.tee_type,
            qe_vendor_id: hex::encode(h.qe_vendor_id),
            user_data: hex::encode(h.user_data),
        };
        Ok(Self {
            header,
            body,
            signature: hex::encode(quote.signature),
            // SEC1 uncompressed: the `04` tag, then `x || y`.
            attestation_key: format!("04{}", hex::encode(quote.attestation_key)),
            certification_data: certification_data(&quote.certification_data)?,
        })
    }
}

fn certification_data(data: &RawCertification) -> Result<CertificationData, String> {
    let unknown = |kind| format!("certification data type {kind} is unknown");
    Ok(match data {
        RawCertification::Plain { kind, data } => {
            let data = hex::encode(data);
            match raw::certification_kind_name(*kind).ok_or_else(|| unknown(*kind))? {
                "PckIdPpidPlainCpusvnPcesvn" => CertificationData::PckIdPpidPlainCpusvnPcesvn(data),
                "PckIdPpidRSA2048CpusvnPcesvn" => {
                    CertificationData::PckIdPpidRSA2048CpusvnPcesvn(data)
                }
                "PckIdPpidRSA3072CpusvnPcesvn" => {
                    CertificationData::PckIdPpidRSA3072CpusvnPcesvn(data)
                }
                "PckLeafCert" => CertificationData::PckLeafCert(data),
                "PckCertChain" => CertificationData::PckCertChain(data),
                "PlatformManifest" => CertificationData::PlatformManifest(data),
                _ => return Err(unknown(*kind)),
            }
        }
        RawCertification::QeReport {
            qe_report,
            signature,
            qe_authentication_data,
            inner_kind,
            inner_data,
        } => CertificationData::QeReportCertificationData(QeReportCertificationDataInfo {
            qe_report: hex::encode(qe_report),
            signature: hex::encode(signature),
            qe_authentication_data: hex::encode(qe_authentication_data),
            certification_data_type: raw::certification_kind_name(*inner_kind)
                .ok_or_else(|| unknown(*inner_kind))?
                .to_owned(),
            certification_data: hex::encode(inner_data),
        }),
    })
}

impl Quote {
    /// A quote with every field zeroed except `reportdata`: the shape a mock
    /// quote reports, and a fixture for tests that only read measurements.
    #[cfg(any(test, feature = "mock-attestation"))]
    pub(crate) fn placeholder(report_data: &[u8; 64]) -> Self {
        let zeros = |bytes: usize| "0".repeat(bytes * 2);
        let measurement = zeros(48);
        Self {
            header: QuoteHeader {
                version: 4,
                attestation_key_type: 2, // ECDSA-256 with P-256
                tee_type: 0x81,          // TDX
                qe_vendor_id: "939a7233f79c4ca9940a0db3957f0607".to_owned(), // Intel's QE
                user_data: zeros(16),
            },
            body: QuoteBody {
                tdx_version: "1.0".to_owned(),
                tee_tcb_svn: zeros(16),
                mrseam: measurement.clone(),
                mrsignerseam: measurement.clone(),
                seamattributes: zeros(8),
                tdattributes: zeros(8),
                xfam: zeros(8),
                mrtd: measurement.clone(),
                mrconfigid: measurement.clone(),
                mrowner: measurement.clone(),
                mrownerconfig: measurement.clone(),
                rtmr0: measurement.clone(),
                rtmr1: measurement.clone(),
                rtmr2: measurement.clone(),
                rtmr3: measurement,
                reportdata: hex::encode(report_data),
                tee_tcb_svn_2: None,
                mrservicetd: None,
            },
            signature: zeros(64),
            attestation_key: "04".to_owned() + &zeros(64), // uncompressed P-256 point
            certification_data: CertificationData::QeReportCertificationData(
                QeReportCertificationDataInfo {
                    qe_report: zeros(384),
                    signature: zeros(64),
                    qe_authentication_data: zeros(32),
                    certification_data_type: "PckCertChain".to_owned(),
                    certification_data: zeros(100),
                },
            ),
        }
    }
}

/// Parse a TDX quote from bytes a peer chose.
///
/// Every length in the quote is checked against the bytes before it is read
/// (`raw`), so a short or malformed quote is refused, never sliced past.
pub(crate) fn parse_tdx_quote(quote_bytes: &[u8]) -> Result<RawQuote, AttestationError> {
    raw::parse(quote_bytes).map_err(AttestationError::QuoteParsingFailed)
}

/// [`Quote::try_from`], as an [`AttestationError`].
pub(crate) fn to_quote(quote: RawQuote) -> Result<Quote, AttestationError> {
    Quote::try_from(quote).map_err(AttestationError::QuoteConversionFailed)
}

/// Whether `TDATTRIBUTES.DEBUG` (bit 0 of the little-endian field) is set.
///
/// A debug TD reports the same measurements as the production TD it was
/// launched from, but its host can read and write its memory, so no
/// measurement allowlist can tell them apart. Every verification refuses one.
pub(crate) fn is_debug_td(tdattributes: &[u8; 8]) -> bool {
    tdattributes[0] & 1 == 1
}
