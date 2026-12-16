//! `rebuild`'s writes answer a run limit as `storage`'s `-checked` writes do.

use crate::common::Wit;

#[test]
fn rebuild_writes_answer_the_error_type_of_the_checked_storage_writes() {
    let wit = Wit::load();
    for (rebuild, storage) in [
        ("put", "put-checked"),
        ("delete", "delete-checked"),
        ("add", "add-checked"),
    ] {
        assert_eq!(
            wit.error_type("rebuild", rebuild),
            wit.error_type("storage", storage),
            "rebuild.{rebuild}"
        );
    }
}
