use super::{is_debug_td, parse_tdx_quote, to_quote};
use crate::error::AttestationError;
use crate::test_support::{tdx_quote, QUOTE};

#[test]
fn a_td_with_the_debug_bit_set_is_a_debug_td() {
    assert!(is_debug_td(&[0x01, 0, 0, 0, 0, 0, 0, 0]));
    // Other attribute bits set alongside DEBUG do not hide it.
    assert!(is_debug_td(&[0x01, 0, 0, 0, 0x10, 0, 0, 0x40]));
}

#[test]
fn other_attribute_bits_are_not_debug() {
    assert!(!is_debug_td(&[0; 8]));
    // SEPT_VE_DISABLE (bit 28) is set on production GCP TDs.
    assert!(!is_debug_td(&[0, 0, 0, 0x10, 0, 0, 0, 0]));
    // DEBUG is bit 0 of byte 0, not the top bit of the last byte.
    assert!(!is_debug_td(&[0, 0, 0, 0, 0, 0, 0, 0x01]));
    assert!(!is_debug_td(&[0x02, 0, 0, 0, 0, 0, 0, 0]));
}

#[test]
fn a_real_production_quote_is_not_a_debug_td() {
    assert!(!is_debug_td(&tdx_quote().body.tdattributes));
}

/// The parser indexes past a short input once the header parses, so a
/// header-only "quote" must be refused, not crash the caller.
#[test]
fn a_truncated_quote_is_refused_rather_than_crashing() {
    let mut header = vec![4_u8, 0, 2, 0, 0x81, 0, 0, 0];
    header.resize(48, 0);
    for len in [0, 1, 8, 48, 100, 631] {
        let mut bytes = header.clone();
        bytes.resize(len, 0);
        assert!(
            matches!(
                parse_tdx_quote(&bytes),
                Err(AttestationError::QuoteParsingFailed(_))
            ),
            "{len} bytes"
        );
    }
    let mut v5 = header;
    v5[0] = 5;
    v5.resize(640, 0);
    assert!(parse_tdx_quote(&v5).is_err());
}

/// The fields admission compares are the quote's own bytes, hex-encoded.
#[test]
fn a_parsed_quote_converts_with_its_measurements_and_report_data() {
    let parsed = parse_tdx_quote(QUOTE).expect("fixture parses");
    let (mrtd, report_data) = (parsed.body.mrtd, parsed.report_input_data());
    let quote = to_quote(parsed).expect("fixture converts");
    assert_eq!(quote.body.mrtd, hex::encode(mrtd));
    assert_eq!(quote.body.reportdata, hex::encode(report_data));
    assert_eq!(quote.body.tdx_version, "1.0");
}

/// The JSON a parsed quote becomes is a wire format (mero-kms and mero-tee
/// read it). The fixture is what the previous parser (`tdx-quote` 0.0.5)
/// produced for the same quote, so this pins the replacement byte for byte.
#[test]
fn a_parsed_quote_serializes_exactly_as_before() {
    let quote = to_quote(parse_tdx_quote(QUOTE).expect("fixture parses")).expect("converts");
    let expected: serde_json::Value =
        serde_json::from_slice(include_bytes!("../../tests/fixtures/tdx_quote.json"))
            .expect("golden JSON");
    assert_eq!(serde_json::to_value(&quote).expect("serializes"), expected);
}

/// Every prefix of a real quote that cuts into its signature data is refused;
/// none panics or reads past its end. Bytes after the signature data (the
/// fixture has 70 of padding) are not read, as before.
#[test]
fn every_truncation_of_a_real_quote_is_refused() {
    let signature_len = u32::from_le_bytes(QUOTE[632..636].try_into().expect("4 bytes"));
    let end = 636 + usize::try_from(signature_len).expect("fits");
    assert!(parse_tdx_quote(&QUOTE[..end]).is_ok());
    for len in 0..end {
        assert!(parse_tdx_quote(&QUOTE[..len]).is_err(), "{len} bytes");
    }
}

/// A declared length larger than what follows is refused, not trusted.
#[test]
fn a_signature_length_past_the_end_is_refused() {
    let mut bytes = QUOTE.to_vec();
    let at = 48 + 584;
    bytes[at..at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(matches!(
        parse_tdx_quote(&bytes),
        Err(AttestationError::QuoteParsingFailed(_))
    ));
}

#[test]
fn a_quote_from_another_tee_or_key_type_is_refused() {
    let mut sgx = QUOTE.to_vec();
    sgx[4] = 0x00; // tee type 0: SGX
    assert!(parse_tdx_quote(&sgx).is_err());
    let mut key = QUOTE.to_vec();
    key[2] = 3; // ECDSA-384
    assert!(parse_tdx_quote(&key).is_err());
}

/// v5 wraps the body in a type and size; type 3 is a TD 1.5 report, which
/// adds `TEE_TCB_SVN_2` and `MRSERVICETD`.
#[test]
fn a_v5_quote_reads_a_td15_body() {
    let (header, rest) = QUOTE.split_at(48);
    let (body, signature) = rest.split_at(584);
    let mut v5 = header.to_vec();
    v5[0] = 5;
    v5.extend_from_slice(&3_u16.to_le_bytes());
    v5.extend_from_slice(&648_u32.to_le_bytes());
    v5.extend_from_slice(body);
    v5.extend_from_slice(&[0xaa; 16]);
    v5.extend_from_slice(&[0xbb; 48]);
    v5.extend_from_slice(signature);

    let quote = to_quote(parse_tdx_quote(&v5).expect("v5 parses")).expect("converts");
    assert_eq!(quote.header.version, 5);
    assert_eq!(quote.body.tdx_version, "1.5");
    assert_eq!(quote.body.tee_tcb_svn_2, Some("aa".repeat(16)));
    assert_eq!(quote.body.mrservicetd, Some("bb".repeat(48)));
    let v4 = to_quote(parse_tdx_quote(QUOTE).expect("v4 parses")).expect("converts");
    assert_eq!(quote.body.rtmr3, v4.body.rtmr3);
    assert_eq!(quote.attestation_key, v4.attestation_key);

    // A body size that does not match its type is refused.
    let mut wrong = v5.clone();
    wrong[50..54].copy_from_slice(&584_u32.to_le_bytes());
    assert!(parse_tdx_quote(&wrong).is_err());
}
