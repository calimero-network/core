//! Raft type configuration shared by every group.

use std::fmt;

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// A group's id. `0` is the system group; app groups get ids from it.
pub type GroupId = u64;

/// A node's id within a cluster.
pub type NodeId = u64;

/// The opaque bytes a group's state machine interprets: a byte string in CBOR (the store),
/// base64 text in JSON (RPC bodies).
#[derive(Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Bytes(pub Vec<u8>);

impl fmt::Debug for Bytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Bytes({})", self.0.len())
    }
}

/// Only the length: a command or answer may carry user data, and openraft writes entries
/// into its logs with `Display`.
impl fmt::Display for Bytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} bytes", self.0.len())
    }
}

impl Serialize for Bytes {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if serializer.is_human_readable() {
            serializer.serialize_str(&STANDARD.encode(&self.0))
        } else {
            serializer.serialize_bytes(&self.0)
        }
    }
}

impl<'de> Deserialize<'de> for Bytes {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // Either form, whatever the format says: serde reads a field of an internally
        // tagged enum from a buffer that calls itself human-readable whatever it holds.
        deserializer.deserialize_any(BytesVisitor)
    }
}

/// [`Bytes`] from base64 text (JSON) or a byte string (CBOR).
struct BytesVisitor;

impl serde::de::Visitor<'_> for BytesVisitor {
    type Value = Bytes;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("base64 text or a byte string")
    }

    fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Bytes, E> {
        STANDARD.decode(v.as_bytes()).map(Bytes).map_err(E::custom)
    }

    fn visit_bytes<E: serde::de::Error>(self, v: &[u8]) -> Result<Bytes, E> {
        Ok(Bytes(v.to_vec()))
    }

    fn visit_byte_buf<E: serde::de::Error>(self, v: Vec<u8>) -> Result<Bytes, E> {
        Ok(Bytes(v))
    }
}

impl From<Vec<u8>> for Bytes {
    fn from(value: Vec<u8>) -> Self {
        Self(value)
    }
}

openraft::declare_raft_types!(
    /// The one Raft type configuration: commands and outputs are opaque bytes. Every other
    /// type is openraft's default (`leader_id_adv` leader ids, its `Vote`, `Entry` and
    /// `Membership`).
    pub TypeConfig:
        D = Bytes,
        R = Bytes,
        NodeId = NodeId,
        Node = openraft::BasicNode,
);

pub use openraft::EntryPayload;

/// A group's Raft core over its state machine.
pub type Raft<M> = openraft::Raft<TypeConfig, crate::machine::StateMachine<M>>;
pub type LogId = openraft::alias::LogIdOf<TypeConfig>;
pub type Vote = openraft::alias::VoteOf<TypeConfig>;
pub type Entry = openraft::alias::EntryOf<TypeConfig>;

/// The command an entry holds, `None` for a blank one and a change of members.
#[must_use]
pub fn command_of(entry: &Entry) -> Option<&[u8]> {
    match &entry.payload {
        openraft::EntryPayload::Normal(c) => Some(&c.0),
        _ => None,
    }
}

pub type StoredMembership = openraft::alias::StoredMembershipOf<TypeConfig>;
pub type SnapshotMeta = openraft::alias::SnapshotMetaOf<TypeConfig>;
pub type Snapshot = openraft::alias::SnapshotOf<TypeConfig, tokio::fs::File>;
pub type Metrics = openraft::RaftMetrics<TypeConfig>;
/// What openraft's storage traits answer a failure with.
pub type StorageError = std::io::Error;
