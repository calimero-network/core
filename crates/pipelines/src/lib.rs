//! Pipelines run inside an app: the step machine drives the node's run groups and reconciles
//! with their ended runs. It never sees a run's files or results.

mod events;
pub mod host;
mod machine;
mod ops;
mod reconcile;
pub mod rows;
mod start;
mod views;
mod wave;

#[cfg(test)]
mod hard;
#[cfg(test)]
mod mock;
#[cfg(test)]
mod parity;
#[cfg(test)]
mod testkit;

pub use machine::FINISHED_PIPELINE_RUNS_KEPT;
pub use ops::RetryRequest;
pub use reconcile::MAX_RECONCILE_PER_CALL;
pub use start::{RunStarted, StartRequest, MAX_ACTIVE_PIPELINE_RUNS, MAX_IDEMPOTENCY_KEY_BYTES};
pub use views::{DEFAULT_RUNS_PAGE, MAX_RUNS_PAGE};
pub use wave::{CALLBACK_START_BYTES, DECISION_START_BYTES, MAX_ARGS_BYTES, MAX_RUN_INPUTS};

/// A refusal or failure, with a stable code a client matches on.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PipelineError {
    pub code: String,
    pub message: String,
}

impl PipelineError {
    pub(crate) fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_owned(),
            message: message.into(),
        }
    }
}

impl From<rows::RowError> for PipelineError {
    fn from(e: rows::RowError) -> Self {
        match e {
            rows::RowError::Unsupported(v) => Self {
                code: "UNSUPPORTED_FORMAT".into(),
                message: format!("state written in format {v}, newer than this library reads"),
            },
            rows::RowError::RunLimit => Self {
                code: "RUN_LIMIT".into(),
                message: "the call would pass its write limits".into(),
            },
            rows::RowError::Corrupt => Self {
                code: "ROW_UNREADABLE".into(),
                message: "a state row failed to decode".into(),
            },
        }
    }
}

/// The library's state, one field of an app's state: its rows live under `prefix`.
#[derive(Clone, Debug)]
pub struct Pipelines {
    prefix: String,
    format: u16,
}

impl Pipelines {
    #[must_use]
    pub fn new(prefix: &str) -> Self {
        Self::with_format(prefix, rows::FORMAT)
    }

    /// A library that writes `format`; tests stand in an older or newer library with it.
    #[must_use]
    pub(crate) fn with_format(prefix: &str, format: u16) -> Self {
        Self {
            prefix: prefix.to_owned(),
            format,
        }
    }
}
