use serde_json::json;

use super::*;
use crate::test_support::abi;

#[test]
fn snake_names() {
    assert_eq!(snake("roomId"), "room_id");
    assert_eq!(snake("getOrInsert"), "get_or_insert");
    assert_eq!(snake("from"), "from_");
    assert_eq!(snake("len"), "len");
}

#[test]
fn app_methods_keep_clear_of_the_class_s_own_names() {
    let abi = abi(json!({
        "abiVersion": 1,
        "methods": {
            "_call": { "kind": "call", "params": [] },
            "getX": { "kind": "view", "params": [] },
            "get_x": { "kind": "view", "params": [] },
        },
    }));
    let py = module(&abi, "AppClient");
    assert!(
        py.contains("    def _call_(self, *, idempotency_key"),
        "{py}"
    );
    assert!(py.contains("    def get_x(self, *,"), "{py}");
    assert!(py.contains("    def get_x_(self, *,"), "{py}");
}
