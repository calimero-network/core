//! The codes of the refusals the API answers outside a [`super::RejectionKind`]'s own words
//! too: a code a client matches on, the same whether `apply` or the API refused.
//!
//! Spec: [Refusals carry their kind](https://calimero-network.github.io/core/protocol/system-group/#refusals-carry-their-kind).

/// The code of a refusal of new work past a release deadline.
pub const RELEASE_DEADLINE: &str = "RELEASE_DEADLINE";

/// The code of an install refused where deployments are granted and the
/// installer holds no live deployer grant.
pub const DEPLOY_NOT_GRANTED: &str = "DEPLOY_NOT_GRANTED";

/// The code of a command the system log refused for a quota.
pub const QUOTA_EXCEEDED: &str = "QUOTA_EXCEEDED";

/// The code of a system command that `apply` refused: it changed nothing.
pub const REJECTED: &str = "REJECTED";

/// `403`: an invite grants no capability its creator does not hold.
pub const CANNOT_GRANT_UNHELD: &str = "CANNOT_GRANT_UNHELD";
/// `400`: capability bits that no capability has.
pub const UNKNOWN_CAPABILITIES: &str = "UNKNOWN_CAPABILITIES";

/// The code of a token exchange the log took already: the node that asked goes on with it, so
/// no client sees it.
pub const REFRESH_EXCHANGED: &str = "REFRESH_EXCHANGED";
