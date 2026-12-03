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
    let (mrtd, report_data) = (parsed.mrtd(), parsed.report_input_data());
    let quote = to_quote(parsed).expect("fixture converts");
    assert_eq!(quote.body.mrtd, hex::encode(mrtd));
    assert_eq!(quote.body.reportdata, hex::encode(report_data));
    assert_eq!(quote.body.tdx_version, "1.0");
}
