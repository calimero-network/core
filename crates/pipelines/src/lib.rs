//! Pipelines run inside an app: the step machine drives the node's run groups and reconciles
//! with their ended runs. It never sees a run's files or results.

pub mod host;

#[cfg(test)]
mod mock;
