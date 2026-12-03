//! Unit tests of an outcome's `Debug`.

use super::*;

#[test]
fn an_outcomes_debug_counts_its_log_lines_and_never_prints_them() {
    let out = Outcome {
        status: Status::Ok,
        result: Vec::new(),
        diff: Vec::new(),
        events: Vec::new(),
        xcalls: Vec::new(),
        actions: Vec::new(),
        logs: vec![
            "user typed: my secret diagnosis".to_owned(),
            "two".to_owned(),
        ],
        http: Vec::new(),
        new_files: Vec::new(),
        published: Vec::new(),
        public_changes: Vec::new(),
        stream: Vec::new(),
        compute_starts: Vec::new(),
        compute_cancels: Vec::new(),
        usage: Usage::default(),
        read_set: None,
    };
    for printed in [format!("{out:?}"), format!("{out:#?}")] {
        assert!(!printed.contains("secret diagnosis"), "{printed}");
        assert!(printed.contains("logs: 2"), "{printed}");
    }
}
