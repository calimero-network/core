//! TDX quotes: the serializable `Quote` attestation documents carry, and the
//! parsing every other module reads raw quote bytes through.
//!
//! `Quote` mirrors `tdx_quote::Quote` with every byte field hex-encoded. Its
//! JSON shape is a wire format: unchanged from v1's `calimero-server-primitives`
//! (`admin::Quote`), and read by mero-kms and mero-tee.
//!
//! Spec: [The attestation document](https://calimero-network.github.io/core/protocol/tee-attestation/#the-attestation-document).

use serde::{Deserialize, Serialize};
use tdx_quote::{CertificationData as TdxCert, CertificationDataInner, TDXVersion};

use crate::error::AttestationError;

#[cfg(test)]
mod tests;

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

impl TryFrom<tdx_quote::Quote> for Quote {
    type Error = String;

    fn try_from(quote: tdx_quote::Quote) -> Result<Self, Self::Error> {
        let b = &quote.body;
        let body = QuoteBody {
            tdx_version: match b.tdx_version {
                TDXVersion::One => "1.0",
                TDXVersion::OnePointFive => "1.5",
            }
            .to_owned(),
            tee_tcb_svn: hex::encode(b.tee_tcb_svn),
            mrseam: hex::encode(b.mrseam),
            mrsignerseam: hex::encode(b.mrsignerseam),
            seamattributes: hex::encode(b.seamattributes),
            tdattributes: hex::encode(b.tdattributes),
            xfam: hex::encode(b.xfam),
            mrtd: hex::encode(quote.mrtd()),
            mrconfigid: hex::encode(b.mrconfigid),
            mrowner: hex::encode(b.mrowner),
            mrownerconfig: hex::encode(b.mrownerconfig),
            rtmr0: hex::encode(quote.rtmr0()),
            rtmr1: hex::encode(quote.rtmr1()),
            rtmr2: hex::encode(quote.rtmr2()),
            rtmr3: hex::encode(quote.rtmr3()),
            reportdata: hex::encode(quote.report_input_data()),
            tee_tcb_svn_2: b.tee_tcb_svn_2.map(hex::encode),
            mrservicetd: b.mrservicetd.map(hex::encode),
        };

        // After the body: building the header moves fields out of `quote`.
        let header = QuoteHeader {
            version: quote.header.version,
            attestation_key_type: quote.header.attestation_key_type as u16,
            tee_type: quote.header.tee_type as u32,
            qe_vendor_id: hex::encode(quote.header.qe_vendor_id),
            user_data: hex::encode(quote.header.user_data),
        };
        Ok(Self {
            header,
            body,
            signature: hex::encode(quote.signature.to_bytes()),
            attestation_key: hex::encode(quote.attestation_key.to_sec1_bytes()),
            certification_data: certification_data(quote.certification_data)?,
        })
    }
}

fn certification_data(data: TdxCert) -> Result<CertificationData, String> {
    Ok(match data {
        TdxCert::PckIdPpidPlainCpusvnPcesvn(d) => {
            CertificationData::PckIdPpidPlainCpusvnPcesvn(hex::encode(d))
        }
        TdxCert::PckIdPpidRSA2048CpusvnPcesvn(d) => {
            CertificationData::PckIdPpidRSA2048CpusvnPcesvn(hex::encode(d))
        }
        TdxCert::PckIdPpidRSA3072CpusvnPcesvn(d) => {
            CertificationData::PckIdPpidRSA3072CpusvnPcesvn(hex::encode(d))
        }
        TdxCert::PckLeafCert(d) => CertificationData::PckLeafCert(hex::encode(d)),
        TdxCert::PckCertChain(d) => CertificationData::PckCertChain(hex::encode(d)),
        TdxCert::PlatformManifest(d) => CertificationData::PlatformManifest(hex::encode(d)),
        TdxCert::QeReportCertificationData(qe) => {
            let (certification_data_type, certification_data) =
                inner_certification_data(&qe.certification_data)?;
            CertificationData::QeReportCertificationData(QeReportCertificationDataInfo {
                qe_report: hex::encode(&qe.qe_report),
                signature: hex::encode(qe.signature.to_bytes()),
                qe_authentication_data: hex::encode(&qe.qe_authentication_data),
                certification_data_type: certification_data_type.to_owned(),
                certification_data,
            })
        }
        _ => return Err("Unknown CertificationData variant encountered".to_owned()),
    })
}

/// The type name and hex bytes of the certification data nested in a QE report.
fn inner_certification_data(
    data: &CertificationDataInner,
) -> Result<(&'static str, String), String> {
    Ok(match data {
        CertificationDataInner::PckIdPpidPlainCpusvnPcesvn(d) => {
            ("PckIdPpidPlainCpusvnPcesvn", hex::encode(d))
        }
        CertificationDataInner::PckIdPpidRSA2048CpusvnPcesvn(d) => {
            ("PckIdPpidRSA2048CpusvnPcesvn", hex::encode(d))
        }
        CertificationDataInner::PckIdPpidRSA3072CpusvnPcesvn(d) => {
            ("PckIdPpidRSA3072CpusvnPcesvn", hex::encode(d))
        }
        CertificationDataInner::PckLeafCert(d) => ("PckLeafCert", hex::encode(d)),
        CertificationDataInner::PckCertChain(d) => ("PckCertChain", hex::encode(d)),
        CertificationDataInner::PlatformManifest(d) => ("PlatformManifest", hex::encode(d)),
        _ => return Err("Unknown CertificationDataInner variant encountered".to_owned()),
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
/// `tdx_quote` slices past a short input once its header parses, so a quote
/// too short for its version's body is refused first, and a panic is caught
/// and refused as a parse failure.
pub(crate) fn parse_tdx_quote(quote_bytes: &[u8]) -> Result<tdx_quote::Quote, AttestationError> {
    const HEADER_LEN: usize = 48;
    let body_len = match quote_bytes.get(..2) {
        Some([4, 0]) => 584,
        Some([5, 0]) => 648,
        _ => 0,
    };
    if quote_bytes.len() < HEADER_LEN + body_len {
        return Err(AttestationError::QuoteParsingFailed(
            "quote is too short".to_owned(),
        ));
    }
    std::panic::catch_unwind(|| tdx_quote::Quote::from_bytes(quote_bytes))
        .map_err(|_| AttestationError::QuoteParsingFailed("quote parser panicked".to_owned()))?
        .map_err(|err| AttestationError::QuoteParsingFailed(format!("{err:?}")))
}

/// [`Quote::try_from`], as an [`AttestationError`].
pub(crate) fn to_quote(tdx_quote: tdx_quote::Quote) -> Result<Quote, AttestationError> {
    Quote::try_from(tdx_quote).map_err(AttestationError::QuoteConversionFailed)
}

/// Whether `TDATTRIBUTES.DEBUG` (bit 0 of the little-endian field) is set.
///
/// A debug TD reports the same measurements as the production TD it was
/// launched from, but its host can read and write its memory, so no
/// measurement allowlist can tell them apart. Every verification refuses one.
pub(crate) fn is_debug_td(tdattributes: &[u8; 8]) -> bool {
    tdattributes[0] & 1 == 1
}
