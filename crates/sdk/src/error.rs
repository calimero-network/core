//! Error types: the app-facing [`AppError`], and the storage layer's [`StorageError`] and
//! [`TableError`] (`calimero-collections`'), re-exported.

use std::io;

use serde_json::json;
use serde_json::Value;

use crate::files::FileIoError;

pub use calimero_collections::error::{RunLimit, StorageError, TableError};

/// A typed app error: a code plus fields, as the ABI declares them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppError {
    /// The error code (the variant name of the app's error enum).
    pub code: String,
    /// The typed fields of the error.
    pub fields: Value,
}

impl AppError {
    /// An error with no fields.
    pub fn new(code: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            fields: Value::Null,
        }
    }

    /// An error with fields.
    pub fn with_fields(code: impl Into<String>, fields: Value) -> Self {
        Self {
            code: code.into(),
            fields,
        }
    }

    /// The caller is not an account (`guards::require_member`).
    pub fn login_required() -> Self {
        Self::new("LoginRequired")
    }

    /// The caller's role is below the one the method needs.
    pub fn forbidden() -> Self {
        Self::new("Forbidden")
    }
}

impl core::fmt::Display for AppError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        if self.fields.is_null() {
            write!(f, "{}", self.code)
        } else {
            write!(f, "{} {}", self.code, self.fields)
        }
    }
}

impl core::error::Error for AppError {}

/// The result type of app methods.
pub type Result<T> = core::result::Result<T, AppError>;

impl From<StorageError> for AppError {
    /// `Storage` with the message, except a run limit, which is the typed `RunLimit` with
    /// `limit` (`"writes"` or `"bytes"`), `max` and `attempted` (decimal strings, as every
    /// 64-bit integer in JSON).
    fn from(e: StorageError) -> Self {
        if let StorageError::RunLimit {
            limit,
            max,
            attempted,
        } = e
        {
            return AppError::with_fields(
                "RunLimit",
                json!({
                    "limit": limit.as_str(),
                    "max": max.to_string(),
                    "attempted": attempted.to_string(),
                }),
            );
        }
        AppError::with_fields("Storage", json!({ "message": e.to_string() }))
    }
}

impl AppError {
    /// A host's soft error as `code` with its message, except the run's bytes limit
    /// (`entry too large: the run would write <n> bytes, over <max>`, which `emit`, `xcall`
    /// and `start_action` answer past 1 MiB written), which is the typed `RunLimit`, as a
    /// refused storage write is.
    pub(crate) fn host_soft(code: &str, message: String) -> Self {
        let parsed = message
            .strip_prefix("entry too large: the run would write ")
            .and_then(|rest| rest.split_once(" bytes, over "))
            .and_then(|(n, max)| Some((n.parse().ok()?, max.parse().ok()?)));
        match parsed {
            Some((attempted, max)) => StorageError::RunLimit {
                limit: RunLimit::Bytes,
                max,
                attempted,
            }
            .into(),
            None => AppError::with_fields(code, json!({ "message": message })),
        }
    }
}

impl From<io::Error> for AppError {
    fn from(e: io::Error) -> Self {
        let code = if e.get_ref().is_some_and(|i| i.is::<FileIoError>()) {
            "Files"
        } else {
            "Io"
        };
        AppError::with_fields(code, json!({ "message": e.to_string() }))
    }
}

impl From<TableError> for AppError {
    fn from(e: TableError) -> Self {
        match e {
            TableError::Duplicate { index } => {
                AppError::with_fields("Duplicate", json!({ "index": index }))
            }
            TableError::Storage(s) => s.into(),
        }
    }
}
