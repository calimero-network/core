// Stamps the release version and the git source `--version` prints
// (`crates/build-utils/src/lib.rs`).

fn main() {
    calimero_build_utils::emit_build_info();
}
