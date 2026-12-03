//! Pipelines run inside an app: the step machine drives the node's run groups and reconciles
//! with their ended runs. It never sees a run's files or results.

pub mod host;
mod machine;
mod reconcile;
pub mod rows;

#[cfg(test)]
mod mock;
#[cfg(test)]
mod testkit;

pub use machine::FINISHED_PIPELINE_RUNS_KEPT;
pub use reconcile::MAX_RECONCILE_PER_CALL;

/// A refusal or failure, with a stable code a client matches on.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PipelineError {
    pub code: &'static str,
    pub message: String,
}

impl From<rows::RowError> for PipelineError {
    fn from(e: rows::RowError) -> Self {
        match e {
            rows::RowError::Unsupported(v) => Self {
                code: "UNSUPPORTED_FORMAT",
                message: format!("state written in format {v}, newer than this library reads"),
            },
            rows::RowError::Corrupt => Self {
                code: "ROW_UNREADABLE",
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
