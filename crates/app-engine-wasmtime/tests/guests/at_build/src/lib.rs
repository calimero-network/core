//! Test guest: a table costly to fill, filled by `#[app::at_build]`. `entry` answers from it,
//! `entryFilledNow` fills one of its own first, `bump` counts in memory the build kept, and
//! `constructed` answers what a constructor set, `warm` changed and how often the first ran.

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

use calimero_sdk::prelude::*;

const ENTRIES: u32 = 100_000;

thread_local! {
    static TABLE: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
    static BUMPS: Cell<u32> = const { Cell::new(0) };
}

static BASE: AtomicU32 = AtomicU32::new(0);
static CONSTRUCTED: AtomicU32 = AtomicU32::new(0);

/// As a C or C++ library's constructor is linked.
#[used]
#[link_section = ".init_array"]
static CONSTRUCTOR: extern "C" fn() = {
    extern "C" fn construct() {
        BASE.store(1, Relaxed);
        CONSTRUCTED.fetch_add(1, Relaxed);
    }
    construct
};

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
    BASE.fetch_add(40, Relaxed);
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
    pub fn constructed(&self) -> app::Result<Vec<u32>> {
        Ok(vec![BASE.load(Relaxed), CONSTRUCTED.load(Relaxed)])
    }

    #[app::view]
    pub fn bump(&self) -> app::Result<u32> {
        BUMPS.set(BUMPS.get() + 1);
        TABLE.with_borrow_mut(Vec::clear);
        Ok(BUMPS.get())
    }
}
