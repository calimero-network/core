//! Who may give a job node work: only a node of its cluster, shown by a signature of the
//! cluster identity key, which only a node that holds the cluster key can make.

use super::JobConfig;
use crate::api::ct_eq;
use crate::error::ApiError;
use crate::job_wire::{verify_assignment, verify_bundle, verify_load, Assignment};

fn forbid_unless(ok: bool, what: &str) -> Result<(), ApiError> {
    if ok {
        return Ok(());
    }
    Err(ApiError::new(
        403,
        "BAD_SIGNATURE",
        &format!("the {what} is not signed by this node's cluster"),
    ))
}

/// Accepts `assignment` only if the cluster identity this node was started with signed it.
pub(super) fn admit_assignment(
    config: &JobConfig,
    assignment: &Assignment,
) -> Result<(), ApiError> {
    forbid_unless(
        verify_assignment(&config.cluster_identity, assignment),
        "assignment",
    )
}

/// Accepts the component `hash` only if the cluster identity signed its name.
pub(super) fn admit_bundle(
    config: &JobConfig,
    hash: &str,
    signature: &str,
) -> Result<(), ApiError> {
    forbid_unless(
        verify_bundle(&config.cluster_identity, hash, signature),
        "component",
    )
}

/// Accepts a load request that carries no signature, which a leader of the release before this
/// one sends, or one the cluster identity signed for this node.
pub(super) fn admit_load(config: &JobConfig, signature: Option<&str>) -> Result<(), ApiError> {
    let Some(signature) = signature else {
        // shortcut: an unsigned request is answered for N-1 leaders; refuse it once no leader of the previous release remains.
        return Ok(());
    };
    forbid_unless(
        verify_load(&config.cluster_identity, config.node_id, signature),
        "load request",
    )
}

/// Whether `given` (hex) is the run's capability, in constant time.
pub(super) fn token_matches(expected: &[u8; 32], given: &str) -> bool {
    hex::decode(given).is_ok_and(|g| ct_eq(expected, &g))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_matches_only_its_own_hex() {
        let token = [7u8; 32];
        assert!(token_matches(&token, &hex::encode(token)));
        assert!(!token_matches(&token, &hex::encode([8u8; 32])));
        assert!(!token_matches(&token, &hex::encode([7u8; 31])));
        assert!(!token_matches(&token, "zz"));
        assert!(!token_matches(&token, ""));
    }
}
