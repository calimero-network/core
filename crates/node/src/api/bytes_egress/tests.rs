//! Tests of how a log row names its caller and what an export entry carries.

use super::*;

#[test]
fn an_export_of_any_number_of_files_fits_one_entry_and_counts_them_all() {
    let refs: Vec<String> = (0..100_000).map(|n| format!("{n:064x}")).collect();
    let args = exported_args(refs.clone(), &"a".repeat(64), u64::MAX, true);
    let encoded = serde_json::to_vec(&args).unwrap().len();
    assert!(encoded < calimero_log::MAX_ENTRY_BYTES, "{encoded} bytes");
    assert_eq!(args["refs"], json!(refs[..MAX_EGRESS_ROW_REFS]));
    assert_eq!(args["refCount"], 100_000);
    assert_eq!(args["whole"], true);
}

#[test]
fn a_row_names_anonymous_callers_as_a_visitor_key_or_public() {
    let visitor = Caller::Visitor {
        link: "l".to_owned(),
        key: "ab".to_owned(),
    };
    assert_eq!(named(&visitor), "visitor:ab");
    assert_eq!(named(&Caller::Public), "public");
}
