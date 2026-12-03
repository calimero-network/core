//! Unit tests of the file handle table.

use super::*;

#[test]
fn handle_ids_are_never_reused_and_run_out_with_a_denial() {
    let mut table = FileTable {
        next: u32::MAX - 1,
        ..FileTable::default()
    };
    assert_eq!(table.next_id().unwrap(), u32::MAX - 1);
    assert_eq!(
        table.next_id().unwrap_err(),
        HostDenied::new("file ids exhausted")
    );
}
