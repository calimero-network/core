use serde_json::json;

use super::*;

/// A wasm module holding only the ABI custom section.
fn wasm_with_abi(abi: &Value) -> Vec<u8> {
    let data = serde_json::to_vec(abi).unwrap();
    let mut section = Vec::new();
    section.push(u8::try_from(ABI_SECTION.len()).unwrap());
    section.extend_from_slice(ABI_SECTION.as_bytes());
    section.extend_from_slice(&data);
    let mut out = b"\0asm\x01\0\0\0".to_vec();
    out.push(0);
    let mut len = section.len();
    loop {
        let byte = u8::try_from(len & 0x7f).unwrap();
        len >>= 7;
        if len == 0 {
            out.push(byte);
            break;
        }
        out.push(byte | 0x80);
    }
    out.extend_from_slice(&section);
    out
}

fn abi() -> Value {
    json!({ "abiVersion": 1, "methods": { "len": { "kind": "view", "params": [], "returns": "u64" } } })
}

#[test]
fn json_wasm_and_bundle() {
    let from_json = load_bytes(&serde_json::to_vec(&abi()).unwrap(), None).unwrap();
    assert_eq!(from_json.len(), 1);

    let wasm = wasm_with_abi(&abi());
    let from_wasm = load_bytes(&wasm, None).unwrap();
    assert_eq!(from_wasm[0].abi, from_json[0].abi);

    let manifest = json!({
        "version": "1.0", "package": "com.example.kv", "appVersion": "1.0.0",
        "minRuntimeVersion": "0.0.1",
        "wasm": { "path": "app.wasm", "hash": "00", "size": wasm.len() },
    });
    let mut tar = tar::Builder::new(Vec::new());
    for (name, data) in [
        ("manifest.json", serde_json::to_vec(&manifest).unwrap()),
        ("app.wasm", wasm),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, name, data.as_slice()).unwrap();
    }
    let tar = tar.into_inner().unwrap();
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    std::io::Write::write_all(&mut gz, &tar).unwrap();
    let from_mpk = load_bytes(&gz.finish().unwrap(), None).unwrap();
    assert_eq!(from_mpk[0].abi, from_json[0].abi);
    assert_eq!(from_mpk[0].service, None);
    assert_eq!(from_mpk[0].package.as_deref(), Some("com.example.kv"));
}

#[test]
fn a_wasm_without_the_section_is_refused() {
    let err = load_bytes(b"\0asm\x01\0\0\0", None).unwrap_err();
    assert!(err.to_string().contains("no calimero:abi section"));
}
