//! Test guest that imports `runs.publish`, which the 0.10.0 world does not have: a node refuses it.

use calimero::app::runs;

wit_bindgen::generate!({
    path: "wit",
    world: "app",
    generate_all,
});

const ABI_JSON: &[u8] = br#"{"abiVersion":1,"world":"calimero:app@0.10.0","methods":{"go":{"kind":"call"}}}"#;

#[link_section = "calimero:abi"]
#[used]
static ABI: [u8; ABI_JSON.len()] = {
    let mut out = [0u8; ABI_JSON.len()];
    let mut i = 0;
    while i < ABI_JSON.len() {
        out[i] = ABI_JSON[i];
        i += 1;
    }
    out
};

struct App;

impl Guest for App {
    fn handle(_kind: InvocationKind, _method: String, args: Vec<u8>) -> Result<Vec<u8>, AppError> {
        runs::publish(&String::from_utf8_lossy(&args))
            .map(String::into_bytes)
            .map_err(|message| AppError { code: "Publish".into(), message })
    }
}

export!(App);
