//! The node's package check over a raw wasm ABI, built into `@calimero-network/mero-js/mpk`.
//!
//! The host calls `alloc(n)`, writes the runtime version (UTF-8 semver) followed by the `.mpk`
//! bytes at the returned pointer, calls `verify(runtime_len)` (0 accepts, 1 refuses), and reads
//! the refusal text at `out_ptr()` for `out_len()` bytes. Memory may grow in `alloc`, so the
//! host reads its view after it.

use std::cell::RefCell;
use std::sync::Arc;

use calimero_bundle::verify_package;
use semver::Version;

thread_local! {
    static INPUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static OUTPUT: RefCell<String> = const { RefCell::new(String::new()) };
}

/// `runtime_len` bytes of semver, then the package.
fn check(input: &[u8], runtime_len: usize) -> Result<(), String> {
    let (runtime, mpk) = input
        .split_at_checked(runtime_len)
        .ok_or("the runtime version is longer than the input")?;
    let runtime = std::str::from_utf8(runtime)
        .map_err(|e| e.to_string())
        .and_then(|s| Version::parse(s).map_err(|e| format!("invalid runtime version: {e}")))?;
    verify_package(Arc::from(mpk), &runtime)
        .map(|_| ())
        .map_err(|e| format!("{e:#}"))
}

#[no_mangle]
pub extern "C" fn alloc(len: usize) -> *mut u8 {
    INPUT.with_borrow_mut(|input| {
        input.clear();
        input.resize(len, 0);
        input.as_mut_ptr()
    })
}

#[no_mangle]
pub extern "C" fn verify(runtime_len: usize) -> u32 {
    let verdict = INPUT.with_borrow(|input| check(input, runtime_len));
    let refused = verdict.is_err();
    OUTPUT.with_borrow_mut(|out| *out = verdict.err().unwrap_or_default());
    u32::from(refused)
}

#[no_mangle]
pub extern "C" fn out_ptr() -> *const u8 {
    OUTPUT.with_borrow(|out| out.as_ptr())
}

#[no_mangle]
pub extern "C" fn out_len() -> usize {
    OUTPUT.with_borrow(String::len)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_runtime_that_is_not_semver_is_refused() {
        assert!(check(b"1.0", 3)
            .unwrap_err()
            .starts_with("invalid runtime version"));
    }

    #[test]
    fn a_runtime_length_past_the_input_is_refused() {
        assert!(check(b"1.0.0", 9).is_err());
    }

    #[test]
    fn a_pre_release_runtime_parses_and_the_package_is_then_judged() {
        let err = check(b"1.0.0-rc.44not an mpk", 12).unwrap_err();
        assert!(!err.starts_with("invalid runtime version"), "{err}");
    }
}
