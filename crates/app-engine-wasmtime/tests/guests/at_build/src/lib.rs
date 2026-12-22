//! Test guest: a table costly to fill, filled by `#[app::at_build]`. `entry` answers from it,
//! `entryFilledNow` fills one of its own first, `bump` counts in memory the build kept.

use std::cell::{Cell, RefCell};

use calimero_sdk::prelude::*;

const ENTRIES: u32 = 100_000;

thread_local! {
    static TABLE: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
    static BUMPS: Cell<u32> = const { Cell::new(0) };
}

fn fill() -> Vec<u32> {
    let mut last = 1_u32;
    (0..ENTRIES)
        .map(|i| {
            last = last.wrapping_mul(1_664_525).wrapping_add(i);
            last
        })
        .collect()
}

#[app::at_build]
fn warm() {
    TABLE.set(fill());
    BUMPS.set(41);
}

#[app::state(version = 1)]
pub struct Tables {}

#[app::logic]
impl Tables {
    #[app::init]
    pub fn init() -> app::Result<Self> {
        Ok(Self::load())
    }

    #[app::view]
    pub fn entry(&self, at: u32) -> app::Result<Option<u32>> {
        Ok(TABLE.with_borrow(|t| t.get(at as usize).copied()))
    }

    #[app::view]
    pub fn entry_filled_now(&self, at: u32) -> app::Result<Option<u32>> {
        Ok(fill().get(at as usize).copied())
    }

    #[app::view]
    pub fn bump(&self) -> app::Result<u32> {
        BUMPS.set(BUMPS.get() + 1);
        TABLE.with_borrow_mut(Vec::clear);
        Ok(BUMPS.get())
    }
}
