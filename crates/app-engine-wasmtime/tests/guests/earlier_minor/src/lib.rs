//! Test guest built on the 1.0 world: it reads one key, so a 1.1 node must still install and run it.

use calimero::app::storage;

wit_bindgen::generate!({
    path: "wit",
    world: "app",
    generate_all,
});

const ABI_JSON: &[u8] = br#"{"abiVersion":1,"world":"calimero:app@1.0.8","methods":{"read":{"kind":"call"}}}"#;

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
        Ok(storage::get(&args).unwrap_or_default())
    }
}

export!(App);
