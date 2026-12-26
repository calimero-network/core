//! Reading a component's top level, and moving its `calimero:abi` section there.
//!
//! The Rust toolchain puts the custom section an app declares inside the nested core module.
//! [`lift_abi`] moves it to the component's top level, so a reader looks in one place. It is
//! byte surgery on section boundaries: every other section is copied as it is, never
//! re-encoded.
//!
//! ```text
//! cargo's component                  after lift_abi
//! ┌──────────────────────────┐       ┌──────────────────────────┐
//! │ header                   │       │ header                   │
//! │ module ┌───────────────┐ │       │ module ┌───────────────┐ │
//! │        │ code, data, … │ │  ──▶  │        │ code, data, … │ │
//! │        │ calimero:abi  │ │       │        └───────────────┘ │
//! │        └───────────────┘ │       │ imports, exports, …      │
//! │ imports, exports, …      │       │ calimero:abi             │
//! └──────────────────────────┘       └──────────────────────────┘
//! ```

use eyre::{bail, ensure, eyre, Result as EyreResult};
use serde_json::Value;
use wasmparser::{ComponentTypeRef, Parser, Payload};

/// Name of the custom section carrying the app's ABI JSON.
pub const ABI_SECTION: &str = "calimero:abi";

/// The magic number and version that open every module and component.
const HEADER_LEN: usize = 8;
/// The custom section's id, in a module and in a component alike.
const SECTION_CUSTOM: u8 = 0;
/// A component's nested core module.
const SECTION_MODULE: u8 = 1;
/// A component's nested component.
const SECTION_COMPONENT: u8 = 4;
/// The unit of a memory's size.
const WASM_PAGE: u64 = 65_536;

/// The component's top-level imports, fully qualified (`calimero:app/storage@1.1.1`).
pub fn imports_of(component: &[u8]) -> EyreResult<Vec<String>> {
    let mut imports = Vec::new();
    for payload in Parser::new(0).parse_all(component) {
        let Payload::ComponentImportSection(reader) = payload? else {
            continue;
        };
        for import in reader {
            let import = import?;
            // Type imports (a bare `invocation-kind`) are not interfaces.
            if matches!(import.ty, ComponentTypeRef::Instance(_)) {
                imports.push(import.name.full_name().into_owned());
            }
        }
    }
    Ok(imports)
}

/// The ABI JSON in the component's top-level `calimero:abi` section; nested ones are ignored.
pub fn abi_of(component: &[u8]) -> EyreResult<Option<Value>> {
    for payload in Parser::new(0).parse_all(component) {
        if let Payload::CustomSection(section) = payload? {
            if section.name() == ABI_SECTION {
                return Ok(Some(serde_json::from_slice(section.data())?));
            }
        }
    }
    Ok(None)
}

/// The bytes of memory the largest module in the component starts with.
pub(crate) fn initial_memory(component: &[u8]) -> EyreResult<u64> {
    let mut most = 0;
    for payload in Parser::new(0).parse_all(component) {
        if let Payload::MemorySection(memories) = payload? {
            for memory in memories {
                most = most.max(memory?.initial.saturating_mul(WASM_PAGE));
            }
        }
    }
    Ok(most)
}

/// The component with its `calimero:abi` section replaced by `abi`, for tests that need a
/// component whose ABI says something its code does not.
pub fn with_abi(component: &[u8], abi: &Value) -> EyreResult<Vec<u8>> {
    let (mut out, _) = strip_abi(component)?;
    append_abi(&mut out, abi);
    Ok(out)
}

/// The component with its ABI, wherever it was nested, moved to the top level.
pub(crate) fn lift_abi(component: &[u8]) -> EyreResult<Vec<u8>> {
    let (mut out, abi) = strip_abi(component)?;
    if let Some(abi) = &abi {
        append_abi(&mut out, abi);
    }
    Ok(out)
}

/// The component with every core module in it for which `change` answers another replaced by
/// that answer.
pub(crate) fn map_modules(
    component: &[u8],
    change: &impl Fn(&[u8]) -> EyreResult<Option<Vec<u8>>>,
) -> EyreResult<Vec<u8>> {
    let mut out = component[..HEADER_LEN.min(component.len())].to_vec();
    for (id, content) in sections(component)? {
        let changed = match id {
            SECTION_MODULE => change(content)?,
            SECTION_COMPONENT => Some(map_modules(content, change)?),
            _ => None,
        };
        push_section(&mut out, id, changed.as_deref().unwrap_or(content));
    }
    Ok(out)
}

/// The binary (a module or component) without any `calimero:abi` section, at any depth, and
/// the ABI the last of them held.
fn strip_abi(bytes: &[u8]) -> EyreResult<(Vec<u8>, Option<Value>)> {
    // Sections 1 and 4 hold nested binaries only in a component (layer 1); in a core module
    // they are the type and table sections.
    let is_component = bytes.get(6..HEADER_LEN) == Some(&[1, 0]);
    let mut out = bytes[..HEADER_LEN.min(bytes.len())].to_vec();
    let mut abi = None;
    for (id, content) in sections(bytes)? {
        match id {
            SECTION_CUSTOM => match abi_payload(content)? {
                Some(json) => abi = Some(serde_json::from_slice(json)?),
                None => push_section(&mut out, id, content),
            },
            SECTION_MODULE | SECTION_COMPONENT if is_component => {
                let (inner, found) = strip_abi(content)?;
                abi = found.or(abi);
                push_section(&mut out, id, &inner);
            }
            _ => push_section(&mut out, id, content),
        }
    }
    Ok((out, abi))
}

/// The payload of a custom section's content when the section is `calimero:abi`.
fn abi_payload(content: &[u8]) -> EyreResult<Option<&[u8]>> {
    let (name_len, used) = read_leb(content)?;
    let Some(name) = content.get(used..used + name_len) else {
        return Ok(None);
    };
    Ok((name == ABI_SECTION.as_bytes()).then(|| &content[used + name_len..]))
}

/// Appends `abi` as a top-level `calimero:abi` custom section.
fn append_abi(out: &mut Vec<u8>, abi: &Value) {
    let mut content = Vec::new();
    push_leb(&mut content, ABI_SECTION.len());
    content.extend_from_slice(ABI_SECTION.as_bytes());
    // SAFETY: serializing a `Value` cannot fail.
    content.extend_from_slice(&serde_json::to_vec(abi).expect("Value serializes"));
    push_section(out, SECTION_CUSTOM, &content);
}

/// Splits a module or component into its `(id, content)` sections.
fn sections(bytes: &[u8]) -> EyreResult<Vec<(u8, &[u8])>> {
    ensure!(bytes.len() >= HEADER_LEN, "truncated wasm binary");
    let mut out = Vec::new();
    let mut pos = HEADER_LEN;
    while pos < bytes.len() {
        let id = bytes[pos];
        pos += 1;
        let (len, used) = read_leb(&bytes[pos..])?;
        pos += used;
        let end = pos
            .checked_add(len)
            .filter(|end| *end <= bytes.len())
            .ok_or_else(|| eyre!("section overruns the binary"))?;
        out.push((id, &bytes[pos..end]));
        pos = end;
    }
    Ok(out)
}

fn push_section(out: &mut Vec<u8>, id: u8, content: &[u8]) {
    out.push(id);
    push_leb(out, content.len());
    out.extend_from_slice(content);
}

/// An unsigned LEB128 `u32` (a section's length) and the bytes it took.
fn read_leb(bytes: &[u8]) -> EyreResult<(usize, usize)> {
    let mut value = 0usize;
    for (i, byte) in bytes.iter().enumerate().take(5) {
        value |= usize::from(byte & 0x7f) << (7 * i);
        if byte & 0x80 == 0 {
            return Ok((value, i + 1));
        }
    }
    bail!("bad section length")
}

fn push_leb(out: &mut Vec<u8>, mut value: usize) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}
