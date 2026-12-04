//! The TDX quote's byte layout, read without a third-party parser.
//!
//! Follows Intel's "TDX DCAP Quote Generation Library and Quote Verification
//! Library" API reference (quote formats v4 and v5, appendix A). Only the
//! layout is read here; the signature chain is checked by `dcap_qvl`.
//!
//! Every length comes from bytes a peer chose, so each read is bounds-checked
//! and a quote whose declared lengths overrun it is refused, never sliced past.
//!
//! Spec: [The attestation document](https://calimero-network.github.io/core/protocol/tee-attestation/#the-attestation-document).

/// Header bytes common to v4 and v5.
const HEADER_LEN: usize = 48;
/// A TD 1.0 report body (`TD_REPORT10`).
const TD10_BODY_LEN: usize = 584;
/// A TD 1.5 report body: TD 1.0 plus `TEE_TCB_SVN_2` and `MRSERVICETD`.
const TD15_BODY_LEN: usize = TD10_BODY_LEN + 16 + 48;
/// The only TEE a quote is accepted from.
pub(crate) const TEE_TYPE_TDX: u32 = 0x81;
/// ECDSA-256 with P-256, the only attestation key type TDX uses.
pub(crate) const ATTESTATION_KEY_ECDSA_P256: u16 = 2;
/// v5 body types.
const BODY_TYPE_TD10: u16 = 2;
const BODY_TYPE_TD15: u16 = 3;
/// The certification data type that nests a QE report.
const QE_REPORT_CERTIFICATION_DATA: u16 = 6;
/// A QE report (an SGX report body).
const QE_REPORT_LEN: usize = 384;

/// The quote header.
#[derive(Debug, Clone)]
pub(crate) struct RawHeader {
    pub version: u16,
    pub attestation_key_type: u16,
    pub tee_type: u32,
    pub qe_vendor_id: [u8; 16],
    pub user_data: [u8; 20],
}

/// The TD report body.
#[derive(Debug, Clone)]
pub(crate) struct RawBody {
    /// TDX 1.5 when the body carries `TEE_TCB_SVN_2` and `MRSERVICETD`.
    pub td15: bool,
    pub tee_tcb_svn: [u8; 16],
    pub mrseam: [u8; 48],
    pub mrsignerseam: [u8; 48],
    pub seamattributes: [u8; 8],
    pub tdattributes: [u8; 8],
    pub xfam: [u8; 8],
    pub mrtd: [u8; 48],
    pub mrconfigid: [u8; 48],
    pub mrowner: [u8; 48],
    pub mrownerconfig: [u8; 48],
    pub rtmr: [[u8; 48]; 4],
    pub reportdata: [u8; 64],
    pub tee_tcb_svn_2: Option<[u8; 16]>,
    pub mrservicetd: Option<[u8; 48]>,
}

/// Certification data: a type and its bytes, or a QE report nesting another.
#[derive(Debug, Clone)]
pub(crate) enum RawCertification {
    Plain {
        kind: u16,
        data: Vec<u8>,
    },
    QeReport {
        qe_report: Vec<u8>,
        signature: [u8; 64],
        qe_authentication_data: Vec<u8>,
        inner_kind: u16,
        inner_data: Vec<u8>,
    },
}

/// A TDX quote's fields, as bytes.
#[derive(Debug, Clone)]
pub(crate) struct RawQuote {
    pub header: RawHeader,
    pub body: RawBody,
    /// The quote's ECDSA signature, `r || s`.
    pub signature: [u8; 64],
    /// The attestation public key, `x || y` (uncompressed, without the `04` tag).
    pub attestation_key: [u8; 64],
    pub certification_data: RawCertification,
}

impl RawQuote {
    /// The 64 bytes the TD committed to.
    pub(crate) fn report_input_data(&self) -> [u8; 64] {
        self.body.reportdata
    }
}

/// The name a certification data type has in [`super::CertificationData`].
pub(crate) fn certification_kind_name(kind: u16) -> Option<&'static str> {
    Some(match kind {
        1 => "PckIdPpidPlainCpusvnPcesvn",
        2 => "PckIdPpidRSA2048CpusvnPcesvn",
        3 => "PckIdPpidRSA3072CpusvnPcesvn",
        4 => "PckLeafCert",
        5 => "PckCertChain",
        QE_REPORT_CERTIFICATION_DATA => "QeReportCertificationData",
        7 => "PlatformManifest",
        _ => return None,
    })
}

/// A bounds-checked little-endian reader.
struct Reader<'a> {
    bytes: &'a [u8],
    what: &'static str,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8], what: &'static str) -> Self {
        Self { bytes, what }
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], String> {
        if self.bytes.len() < len {
            return Err(format!(
                "{} is too short: {len} bytes needed, {} left",
                self.what,
                self.bytes.len()
            ));
        }
        let (head, rest) = self.bytes.split_at(len);
        self.bytes = rest;
        Ok(head)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], String> {
        let mut out = [0_u8; N];
        out.copy_from_slice(self.take(N)?);
        Ok(out)
    }

    fn u16(&mut self) -> Result<u16, String> {
        self.array().map(u16::from_le_bytes)
    }

    fn u32(&mut self) -> Result<u32, String> {
        self.array().map(u32::from_le_bytes)
    }

    /// `len` bytes, where `len` came from the input.
    fn sized(&mut self, len: u32) -> Result<&'a [u8], String> {
        let len = usize::try_from(len).map_err(|_| format!("{} length overflows", self.what))?;
        self.take(len)
    }
}

/// Parse a v4 or v5 TDX quote. Bytes after the signature data are not read.
pub(crate) fn parse(bytes: &[u8]) -> Result<RawQuote, String> {
    let mut r = Reader::new(bytes, "quote");
    let header = RawHeader {
        version: r.u16()?,
        attestation_key_type: r.u16()?,
        tee_type: r.u32()?,
        qe_vendor_id: {
            // Two reserved u16s in v4 (QE and PCE SVN in SGX quotes).
            let _reserved: [u8; 4] = r.array()?;
            r.array()?
        },
        user_data: r.array()?,
    };
    debug_assert_eq!(bytes.len() - r.bytes.len(), HEADER_LEN);
    if header.tee_type != TEE_TYPE_TDX {
        return Err(format!("tee type {:#x} is not TDX", header.tee_type));
    }
    if header.attestation_key_type != ATTESTATION_KEY_ECDSA_P256 {
        return Err(format!(
            "attestation key type {} is not ECDSA P-256",
            header.attestation_key_type
        ));
    }

    let td15 = match header.version {
        4 => false,
        5 => {
            let body_type = r.u16()?;
            let body_size = r.u32()?;
            let (td15, expected) = match body_type {
                BODY_TYPE_TD10 => (false, TD10_BODY_LEN),
                BODY_TYPE_TD15 => (true, TD15_BODY_LEN),
                other => return Err(format!("v5 body type {other} is not a TD report")),
            };
            if usize::try_from(body_size).ok() != Some(expected) {
                return Err(format!("v5 body size {body_size} does not match its type"));
            }
            td15
        }
        other => return Err(format!("quote version {other} is not 4 or 5")),
    };

    let body = RawBody {
        td15,
        tee_tcb_svn: r.array()?,
        mrseam: r.array()?,
        mrsignerseam: r.array()?,
        seamattributes: r.array()?,
        tdattributes: r.array()?,
        xfam: r.array()?,
        mrtd: r.array()?,
        mrconfigid: r.array()?,
        mrowner: r.array()?,
        mrownerconfig: r.array()?,
        rtmr: [r.array()?, r.array()?, r.array()?, r.array()?],
        reportdata: r.array()?,
        tee_tcb_svn_2: if td15 { Some(r.array()?) } else { None },
        mrservicetd: if td15 { Some(r.array()?) } else { None },
    };

    let signature_data_len = r.u32()?;
    let mut s = Reader::new(r.sized(signature_data_len)?, "signature data");
    let signature = s.array()?;
    let attestation_key = s.array()?;
    let certification_data = certification(&mut s)?;

    Ok(RawQuote {
        header,
        body,
        signature,
        attestation_key,
        certification_data,
    })
}

/// `type u16 || size u32 || data`, nesting once for a QE report.
fn certification(r: &mut Reader<'_>) -> Result<RawCertification, String> {
    let kind = r.u16()?;
    let size = r.u32()?;
    let data = r.sized(size)?;
    if certification_kind_name(kind).is_none() {
        return Err(format!("certification data type {kind} is unknown"));
    }
    if kind != QE_REPORT_CERTIFICATION_DATA {
        return Ok(RawCertification::Plain {
            kind,
            data: data.to_vec(),
        });
    }

    let mut q = Reader::new(data, "QE report certification data");
    let qe_report = q.take(QE_REPORT_LEN)?.to_vec();
    let signature = q.array()?;
    let auth_len = q.u16()?;
    let qe_authentication_data = q.sized(u32::from(auth_len))?.to_vec();
    let inner_kind = q.u16()?;
    let inner_size = q.u32()?;
    let inner_data = q.sized(inner_size)?.to_vec();
    if inner_kind == QE_REPORT_CERTIFICATION_DATA || certification_kind_name(inner_kind).is_none() {
        return Err(format!(
            "certification data type {inner_kind} cannot be nested in a QE report"
        ));
    }
    Ok(RawCertification::QeReport {
        qe_report,
        signature,
        qe_authentication_data,
        inner_kind,
        inner_data,
    })
}
