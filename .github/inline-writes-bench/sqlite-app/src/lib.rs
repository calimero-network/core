//! Notes in SQLite: a statement opens a database in memory, loads the row it names from the
//! app's state, runs its SQL and stores the row back. The base side of the bench builds this
//! file without the `at_build` attribute.

use std::cell::RefCell;

use calimero_sdk::prelude::*;
use rusqlite::{ffi, params, Connection, OptionalExtension as _};

thread_local! {
    static OPENED: RefCell<Option<Connection>> = const { RefCell::new(None) };
}

#[app::at_build]
fn open_ahead() {
    extern "C" fn zeros(_: *mut ffi::sqlite3_vfs, n: i32, out: *mut std::ffi::c_char) -> i32 {
        // SAFETY: SQLite hands a buffer of `n` bytes.
        unsafe { std::ptr::write_bytes(out, 0, n as usize) };
        n
    }
    // SAFETY: one thread; the VFS copied is SQLite's own and the copy is never freed.
    unsafe {
        let real = ffi::sqlite3_vfs_find(std::ptr::null());
        let mut quiet = Box::new(*real);
        quiet.zName = c"at-build".as_ptr();
        quiet.xRandomness = Some(zeros);
        assert_eq!(ffi::sqlite3_vfs_register(Box::leak(quiet), 1), 0);
        OPENED.set(Some(Connection::open_in_memory().unwrap()));
        assert_eq!(ffi::sqlite3_vfs_register(real, 1), 0);
        ffi::sqlite3_randomness(0, std::ptr::null_mut());
    }
}

#[app::error]
pub enum Error {
    Sql { message: String },
}

fn sql(e: rusqlite::Error) -> Error {
    Error::Sql {
        message: e.to_string(),
    }
}

#[app::state(version = 1)]
pub struct Notes {
    notes: UnorderedMap<String, String>,
}

impl Notes {
    /// A database holding the row of `key`, if there is one.
    fn open(&self, key: &str) -> app::Result<Connection> {
        let db = OPENED
            .take()
            .map_or_else(Connection::open_in_memory, Ok)
            .map_err(sql)?;
        db.execute_batch("CREATE TABLE notes (key TEXT PRIMARY KEY, value TEXT NOT NULL)")
            .map_err(sql)?;
        if let Some(value) = self.notes.get(&key.to_owned())? {
            let _ = db
                .execute("INSERT INTO notes VALUES (?1, ?2)", params![key, value])
                .map_err(sql)?;
        }
        Ok(db)
    }
}

#[app::logic]
impl Notes {
    #[app::init]
    pub fn init() -> app::Result<Self> {
        Ok(Self::load())
    }

    pub fn set(&mut self, key: String, value: String) -> app::Result<()> {
        let db = self.open(&key)?;
        let kept: String = db
            .query_row(
                "INSERT INTO notes VALUES (?1, ?2) \
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value RETURNING value",
                params![key, value],
                |r| r.get(0),
            )
            .map_err(sql)?;
        let _old = self.notes.insert(&key, &kept)?;
        Ok(())
    }

    #[app::view]
    pub fn get(&self, key: String) -> app::Result<Option<String>> {
        let db = self.open(&key)?;
        Ok(db
            .query_row("SELECT value FROM notes WHERE key = ?1", [&key], |r| r.get(0))
            .optional()
            .map_err(sql)?)
    }
}
