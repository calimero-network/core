//! The connections a node takes, as cluster quotas: an operator changes them live and each node
//! reads the current value when it takes the next connection.
//!
//! Spec: [Limits](https://calimero-network.github.io/core/protocol/limits/#quotas)

use super::Quotas;

pub const DEFAULT_CLIENT_CONNECTIONS_PER_NODE: u32 = 8_192; // twice the event streams a node serves
pub const DEFAULT_RESERVED_CONNECTIONS_PER_NODE: u32 = 8_192; // past them, for peers and the operator

pub const MIN_CLIENT_CONNECTIONS_PER_NODE: u32 = 1; // the operator comes in through the reserve
pub const MIN_RESERVED_CONNECTIONS_PER_NODE: u32 = 1_024; // the peers' appends, confirms and forwarded calls, and the operator

// Together well under the 28,232 source ports a proxy on the node's machine reaches it from.
pub const MAX_CLIENT_CONNECTIONS_PER_NODE: u32 = 12_288; // the most an operator may allow
pub const MAX_RESERVED_CONNECTIONS_PER_NODE: u32 = 8_192; // the most an operator may allow

impl Quotas {
    /// Whether both connection caps are their defaults.
    #[must_use]
    pub fn connection_caps_are_default(&self) -> bool {
        self.max_client_connections_per_node == DEFAULT_CLIENT_CONNECTIONS_PER_NODE
            && self.max_reserved_connections_per_node == DEFAULT_RESERVED_CONNECTIONS_PER_NODE
    }

    /// The connection cap that is out of range, named by its JSON key.
    ///
    /// # Errors
    /// A message naming the field.
    pub fn check_connection_caps(&self) -> Result<(), String> {
        for (name, value, least, most) in [
            (
                "maxClientConnectionsPerNode",
                self.max_client_connections_per_node,
                MIN_CLIENT_CONNECTIONS_PER_NODE,
                MAX_CLIENT_CONNECTIONS_PER_NODE,
            ),
            (
                "maxReservedConnectionsPerNode",
                self.max_reserved_connections_per_node,
                MIN_RESERVED_CONNECTIONS_PER_NODE,
                MAX_RESERVED_CONNECTIONS_PER_NODE,
            ),
        ] {
            if value < least || value > most {
                return Err(format!(
                    "{name} is {value}: it must be from {least} to {most}"
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
