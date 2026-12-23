//! Test guest: SQLite opened by `#[app::at_build]`. `draw` answers 16 random bytes of its own.

use std::cell::RefCell;

use calimero_sdk::prelude::*;
use rusqlite::Connection;

mod sqlite;

thread_local! {
    static OPENED: RefCell<Option<Connection>> = const { RefCell::new(None) };
}

#[app::at_build]
fn warm() {
    OPENED.set(Some(sqlite::open_at_build().unwrap()));
}

#[app::state(version = 1)]
pub struct Draws {}

#[app::logic]
impl Draws {
    #[app::init]
    pub fn init() -> app::Result<Self> {
        Ok(Self::load())
    }

    #[app::view]
    pub fn draw(&self) -> app::Result<String> {
        let db = OPENED.take().unwrap();
        Ok(db
            .query_row("SELECT hex(randomblob(16))", [], |row| row.get(0))
            .unwrap())
    }
}
