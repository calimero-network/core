//! Which components a replica engine installs: listed imports (older patches included), an
//! ABI, and no more memories than a toolchain defines.

use calimero_app_build::ABI_SECTION;
use calimero_app_host::{Engine, PrepareError};

use crate::common::{assert_ok, guest};
use crate::fixture::Fixture;

/// Fails unless `prepared` was refused for an import starting with `prefix`.
#[track_caller]
fn assert_forbidden<T>(prepared: Result<T, PrepareError>, prefix: &str) {
    match prepared {
        Err(PrepareError::ForbiddenImport(name)) => {
            assert!(name.starts_with(prefix), "{name}");
        }
        Err(other) => panic!("expected ForbiddenImport, got {other}"),
        Ok(_) => panic!("expected ForbiddenImport, got a prepared app"),
    }
}

#[test]
fn unlisted_import_is_refused_at_prepare() {
    let fx = Fixture::new();
    assert_forbidden(
        fx.engine
            .prepare("insecure-hash", &guest("insecure_random")),
        "wasi:random/insecure",
    );
}

#[test]
fn an_older_wasi_patch_of_a_stubbed_interface_is_accepted() {
    let fx = Fixture::new();
    let component = guest("global_counter");
    let imports = calimero_app_build::imports_of(&component).unwrap();
    assert!(
        imports.iter().any(|i| i == "wasi:cli/stdin@0.2.9"),
        "{imports:?}"
    );
    let app = fx.engine.prepare("gc", &component).expect("accepted");
    assert_ok(&fx.call(&app, "bump", b""));
}

#[test]
fn a_component_built_against_0_5_0_is_refused_at_prepare() {
    let fx = Fixture::new();
    let component = guest("legacy_050");
    let imports = calimero_app_build::imports_of(&component).unwrap();
    assert!(
        imports.iter().any(|i| i == "calimero:app/storage@0.5.0"),
        "{imports:?}"
    );
    let err = fx.engine.prepare("legacy", &component).err();
    assert!(err.is_some(), "a component of the earlier WIT minor links");
}

#[test]
fn a_component_that_imports_a_removed_runs_function_is_refused_at_prepare() {
    let err = Fixture::new()
        .engine
        .prepare("publisher-hash", &guest("removed_publish"))
        .err()
        .expect("a component importing runs.publish");
    assert!(
        matches!(&err, PrepareError::Compile(m)
            if m.contains("calimero:app/runs@1.0.0") && m.contains("not found in the linker")),
        "the refusal names the instance the host no longer matches: {err:?}"
    );
}

#[test]
fn a_component_without_an_abi_is_refused() {
    let fx = Fixture::new();
    let stripped = strip_custom_section(&guest("spin"), ABI_SECTION);
    assert!(matches!(
        fx.engine.prepare("no-abi", &stripped),
        Err(PrepareError::NoAbi)
    ));
}

#[test]
fn an_extra_memory_is_refused_at_prepare() {
    let fx = Fixture::new();
    let one_module_two_memories =
        "(component (core module $m (memory 1) (memory 1)) (core instance (instantiate $m)))";
    let two_modules_one_memory_each = "(component
        (core module $a (memory 1)) (core module $b (memory 1))
        (core instance (instantiate $a)) (core instance (instantiate $b)))";
    for text in [one_module_two_memories, two_modules_one_memory_each] {
        let component = with_abi(wat::parse_str(text).expect("wat"));
        match fx.engine.prepare("mm", &component) {
            Err(PrepareError::Compile(reason)) => {
                assert!(reason.contains("2 memories"), "{reason}");
            }
            Err(other) => panic!("expected a compile refusal, got {other}"),
            Ok(_) => panic!("expected a compile refusal, got a prepared app"),
        }
    }
}

// --- component bytes -----------------------------------------------------------------------

/// Bytes before a component's first section: magic, version and layer.
const HEADER_BYTES: usize = 8;
/// The id of a custom section.
const CUSTOM_SECTION: u8 = 0;

/// `bytes` without its top-level custom section `name`.
fn strip_custom_section(bytes: &[u8], name: &str) -> Vec<u8> {
    let mut out = bytes[..HEADER_BYTES].to_vec();
    let mut pos = HEADER_BYTES;
    while pos < bytes.len() {
        let id = bytes[pos];
        let (len, used) = read_leb(&bytes[pos + 1..]);
        let end = pos + 1 + used + len;
        let content = &bytes[pos + 1 + used..end];
        let is_target = id == CUSTOM_SECTION && {
            let (name_len, name_used) = read_leb(content);
            &content[name_used..name_used + name_len] == name.as_bytes()
        };
        if !is_target {
            out.extend_from_slice(&bytes[pos..end]);
        }
        pos = end;
    }
    out
}

/// `component` with a top-level ABI custom section holding a minimal valid ABI.
fn with_abi(mut component: Vec<u8>) -> Vec<u8> {
    let name = ABI_SECTION.as_bytes();
    let data = br#"{"abiVersion":1,"methods":{}}"#;
    let mut content = write_leb(name.len());
    content.extend_from_slice(name);
    content.extend_from_slice(data);
    component.push(CUSTOM_SECTION);
    component.extend(write_leb(content.len()));
    component.extend(content);
    component
}

/// The unsigned LEB128 at the start of `bytes`, and how many bytes it took.
fn read_leb(bytes: &[u8]) -> (usize, usize) {
    let mut value = 0usize;
    for (i, byte) in bytes.iter().enumerate() {
        value |= usize::from(byte & 0x7f) << (7 * i);
        if byte & 0x80 == 0 {
            return (value, i + 1);
        }
    }
    panic!("bad leb")
}

/// `value` as unsigned LEB128.
fn write_leb(mut value: usize) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return out;
        }
        out.push(byte | 0x80);
    }
}

#[test]
fn a_component_built_on_the_earlier_wit_minor_installs_and_runs() {
    let fx = Fixture::new();
    let component = guest("earlier_minor");
    let imports = calimero_app_build::imports_of(&component).unwrap();
    assert!(
        imports.iter().any(|i| i == "calimero:app/storage@1.0.8"),
        "{imports:?}"
    );
    let app = fx.engine.prepare("earlier", &component).expect("accepted");
    assert_ok(&fx.call(&app, "read", b"k"));
}

#[test]
fn a_component_importing_rebuild_of_the_earlier_minor_is_refused_at_prepare() {
    let fx = Fixture::new();
    assert_forbidden(
        fx.engine.prepare("old-rebuild", &guest("earlier_rebuild")),
        "calimero:app/rebuild@1.0",
    );
}
