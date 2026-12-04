//! What an approver approved of the outbound prefixes an app's manifest declares
//! ([`Approval`]), and how an approval changes ([`merge_approval`]): the system group keeps
//! one per publisher key, and the outbound gate checks a run's requests against it.
//!
//! Spec: [Outbound HTTPS](https://calimero-network.github.io/core/protocol/execution/#outbound-https).

use calimero_primitives::outbound::OutboundSelection;
use eyre::{bail, Result as EyreResult};

use crate::is_outbound_url;

/// The most prefixes one approval holds.
pub const MAX_OUTBOUND_APPROVALS: usize = 64;

/// What the approver (the app's organization, or the operator where it holds
/// outbound approvals) approved for the app's publisher, as the system group
/// keeps it for that signer (`SystemState::outbound_approval` in `calimero-control-plane`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Approval {
    /// The approved URL prefixes.
    pub prefixes: Vec<String>,
    /// The prefixes the approver was shown, approved or not.
    pub reviewed: Vec<String>,
}

/// The prefixes and the reviewed list an approval holds after an approver
/// approves `selection` of an app declaring `declared`.
///
/// Adding (`replace = false`, an install or upgrade) keeps every prefix already
/// approved; replacing sets exactly `selection` (how a prefix is revoked). What
/// was reviewed only grows: the app's whole declared list was on the screen the
/// admin answered, so a prefix of it they left out reads as not approved, never
/// as awaiting approval.
///
/// # Errors
/// A selected prefix is not an `https` URL prefix, or the result is longer than
/// `MAX_OUTBOUND_APPROVALS`.
pub fn merge_approval(
    existing: Option<&Approval>,
    declared: &[String],
    selection: &OutboundSelection,
    replace: bool,
) -> EyreResult<Approval> {
    let selected: &[String] = match selection {
        OutboundSelection::Manifest => declared,
        OutboundSelection::Prefixes(prefixes) => prefixes,
    };
    if let Some(bad) = selected.iter().find(|p| !is_outbound_url(p)) {
        bail!("{bad:?} is not an https URL prefix");
    }
    fn union<'a>(lists: impl IntoIterator<Item = &'a [String]>) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for item in lists.into_iter().flatten() {
            if !out.contains(item) {
                out.push(item.clone());
            }
        }
        out
    }
    let none: &[String] = &[];
    let prefixes = if replace {
        union([selected])
    } else {
        union([existing.map_or(none, |a| &a.prefixes[..]), selected])
    };
    let reviewed = union([
        existing.map_or(none, |a| &a.reviewed[..]),
        declared,
        selected,
    ]);
    for (what, list) in [("approved", &prefixes), ("reviewed", &reviewed)] {
        if list.len() > MAX_OUTBOUND_APPROVALS {
            bail!(
                "{} {what} prefixes is more than the {MAX_OUTBOUND_APPROVALS} one approval holds",
                list.len()
            );
        }
    }
    Ok(Approval { prefixes, reviewed })
}
