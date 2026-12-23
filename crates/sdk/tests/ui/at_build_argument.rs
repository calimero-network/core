use calimero_sdk::prelude::*;

#[app::at_build]
fn warm(entries: u32) {
    let _ = entries;
}

fn main() {}
