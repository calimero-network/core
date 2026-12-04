//! The control plane: the system group's state, its commands and the rules every replica
//! applies alike ([`system`]), the records it keeps ([`types`]) and the proofs it judges
//! ([`proof`]). It reaches no clock, peer, network or log engine: `calimero-node` runs
//! [`system::SystemMachine`] in its Raft log and hands it the group's rows through
//! [`system::rows::GroupRows`] and [`system::rows::RowWrites`].
//!
//! Spec: [System group](https://calimero-network.github.io/core/protocol/system-group/),
//! [The system group's tables](https://calimero-network.github.io/core/protocol/storage/#the-system-groups-tables).
//! Crate guide: [`crates/control-plane/AGENTS.md`](https://github.com/calimero-network/core/blob/master/crates/control-plane/AGENTS.md).

pub mod limits;
pub mod log_safe;
pub mod origins;
pub mod proof;
pub mod secrets;
pub mod stored;
pub mod system;
pub mod types;
pub mod usage;

/// The release this crate was built for: what [`system::cluster_version::supported`] names
/// beside the newest feature it knows.
pub const RELEASE_VERSION: &str = env!("CALIMERO_RELEASE_VERSION");
