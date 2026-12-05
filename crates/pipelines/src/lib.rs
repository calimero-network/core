//! Pipelines run inside an app: the step machine drives the node's run groups and reconciles
//! with their ended runs. It never sees a run's files or results.

// Rows have no caller outside tests until the reconciler uses them.
#![cfg_attr(not(test), allow(dead_code))]

pub mod host;
pub mod rows;

#[cfg(test)]
mod mock;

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
