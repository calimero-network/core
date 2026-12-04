//! The caps on the byte bodies and streams a node serves at once, and on the starts of bytes
//! egress, as cluster quotas: an operator changes them live and each node reads the current
//! value when it admits the next body or stream.
//!
//! Spec: [Limits](https://calimero-network.github.io/core/protocol/limits/#quotas)

use super::Quotas;

pub const DEFAULT_BODIES_PER_ACCOUNT: u32 = 2; // request bodies one account has in flight on an app's leader
pub const DEFAULT_VIEW_STREAMS_PER_NODE: u32 = 16; // view streams one node serves at once
pub const DEFAULT_VIEW_STREAMS_PER_ACCOUNT: u32 = 4; // one account's share of them
pub const DEFAULT_VIEW_STREAMS_PER_APP: u32 = 8; // one app's share of them
pub const DEFAULT_ANONYMOUS_VIEW_STREAMS_PER_APP: u32 = 2; // callers without an account, per app
pub const DEFAULT_ANONYMOUS_VIEW_STREAMS_PER_NODE: u32 = 8; // those callers across every app
pub const DEFAULT_EXPORT_STREAMS_PER_NODE: u32 = 32; // exports one node streams at once, whole-app ones included
pub const DEFAULT_REF_EXPORT_STREAMS_PER_NODE: u32 = 24; // of them, the single-file ones: the rest stay open for a whole-app export
pub const DEFAULT_EGRESS_STARTS_PER_MINUTE: u32 = 120; // starts of bytes egress one caller makes on one app

pub const MAX_BODIES_PER_ACCOUNT: u32 = 64; // the most an operator may allow
pub const MAX_VIEW_STREAMS_PER_NODE: u32 = 4096; // the most an operator may allow
pub const MAX_EXPORT_STREAMS_PER_NODE: u32 = 1024; // the most an operator may allow
pub const MAX_EGRESS_STARTS_PER_MINUTE: u32 = 6000; // the most an operator may allow

/// The caps a node judges a body, a stream or an egress start by, as of one read of the quotas.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ByteCaps {
    pub bodies_per_account: u32,
    pub view_streams_per_node: u32,
    pub view_streams_per_account: u32,
    pub view_streams_per_app: u32,
    pub anonymous_view_streams_per_app: u32,
    pub anonymous_view_streams_per_node: u32,
    pub egress_starts_per_minute: u32,
    pub export_streams_per_node: u32,
    pub ref_export_streams_per_node: u32,
}

impl Quotas {
    /// The byte caps these quotas set.
    #[must_use]
    pub fn byte_caps(&self) -> ByteCaps {
        ByteCaps {
            bodies_per_account: self.max_bodies_per_account,
            view_streams_per_node: self.max_view_streams_per_node,
            view_streams_per_account: self.max_view_streams_per_account,
            view_streams_per_app: self.max_view_streams_per_app,
            anonymous_view_streams_per_app: self.max_anonymous_view_streams_per_app,
            anonymous_view_streams_per_node: self.max_anonymous_view_streams_per_node,
            egress_starts_per_minute: self.max_egress_starts_per_minute,
            export_streams_per_node: self.max_export_streams_per_node,
            ref_export_streams_per_node: self.max_ref_export_streams_per_node,
        }
    }

    /// Whether every byte cap is its default.
    #[must_use]
    pub fn byte_caps_are_default(&self) -> bool {
        self.byte_caps() == Self::default().byte_caps()
    }

    /// The cap that is out of range or past the cap it must stay within, named by its JSON key.
    ///
    /// # Errors
    /// A message naming the field.
    pub fn check_byte_caps(&self) -> Result<(), String> {
        let c = self.byte_caps();
        let node = c.view_streams_per_node;
        let (anon_app, anon_node) = (
            c.anonymous_view_streams_per_app,
            c.anonymous_view_streams_per_node,
        );
        // Each cap with the most it may be, in the order they are judged.
        let caps = [
            (
                "maxBodiesPerAccount",
                c.bodies_per_account,
                MAX_BODIES_PER_ACCOUNT,
            ),
            ("maxViewStreamsPerNode", node, MAX_VIEW_STREAMS_PER_NODE),
            ("maxViewStreamsPerAccount", c.view_streams_per_account, node),
            ("maxViewStreamsPerApp", c.view_streams_per_app, node),
            ("maxAnonymousViewStreamsPerNode", anon_node, node),
            ("maxAnonymousViewStreamsPerApp", anon_app, anon_node),
            (
                "maxEgressStartsPerMinute",
                c.egress_starts_per_minute,
                MAX_EGRESS_STARTS_PER_MINUTE,
            ),
            (
                "maxExportStreamsPerNode",
                c.export_streams_per_node,
                MAX_EXPORT_STREAMS_PER_NODE,
            ),
            (
                "maxRefExportStreamsPerNode",
                c.ref_export_streams_per_node,
                c.export_streams_per_node,
            ),
        ];
        for (name, value, most) in caps {
            if value < 1 || value > most {
                return Err(format!("{name} is {value}: it must be from 1 to {most}"));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
