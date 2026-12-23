//! Several commands in one log entry ([`crate::Group::propose_combined`]).
//!
//! An entry that starts with [`MAGIC`] holds commands, each built on the state the ones
//! before it leave; apply hands each to the machine in order at the entry's index, and the
//! entry's output is their outputs in the same framing. No machine's own command starts
//! with `0xFF` (the node's app and system entries start with their format byte, a CBOR
//! integer below 24), so a single command is never mistaken for a batch.
//! ([Write path](https://calimero-network.github.io/core/protocol/write-path/))

/// The first bytes of an entry that holds several commands.
pub const MAGIC: &[u8] = b"\xFFCLBATCH1";

/// The most commands one entry holds.
pub const MAX_COMMANDS: usize = 64;

/// Entries and commands handed to Raft through a batch, for the experiment's log line.
pub static ENTRIES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub static COMMANDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Count one entry of `commands`; every 1,000 entries, log the commands per entry so far.
pub fn count(commands: usize) {
    use std::sync::atomic::Ordering::Relaxed;
    let c = COMMANDS.fetch_add(commands as u64, Relaxed) + commands as u64;
    let e = ENTRIES.fetch_add(1, Relaxed) + 1;
    if e.is_multiple_of(1000) {
        tracing::info!(
            entries = e,
            commands = c,
            "group commit: {:.2} commands per entry",
            c as f64 / e as f64
        );
    }
}

/// `parts` framed as one entry (or one output).
#[must_use]
pub fn encode<T: AsRef<[u8]>>(parts: &[T]) -> Vec<u8> {
    let len = MAGIC.len() + parts.iter().map(|p| 4 + p.as_ref().len()).sum::<usize>();
    let mut out = Vec::with_capacity(len);
    out.extend_from_slice(MAGIC);
    for p in parts {
        let p = p.as_ref();
        out.extend_from_slice(&u32::try_from(p.len()).unwrap_or(u32::MAX).to_be_bytes());
        out.extend_from_slice(p);
    }
    out
}

/// The parts of a framed entry; `None` when `bytes` is not one, or is cut short.
#[must_use]
pub fn decode(bytes: &[u8]) -> Option<Vec<&[u8]>> {
    let mut rest = bytes.strip_prefix(MAGIC)?;
    let mut parts = Vec::new();
    while !rest.is_empty() {
        let (len, tail) = rest.split_first_chunk::<4>()?;
        let len = usize::try_from(u32::from_be_bytes(*len)).ok()?;
        if tail.len() < len {
            return None;
        }
        let (part, tail) = tail.split_at(len);
        parts.push(part);
        rest = tail;
    }
    Some(parts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_round_trip_and_a_plain_command_is_not_a_batch() {
        let parts: Vec<Vec<u8>> = vec![vec![2, 1, 2], vec![], vec![2; 300]];
        let framed = encode(&parts);
        assert_eq!(
            decode(&framed),
            Some(parts.iter().map(Vec::as_slice).collect())
        );
        assert_eq!(decode(&[2, 0xA1]), None);
        assert_eq!(decode(&framed[..framed.len() - 1]), None);
    }
}
