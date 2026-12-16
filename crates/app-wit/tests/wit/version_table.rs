//! `LAST_1_0_PATCH` is the last 1.0 row of the version history in `AGENTS.md`.

use calimero_app_wit::LAST_1_0_PATCH;

#[test]
fn the_last_1_0_patch_is_the_last_1_0_row_of_the_version_history() {
    let history = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/AGENTS.md"))
        .expect("AGENTS.md is readable");
    let last = history
        .lines()
        .filter_map(|line| {
            line.strip_prefix("| 1.0.")?
                .split_once(' ')?
                .0
                .parse::<u32>()
                .ok()
        })
        .max();
    assert_eq!(last, Some(LAST_1_0_PATCH));
}
