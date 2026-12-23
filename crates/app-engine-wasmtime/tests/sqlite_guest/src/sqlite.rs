//! Opening SQLite in an `#[app::at_build]` function, to copy into an app
//! ([Setup at build time](https://calimero-network.github.io/core/build/packaging-signing/#setup-at-build-time)).

use std::ffi::{c_char, c_int};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use calimero_sdk::env;
use rusqlite::{ffi, Connection};

/// Kept as false in the built component, so every run draws from the host.
static BUILDING: AtomicBool = AtomicBool::new(true);

/// A database in memory. SQLite keeps a random generator, reset here: one seeded during the
/// build would answer the same numbers in every run.
pub fn open_at_build() -> rusqlite::Result<Connection> {
    // SAFETY: a component has one thread; the VFS is a copy of SQLite's own and never freed.
    unsafe {
        let mut vfs = Box::new(*ffi::sqlite3_vfs_find(ptr::null()));
        vfs.zName = c"calimero".as_ptr();
        vfs.xRandomness = Some(randomness);
        assert_eq!(ffi::sqlite3_vfs_register(Box::leak(vfs), 1), ffi::SQLITE_OK);
    }
    let db = Connection::open_in_memory()?;
    // SAFETY: no buffer is written for a length of 0.
    unsafe { ffi::sqlite3_randomness(0, ptr::null_mut()) };
    BUILDING.store(false, Relaxed);
    Ok(db)
}

unsafe extern "C" fn randomness(_: *mut ffi::sqlite3_vfs, len: c_int, out: *mut c_char) -> c_int {
    let wanted = usize::try_from(len).unwrap_or(0);
    let bytes = if BUILDING.load(Relaxed) {
        vec![0; wanted]
    } else {
        env::random_bytes(wanted)
    };
    // SAFETY: SQLite hands a buffer of `len` bytes.
    unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), out.cast(), bytes.len()) };
    len
}
