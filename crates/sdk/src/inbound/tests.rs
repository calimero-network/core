use serde_json::json;

use super::*;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// RFC 4231 test case 2 ("Jefe"), and case 6 (a key longer than the block).
#[test]
fn hmac_matches_the_rfc_4231_vectors() {
    let (key, data) = (b"Jefe", b"what do ya want for nothing?");
    assert_eq!(
        hex(&hmac(Hmac::Sha256, key, data)),
        "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
    );
    assert_eq!(
        hex(&hmac(Hmac::Sha512, key, data)),
        "164b7a7bfcf819e2e395fbe73b56e0a387bd64222e831fd610270cd7ea2505549758bf75c05a994a6d034f65f8f0e6fdcaeab1a34d4a6b4b636e070a38bce737"
    );
    let long = [0xaa; 131];
    let msg = b"Test Using Larger Than Block-Size Key - Hash Key First";
    assert_eq!(
        hex(&hmac(Hmac::Sha256, &long, msg)),
        "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
    );
    let tag = hmac(Hmac::Sha256, key, data);
    assert!(verify_hmac(Hmac::Sha256, key, data, &tag));
    assert!(!verify_hmac(Hmac::Sha256, key, b"other", &tag));
    assert!(!verify_hmac(Hmac::Sha256, key, data, &tag[..31]));
}

#[test]
fn forms_and_queries_decode_in_order() {
    let req = InboundRequest {
        body: b"From=%2B15551234&Body=hi+there&Empty=".to_vec(),
        query: "a=1&b=%C3%A9".into(),
        ..InboundRequest::default()
    };
    assert_eq!(
        req.form().unwrap(),
        vec![
            ("From".into(), "+15551234".into()),
            ("Body".into(), "hi there".into()),
            ("Empty".into(), String::new()),
        ]
    );
    assert_eq!(
        req.query_pairs().unwrap(),
        vec![("a".into(), "1".into()), ("b".into(), "\u{e9}".into())]
    );
    let bad = InboundRequest {
        body: b"a=%zz".to_vec(),
        ..InboundRequest::default()
    };
    assert_eq!(bad.form().unwrap_err().code.as_str(), "BadBody");
}

#[test]
fn a_header_is_found_in_any_case() {
    let req = InboundRequest {
        headers: vec![("stripe-signature".into(), "t=1,v1=ab".into())],
        ..InboundRequest::default()
    };
    assert_eq!(req.header("Stripe-Signature"), Some("t=1,v1=ab"));
    assert_eq!(req.header("x-other"), None);
}

#[test]
fn a_response_is_the_json_the_node_reads() {
    let r = InboundResponse::text("ok");
    assert_eq!(
        serde_json::to_value(&r).unwrap(),
        json!({ "status": 200, "headers": [["content-type", "text/plain; charset=utf-8"]], "body": "b2s=" })
    );
    let r = InboundResponse::redirect("https://example.com/done");
    assert_eq!(r.status, 303);
    assert_eq!(
        r.headers,
        vec![("location".into(), "https://example.com/done".into())]
    );
    assert_eq!(InboundResponse::accepted().status, 202);
}
