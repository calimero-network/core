//! Tests of the backup limits' defaults, of what a stored row keeps and of what is refused.

use serde_json::{json, Value};

use super::*;

const GIB: u64 = 1 << 30;
const MIB: u64 = 1 << 20;

/// Each limit with its default, the least and the most it may be.
const LIMITS: [(&str, u64, u64, u64); 6] = [
    ("backupKeptDays", 7, 7, 30),
    ("deletedAppBackupKeptDays", 7, 7, 30),
    ("restoreFilesKeptHours", 24, 24, 168),
    ("maxRestoreBuildHours", 6, 1, 24),
    ("backupLogBytesPerApp", 256 * MIB, 64 * MIB, 4 * GIB),
    ("backupLogBytesPerNode", 4 * GIB, GIB, 64 * GIB),
];

fn with(name: &str, value: u64) -> Quotas {
    let mut row = Quotas::default().to_api_json();
    row[name] = json!(value);
    serde_json::from_value(row).unwrap()
}

#[test]
fn a_backup_limit_out_of_its_range_is_refused_by_name() {
    for (name, _, least, most) in LIMITS {
        for value in [least, most] {
            with(name, value).check_backup_limits().expect(name);
        }
        for value in [least - 1, most + 1] {
            let why = with(name, value).check_backup_limits().expect_err(name);
            assert!(why.contains(&format!("{name} is {value}")), "{why}");
        }
    }
}

#[test]
fn a_node_may_keep_as_much_log_as_one_app_and_no_less() {
    let of = |app, node| Quotas {
        backup_log_bytes_per_app: app,
        backup_log_bytes_per_node: node,
        ..Quotas::default()
    };
    of(2 * GIB, 2 * GIB).check_backup_limits().unwrap();
    let why = of(2 * GIB, 2 * GIB - 1).check_backup_limits().unwrap_err();
    assert!(why.starts_with("backupLogBytesPerNode is "), "{why}");
}

/// What the cluster signs and stores while no backup limit is set, as before there were any.
#[test]
fn a_row_keeps_a_backup_limit_only_when_it_is_not_the_default() {
    let row = |q: &Quotas| serde_json::to_string(q).unwrap();
    let before = r#""maxEgressStartsPerMinute":120}"#;
    assert!(row(&Quotas::default()).ends_with(before));
    for (name, default, _, most) in LIMITS {
        let unset = with(name, default);
        assert!(unset.backup_limits_are_default());
        assert_eq!(row(&unset), row(&Quotas::default()));
        let set = with(name, most);
        assert!(!set.backup_limits_are_default(), "{name}");
        let stored: Value = serde_json::from_str(&row(&set)).unwrap();
        assert_eq!(stored[name], json!(most));
        assert_eq!(serde_json::from_value::<Quotas>(stored).unwrap(), set);
    }
}

#[test]
fn the_api_shows_the_backup_limits_at_their_defaults() {
    let shown = Quotas::default().to_api_json();
    for (name, default, ..) in LIMITS {
        assert_eq!(shown[name], json!(default), "{name}");
    }
}

#[test]
fn a_node_goes_by_the_nearest_value_in_the_range() {
    let of = |name, value| with(name, value).backup_limits();
    let day = 86_400;
    let default = Quotas::default().backup_limits();
    let expected = BackupLimits {
        kept_secs: 7 * day,
        deleted_app_kept_secs: 7 * day,
        restore_files_kept_secs: day,
        restore_build_secs: day / 4,
        log_bytes_per_app: 256 * MIB,
        log_bytes_per_node: 4 * GIB,
    };
    assert_eq!(default, expected);
    assert_eq!(of("backupKeptDays", 0).kept_secs, 7 * day);
    assert_eq!(of("backupKeptDays", 12).kept_secs, 12 * day);
    let deleted = of("deletedAppBackupKeptDays", 9_999);
    assert_eq!(deleted.deleted_app_kept_secs, 30 * day);
    assert_eq!(of("restoreFilesKeptHours", 0), default);
}
