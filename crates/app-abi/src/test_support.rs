//! What the unit tests share.

use serde_json::{json, Value};

use crate::AppAbi;

/// `json` read as an ABI.
pub(crate) fn abi(json: Value) -> AppAbi {
    AppAbi::from_json(&json).expect("a test's ABI reads")
}

/// An ABI with no methods, kept for the whole test run: the generators' state borrows it.
pub(crate) fn empty_abi() -> &'static AppAbi {
    Box::leak(Box::new(abi(json!({ "abiVersion": 1, "methods": {} }))))
}
