//! What host work costs in fuel. The guest pays fuel for its own instructions; a host
//! call pays for the work it makes the host do: a base cost per call plus a cost per byte or
//! per result. One fuel is about one nanosecond of host time, the rate a guest burns fuel at,
//! so a run's fuel bounds its host work as it bounds its own. The charges always apply.
//!
//! The engine takes [`FUEL_HOST_CALL`] out of the run's fuel as each host call starts, before
//! the host looks at its arguments. The host core adds the rest of the call's cost to what
//! the run owes ([`crate::HostCore::take_host_fuel`]), the bytes it was handed first, before
//! any check, so a refused or denied call pays for them too; the engine takes that out of
//! the run's fuel as the call returns. A run that cannot pay ends out of fuel, as a guest
//! that runs out does, and the guest never runs on fuel its host calls already owe.

/// Every host call: the engine takes it as the call starts.
pub const FUEL_HOST_CALL: u64 = 1_000;
/// A read or write of app state (`storage.*`, opening a cursor, each `range.next` batch), on
/// top of [`FUEL_HOST_CALL`]: a lookup in the store and the overlay.
pub const FUEL_STATE_ACCESS: u64 = 1_000;
/// Each entry a `range.next` batch returns.
pub const FUEL_PER_RANGE_ENTRY: u64 = 200;
/// Each byte a call moves between the host and the guest (keys, values, file contents,
/// arguments and answers of xcalls and HTTP, query text, stream writes and reads, random
/// bytes), or hashes.
pub const FUEL_PER_BYTE: u64 = 1;
/// The cost of `bytes` bytes.
#[must_use]
pub fn per_byte(bytes: usize) -> u64 {
    (bytes as u64).saturating_mul(FUEL_PER_BYTE)
}
