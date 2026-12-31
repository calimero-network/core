//! `emit`: events a logged run sends to an audience, delivered only if the run ends `Ok`.
//!
//! A policy refusal is the outer `HostDenied`; a malformed or oversized event is one of the
//! fixed `EMIT_*` soft errors, and a refused event is not recorded.

use super::HostCore;
use crate::types::{Audience, Event, HostDenied};

/// Events one run may emit (Rooms emits up to 500 per timer tick).
pub const MAX_EVENTS: usize = 1_000;
/// Bytes of an event name.
pub const MAX_EVENT_NAME_BYTES: usize = 100;
/// Bytes of an event's data.
pub const MAX_EVENT_DATA_BYTES: usize = 16 * 1024;
/// Accounts one event's `accounts` audience may name.
pub const MAX_AUDIENCE_ACCOUNTS: usize = 1_000;
/// Visitor keys one event's `visitors` audience may name, as many as accounts.
pub const MAX_AUDIENCE_VISITORS: usize = MAX_AUDIENCE_ACCOUNTS;

/// `emit`'s soft errors (the WIT `result<_, string>`), fixed so every engine and SDK
/// returns and matches the same strings.
pub const EMIT_TOO_MANY: &str = "too many events";
pub const EMIT_NAME_TOO_LONG: &str = "event name too long";
pub const EMIT_DATA_TOO_LARGE: &str = "event data too large";
pub const EMIT_BAD_AUDIENCE: &str = "malformed audience";
pub const EMIT_UNKNOWN_TEAM: &str = "unknown team";
pub const EMIT_FOREIGN_ORG: &str = "audience names another org";
pub const EMIT_TOO_MANY_ACCOUNTS: &str = "too many audience accounts";
pub const EMIT_TOO_MANY_VISITORS: &str = "too many audience visitors";
pub const EMIT_VISITORS_NOT_ACTIVE: &str =
    "events to visitors need a cluster version that brings visitorEvents";

impl HostCore {
    /// Queues an event, delivered only if the run ends `Ok`. Logged writes only. Its name,
    /// data and audience strings count toward [`crate::MAX_RUN_BYTES`].
    pub fn emit(&mut self, event: Event) -> Result<Result<(), String>, HostDenied> {
        let bytes = event_bytes(&event);
        self.burn_bytes(bytes);
        if !self.is_logged_write() {
            return Err(self.denied("emit"));
        }
        if let Err(reason) = self.check_event(&event) {
            return Ok(Err(reason.to_owned()));
        }
        if let Err(limit) = self.charge(bytes) {
            return Ok(Err(limit.to_string()));
        }
        self.events.push(event);
        Ok(Ok(()))
    }

    /// The `EMIT_*` soft error an event earns, if any.
    fn check_event(&self, event: &Event) -> Result<(), &'static str> {
        if self.events.len() >= MAX_EVENTS {
            return Err(EMIT_TOO_MANY);
        }
        if event.name.len() > MAX_EVENT_NAME_BYTES {
            return Err(EMIT_NAME_TOO_LONG);
        }
        if event.data.len() > MAX_EVENT_DATA_BYTES {
            return Err(EMIT_DATA_TOO_LARGE);
        }
        match &event.audience {
            Audience::All | Audience::Caller => Ok(()),
            Audience::Accounts(accounts) => {
                if accounts.is_empty() || accounts.iter().any(String::is_empty) {
                    return Err(EMIT_BAD_AUDIENCE);
                }
                if accounts.len() > MAX_AUDIENCE_ACCOUNTS {
                    return Err(EMIT_TOO_MANY_ACCOUNTS);
                }
                Ok(())
            }
            Audience::Visitors(keys) => {
                if !self.visitor_audience {
                    return Err(EMIT_VISITORS_NOT_ACTIVE);
                }
                if keys.is_empty() || !keys.iter().all(|k| is_visitor_key(k)) {
                    return Err(EMIT_BAD_AUDIENCE);
                }
                if keys.len() > MAX_AUDIENCE_VISITORS {
                    return Err(EMIT_TOO_MANY_VISITORS);
                }
                Ok(())
            }
            Audience::Team(team) => {
                if team.is_empty() {
                    return Err(EMIT_BAD_AUDIENCE);
                }
                if !self.dir.team_exists(team) {
                    return Err(EMIT_UNKNOWN_TEAM);
                }
                Ok(())
            }
            Audience::OrgMembers(org) | Audience::OrgAdmins(org) => {
                if org.is_empty() {
                    return Err(EMIT_BAD_AUDIENCE);
                }
                if self.dir.org().as_deref() != Some(org.as_str()) {
                    return Err(EMIT_FOREIGN_ORG);
                }
                Ok(())
            }
        }
    }
}

/// The bytes an event hands the host and keeps: name, data and audience strings.
fn event_bytes(event: &Event) -> usize {
    let audience = match &event.audience {
        Audience::All | Audience::Caller => 0,
        Audience::Accounts(accounts) | Audience::Visitors(accounts) => accounts
            .iter()
            .fold(0usize, |n, a| n.saturating_add(a.len())),
        Audience::Team(id) | Audience::OrgMembers(id) | Audience::OrgAdmins(id) => id.len(),
    };
    event
        .name
        .len()
        .saturating_add(event.data.len())
        .saturating_add(audience)
}

/// A visitor's key as a visitor credential names it: 64 lowercase hex (an Ed25519 public key).
fn is_visitor_key(k: &str) -> bool {
    k.len() == 64 && k.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}
