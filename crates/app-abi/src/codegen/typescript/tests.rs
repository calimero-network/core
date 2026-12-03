use serde_json::json;

use super::*;
use crate::test_support::abi;

#[test]
fn an_app_type_named_like_the_module_s_own_is_renamed() {
    let abi = abi(json!({
        "abiVersion": 1,
        "methods": { "get": { "kind": "view", "params": [], "returns": "CallOptions" } },
    }));
    let ts = module(&abi, "AppClient");
    assert!(
        ts.contains("export type CallOptionsType = unknown;"),
        "{ts}"
    );
    assert!(ts.contains("Promise<CallOptionsType>"), "{ts}");
    assert_eq!(ts.matches("export interface CallOptions ").count(), 1);
}

#[test]
fn a_method_named_raw_keeps_its_name_and_the_whole_answers_move() {
    let abi = abi(json!({
        "abiVersion": 1,
        "methods": { "raw": { "kind": "view", "params": [], "returns": "string" } },
    }));
    let ts = module(&abi, "AppClient");
    assert!(
        ts.contains("  async raw(options: ViewOptions = {}): Promise<string> {"),
        "{ts}"
    );
    assert!(ts.contains("  readonly rawAnswers: AppRawApi;"), "{ts}");
    assert!(ts.contains("this.rawAnswers = {"), "{ts}");
}

#[test]
fn init_args_are_declared_only_when_init_takes_some() {
    let none = abi(json!({
        "abiVersion": 1,
        "methods": { "init": { "kind": "init", "params": [] } },
    }));
    assert!(!module(&none, "AppClient").contains("InitArgs"));
    let some = abi(json!({
        "abiVersion": 1,
        "methods": {
            "init": { "kind": "init", "params": [["limit", "u64"], ["note", "option<string>"]] },
            "get": { "kind": "view", "params": [], "returns": "InitArgs" },
        },
    }));
    let ts = module(&some, "AppClient");
    assert!(
        ts.contains("export interface InitArgs {\n  limit: string;\n  note?: string | null;\n}"),
        "{ts}"
    );
    assert!(ts.contains("export type InitArgsType = unknown;"), "{ts}");
}
