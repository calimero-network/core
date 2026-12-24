//! The inbound fixture's handlers on the real engine, as the node runs them once a request
//! passed its checks (`TestApp::inbound`).

#![cfg(not(target_arch = "wasm32"))]

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use calimero_app_build::build_component;
use calimero_sdk::inbound::InboundRequest;
use calimero_sdk::testing::{inbound, Failure, Org, TestApp};
use serde_json::json;

fn component() -> &'static [u8] {
    static BUILT: OnceLock<Vec<u8>> = OnceLock::new();
    BUILT.get_or_init(|| {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let target = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("inbound-guest");
        build_component(dir, &target)
            .unwrap_or_else(|e| panic!("build inbound: {e}"))
            .component
    })
}

fn app() -> TestApp {
    TestApp::new(component(), Org::new().members(["bob"]), 1_700_000_000_000)
}

#[test]
fn an_event_is_applied_once_and_the_secret_reaches_only_the_nodes_check() {
    let mut t = app();
    let _ok = t
        .as_("owner")
        .call("setSecrets", json!({ "secrets": ["whsec_1"] }))
        .unwrap();
    assert_eq!(
        t.inbound_secret("webhookSecret", "stripe").unwrap(),
        json!(["whsec_1"])
    );
    let body = br#"{"id":"evt_1","type":"invoice.paid"}"#;
    let req = inbound::stripe_request("stripe", "whsec_1", 1_700_000_000, body);
    let first = t.inbound("stripe", req.clone()).unwrap();
    assert_eq!(first["status"], 200);
    assert_eq!(first["body"], "eyJhcHBsaWVkIjp0cnVlfQ==", "{first}");
    let again = t.inbound("stripe", req).unwrap();
    assert_eq!(again["body"], "eyJhcHBsaWVkIjpmYWxzZX0=", "{again}");
    assert_eq!(t.as_("bob").view("applied", json!({})).unwrap(), json!("1"));

    // No other caller reaches a handler or the secret method.
    for method in ["stripe", "open", "webhookSecret"] {
        let refused = t.as_("owner").call(method, json!({})).unwrap_err();
        assert!(
            matches!(&refused, Failure::App { code, .. } if code == "Forbidden"),
            "{method}: {refused:?}"
        );
    }
    // The handler checks the node verified the request.
    let unverified = InboundRequest {
        route: "stripe".into(),
        method: "POST".into(),
        body: body.to_vec(),
        ..InboundRequest::default()
    };
    assert!(t.inbound("stripe", unverified).is_err());
}
