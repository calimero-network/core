//! A host that cannot reserve 4 GiB per pool slot still runs apps. Its own test binary:
//! the address-space limit it sets holds for the whole process.

#![allow(
    clippy::unwrap_used,
    reason = "a test's panic is its report; clippy.toml exempts #[test] fns, not their helpers"
)]

mod common;

use calimero_app_engine_wasmtime::SLOT_RESERVATION_BYTES;
use calimero_app_host::{Budget, Engine, InvocationKind};

use common::{assert_ok, engine, guest, host};

/// Well under the 256 slots x (4 GiB + guard) the pool asks for, well over what the
/// bounds-checked pool (256 x (64 MiB + guard)), the build and the test runner need.
const ADDRESS_SPACE_LIMIT: u64 = 256 << 30;

#[test]
fn an_engine_without_the_address_space_falls_back_to_bounds_checked_slots() {
    let component = guest("crunch");

    // No engine with the full pool may exist first: its epoch thread keeps the pool's
    // address space mapped after the engine is dropped.
    let limit = libc::rlimit {
        rlim_cur: ADDRESS_SPACE_LIMIT,
        rlim_max: ADDRESS_SPACE_LIMIT,
    };
    // SAFETY: setrlimit reads the struct it is given.
    if unsafe { libc::setrlimit(libc::RLIMIT_AS, &limit) } != 0 {
        // macOS refuses any RLIMIT_AS change (EINVAL): the fallback cannot be provoked there.
        eprintln!("skipped: {}", std::io::Error::last_os_error());
        return;
    }

    let cache = tempfile::tempdir().unwrap();
    let engine = engine(cache.path());
    assert_ne!(engine.memory_reservation(), SLOT_RESERVATION_BYTES);
    assert_eq!(engine.memory_reservation(), 64 << 20);
    let app = engine.prepare("crunch", &component).unwrap();
    let out = engine.invoke(
        &app,
        host(InvocationKind::Call, "sieve", b""),
        Budget {
            fuel: 50_000_000_000,
            ..Budget::call()
        },
    );
    assert_ok(&out);
    assert_eq!(out.result, 564_163_u64.to_le_bytes());
}
