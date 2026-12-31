//! How long a node keeps backups and how much log it keeps for them, as cluster quotas: an operator
//! changes them live and each node reads the current values at its next look, build or backup pass.
//!
//! Spec: [Limits](https://calimero-network.github.io/core/protocol/limits/#quotas)

use super::Quotas;

const HOUR_SECS: u64 = 3_600;
const DAY_SECS: u64 = 24 * HOUR_SECS;

pub const DEFAULT_BACKUP_KEPT_DAYS: u32 = 7;
pub const DEFAULT_DELETED_APP_BACKUP_KEPT_DAYS: u32 = 7;
pub const DEFAULT_RESTORE_FILES_KEPT_HOURS: u32 = 24;
pub const DEFAULT_MAX_RESTORE_BUILD_HOURS: u32 = 6;
pub const DEFAULT_BACKUP_LOG_BYTES_PER_APP: u64 = 256 << 20;
pub const DEFAULT_BACKUP_LOG_BYTES_PER_NODE: u64 = 4 << 30;

pub const MIN_KEPT_DAYS: u32 = 7; // from one full copy to the next
pub const MAX_KEPT_DAYS: u32 = 30; // the uploader stops at too many files on the node
pub const MIN_RESTORE_FILES_KEPT_HOURS: u32 = MAX_RESTORE_BUILD_HOURS; // they outlast any build
pub const MAX_RESTORE_FILES_KEPT_HOURS: u32 = 7 * 24;
pub const MIN_RESTORE_BUILD_HOURS: u32 = 1;
pub const MAX_RESTORE_BUILD_HOURS: u32 = 24;
pub const MIN_BACKUP_LOG_BYTES_PER_APP: u64 = 64 << 20;
pub const MAX_BACKUP_LOG_BYTES_PER_APP: u64 = 4 << 30;
pub const MIN_BACKUP_LOG_BYTES_PER_NODE: u64 = 1 << 30;
pub const MAX_BACKUP_LOG_BYTES_PER_NODE: u64 = 64 << 30;

/// The backup limits as a node uses them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackupLimits {
    pub kept_secs: u64,
    pub deleted_app_kept_secs: u64,
    pub restore_files_kept_secs: u64,
    pub restore_build_secs: u64,
    pub log_bytes_per_app: u64,
    pub log_bytes_per_node: u64,
}

impl Quotas {
    /// Whether every backup limit is its default.
    #[must_use]
    pub fn backup_limits_are_default(&self) -> bool {
        self.backup_limit_values() == Self::default().backup_limit_values()
    }

    /// Each by its JSON key: its value, and the least and the most it may be.
    fn backup_limit_values(&self) -> [(&'static str, u64, u64, u64); 6] {
        let short = |name, value: u32, least: u32, most: u32| {
            (name, value.into(), least.into(), most.into())
        };
        [
            short(
                "backupKeptDays",
                self.backup_kept_days,
                MIN_KEPT_DAYS,
                MAX_KEPT_DAYS,
            ),
            short(
                "deletedAppBackupKeptDays",
                self.deleted_app_backup_kept_days,
                MIN_KEPT_DAYS,
                MAX_KEPT_DAYS,
            ),
            short(
                "restoreFilesKeptHours",
                self.restore_files_kept_hours,
                MIN_RESTORE_FILES_KEPT_HOURS,
                MAX_RESTORE_FILES_KEPT_HOURS,
            ),
            short(
                "maxRestoreBuildHours",
                self.max_restore_build_hours,
                MIN_RESTORE_BUILD_HOURS,
                MAX_RESTORE_BUILD_HOURS,
            ),
            (
                "backupLogBytesPerApp",
                self.backup_log_bytes_per_app,
                MIN_BACKUP_LOG_BYTES_PER_APP,
                MAX_BACKUP_LOG_BYTES_PER_APP,
            ),
            (
                "backupLogBytesPerNode",
                self.backup_log_bytes_per_node,
                MIN_BACKUP_LOG_BYTES_PER_NODE,
                MAX_BACKUP_LOG_BYTES_PER_NODE,
            ),
        ]
    }

    /// The backup limit that is out of range, named by its JSON key.
    ///
    /// # Errors
    /// A message naming the field.
    pub fn check_backup_limits(&self) -> Result<(), String> {
        for (name, value, least, most) in self.backup_limit_values() {
            if value < least || value > most {
                return Err(format!(
                    "{name} is {value}: it must be from {least} to {most}"
                ));
            }
        }
        let (app, node) = (
            self.backup_log_bytes_per_app,
            self.backup_log_bytes_per_node,
        );
        if node < app {
            return Err(format!(
                "backupLogBytesPerNode is {node}: it must be at least backupLogBytesPerApp, {app}"
            ));
        }
        Ok(())
    }

    /// What a node goes by. One out of its range counts as the nearest in it.
    #[must_use]
    pub fn backup_limits(&self) -> BackupLimits {
        let [kept, deleted, files, build, app, node] = self
            .backup_limit_values()
            .map(|(_, value, least, most)| value.clamp(least, most));
        BackupLimits {
            kept_secs: kept * DAY_SECS,
            deleted_app_kept_secs: deleted * DAY_SECS,
            restore_files_kept_secs: files * HOUR_SECS,
            restore_build_secs: build * HOUR_SECS,
            log_bytes_per_app: app,
            log_bytes_per_node: node,
        }
    }
}

pub(super) fn is_default_kept_days(n: &u32) -> bool {
    *n == DEFAULT_BACKUP_KEPT_DAYS
}

pub(super) fn is_default_deleted_app_kept_days(n: &u32) -> bool {
    *n == DEFAULT_DELETED_APP_BACKUP_KEPT_DAYS
}

pub(super) fn is_default_restore_files_kept_hours(n: &u32) -> bool {
    *n == DEFAULT_RESTORE_FILES_KEPT_HOURS
}

pub(super) fn is_default_restore_build_hours(n: &u32) -> bool {
    *n == DEFAULT_MAX_RESTORE_BUILD_HOURS
}

pub(super) fn is_default_log_bytes_per_app(n: &u64) -> bool {
    *n == DEFAULT_BACKUP_LOG_BYTES_PER_APP
}

pub(super) fn is_default_log_bytes_per_node(n: &u64) -> bool {
    *n == DEFAULT_BACKUP_LOG_BYTES_PER_NODE
}

#[cfg(test)]
mod tests;
