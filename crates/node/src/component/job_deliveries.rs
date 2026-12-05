//! A job's files delivered to its app as calls of the app's `#[app::job_delivery]` method.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{AppMachine, CallBody};
use crate::error::ApiError;

pub const APP_REFUSED: &str = "APP_REFUSED"; // the app's method refused it or failed
pub const NO_DELIVERY_METHOD: &str = "NO_DELIVERY_METHOD"; // the running release marks none
pub const QUOTA_EXCEEDED: &str = "QUOTA_EXCEEDED"; // the app may hold no more files
pub const FILE_GONE: &str = "FILE_GONE"; // the job no longer holds the file
pub const TIMEOUT: &str = "TIMEOUT"; // not delivered within the retry window

/// Which job's delivery a call carries.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeliveryFrom {
    pub job: String,
    pub index: u32,
}

/// What came of one delivery attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Settled {
    Logged,
    Retry,
    Dead(&'static str),
}

/// What an attempt that ended `ran` means for a delivery queued at `queued_ms`, at `now_ms`.
pub fn settle(_ran: &Result<bool, ApiError>, _queued_ms: u64, _now_ms: u64) -> Settled {
    Settled::Retry
}

impl AppMachine {
    /// The args and the app's copy of the file a call of delivery `from` carries.
    #[must_use]
    pub fn delivery_call(&self, _from: &DeliveryFrom) -> Option<(Value, CallBody)> {
        None
    }
}
