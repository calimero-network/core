use super::KmsEvidence;

fn sample() -> KmsEvidence {
    KmsEvidence {
        kms_host: "kms.example:8080".into(),
        release: "2.4.1".into(),
        profile: Some("locked-read-only".into()),
        mrtd: "aa".repeat(48),
        rtmr0: "00".repeat(48),
        rtmr1: "11".repeat(48),
        rtmr2: "22".repeat(48),
        rtmr3: "33".repeat(48),
        tcb_status: Some("UpToDate".into()),
        quote_sha256: "44".repeat(32),
        verified_at: 1_790_000_000,
        mock: false,
    }
}

/// The JSON a node reports and a verifier hashes: camelCase, and an
/// absent profile or TCB status (or a real quote's `mock`) left out.
#[test]
fn the_evidence_serializes_in_its_published_shape() {
    let json = serde_json::to_value(sample()).unwrap();
    assert_eq!(json["kmsHost"], "kms.example:8080");
    assert_eq!(json["quoteSha256"], "44".repeat(32));
    assert_eq!(json["verifiedAt"], 1_790_000_000_u64);
    assert!(
        json.get("mock").is_none(),
        "a real quote names no mock flag"
    );

    let bare = KmsEvidence {
        profile: None,
        tcb_status: None,
        ..sample()
    };
    let json = serde_json::to_value(bare).unwrap();
    assert!(json.get("profile").is_none());
    assert!(json.get("tcbStatus").is_none());
}

#[test]
fn an_unknown_field_is_refused() {
    let mut json = serde_json::to_value(sample()).unwrap();
    json["extra"] = serde_json::json!(1);
    assert!(serde_json::from_value::<KmsEvidence>(json).is_err());
}
