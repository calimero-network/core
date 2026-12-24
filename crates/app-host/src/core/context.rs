//! What a run sees of its invocation and its world: `context.*` (caller, app, org, teams,
//! grants), unique ids, the clocks and randomness the host serves in place of WASI's, and
//! the app's log.
//!
//! A compute run sees a constant context: no org, roles, teams or links, applied index 0,
//! and the owner fixed when the run started; the directory is never consulted.
//! Spec: [Time and randomness](https://calimero-network.github.io/core/protocol/execution/#time-and-randomness).

use rand::Rng;

use super::HostCore;
use crate::read_set::{ReadSet, SystemRead};
use crate::time;
use crate::types::{
    Caller, Directory, HostDenied, InboundRequest, InvalidInvocation, InvocationKind, OrgRole,
};

/// Bytes of app log one run keeps; later lines are dropped after one marker line.
pub const MAX_LOG_BYTES: usize = 64 * 1024;
/// The marker line that ends a log cut at [`MAX_LOG_BYTES`].
const LOG_TRUNCATED: &str = "[log truncated]";

impl HostCore {
    // --- who is calling ----------------------------------------------------------------

    #[must_use]
    pub fn caller(&self) -> &Caller {
        self.note(ReadSet::caller);
        &self.inv.caller
    }

    /// The app this call came through (`context.via`): set by the node when another app
    /// called as the person it serves, who granted it this method (the caller is that
    /// person); none otherwise.
    #[must_use]
    pub fn via(&self) -> Option<&str> {
        self.note(ReadSet::caller);
        self.via.as_deref()
    }

    /// Names the app a person's call came through. Only a run another app delivered (a
    /// delivery or a view) whose caller is that person, an account or an API key, carries
    /// one: anything else is the node's mistake, refused here.
    ///
    /// # Errors
    ///
    /// [`InvalidInvocation::ViaOutsideXcall`].
    pub fn with_via(mut self, via: Option<String>) -> Result<Self, InvalidInvocation> {
        let Some(via) = via else {
            self.via = None;
            return Ok(self);
        };
        let delivered = matches!(
            self.inv.kind,
            InvocationKind::XcallDeliver | InvocationKind::View
        );
        let person = matches!(self.inv.caller, Caller::Account(_) | Caller::ApiKey { .. });
        if !(delivered && person) || via.is_empty() {
            return Err(InvalidInvocation::ViaOutsideXcall);
        }
        self.via = Some(via);
        Ok(self)
    }

    /// The request the inbound route took (`context.inbound`), when the node runs a route's
    /// handler or its secret method; none otherwise.
    #[must_use]
    pub fn inbound(&self) -> Option<&InboundRequest> {
        self.note(ReadSet::caller);
        let request = self.inbound.as_deref()?;
        // The body and headers cross into the guest on every call.
        let bytes = request
            .headers
            .iter()
            .fold(request.body.len(), |n, (k, v)| {
                n.saturating_add(k.len()).saturating_add(v.len())
            });
        self.burn(crate::fuel::per_byte(bytes));
        Some(request)
    }

    /// Hands the run the request an inbound route took. Only a call or a view whose caller is
    /// `Public` carries one (the node runs a route's handler as the public caller): anything
    /// else is the node's mistake, refused here.
    ///
    /// # Errors
    ///
    /// [`InvalidInvocation::InboundOutsideRoute`].
    pub fn with_inbound(
        mut self,
        inbound: Option<std::sync::Arc<InboundRequest>>,
    ) -> Result<Self, InvalidInvocation> {
        let Some(inbound) = inbound else {
            self.inbound = None;
            return Ok(self);
        };
        let run = matches!(self.inv.kind, InvocationKind::Call | InvocationKind::View);
        if !run || self.inv.caller != Caller::Public {
            return Err(InvalidInvocation::InboundOutsideRoute);
        }
        self.inbound = Some(inbound);
        Ok(self)
    }

    /// The scope of the caller's grant on this app (`context.grant-scope`): the person's (an
    /// account or an API key's), as the directory holds it; none for any other caller and in
    /// a compute run.
    #[must_use]
    pub fn grant_scope(&self) -> Option<String> {
        self.note(ReadSet::caller);
        let dir = self.directory()?;
        match &self.inv.caller {
            Caller::Account(account) | Caller::ApiKey { account, .. } => {
                self.note(|s| s.system(SystemRead::Grant(account.clone())));
                dir.grant_scope(account)
            }
            _ => None,
        }
    }

    // --- the app and its org -----------------------------------------------------------

    #[must_use]
    pub fn app_id(&self) -> &str {
        &self.app_id
    }

    /// The app's owner; in a compute run, the owner fixed when the run started.
    #[must_use]
    pub fn app_owner(&self) -> String {
        self.note(|s| s.system(SystemRead::App));
        match &self.inv.compute {
            Some(run) => run.owner.clone(),
            None => self.dir.app_owner(),
        }
    }

    /// The app linked under `name` (`context.linked`); none in a compute run.
    #[must_use]
    pub fn linked(&self, name: &str) -> Option<String> {
        self.note(|s| s.system(SystemRead::App));
        self.directory()?.linked(name)
    }

    /// The app whose unit this one is a member of (`context.unit-of`); none in a compute run.
    #[must_use]
    pub fn unit_of(&self) -> Option<String> {
        self.note(|s| s.system(SystemRead::App));
        self.directory()?.unit_of()
    }

    #[must_use]
    pub fn org(&self) -> Option<String> {
        self.note(|s| s.system(SystemRead::App));
        self.directory()?.org()
    }

    #[must_use]
    pub fn org_role(&self, account: &str) -> Option<OrgRole> {
        self.note(|s| s.system(SystemRead::Role(account.to_owned())));
        self.directory()?.org_role(account)
    }

    /// Answered as `org_role`, from this node's replica (no read index); refused during a
    /// migration (spec, env API).
    pub fn org_role_strict(&self, account: &str) -> Result<Option<OrgRole>, HostDenied> {
        if self.inv.kind == InvocationKind::Migrate {
            return Err(HostDenied::new("org_role_strict is not allowed in migrate"));
        }
        Ok(self.org_role(account))
    }

    #[must_use]
    pub fn orgs_of(&self, account: &str) -> Vec<(String, OrgRole)> {
        self.note(|s| s.system(SystemRead::OrgsOf(account.to_owned())));
        self.directory()
            .map_or_else(Vec::new, |dir| dir.orgs_of(account))
    }

    #[must_use]
    pub fn in_team(&self, account: &str, team: &str) -> bool {
        self.note(|s| {
            s.system(SystemRead::Team {
                account: account.to_owned(),
                team: team.to_owned(),
            });
        });
        self.directory()
            .is_some_and(|dir| dir.in_team(account, team))
    }

    /// The log index the run reads at; a compute run has no log to read, so 0.
    #[must_use]
    pub fn applied_index(&self) -> u64 {
        // It moves with every entry, as the clock does.
        self.note(ReadSet::clock);
        if self.is_compute() {
            return 0;
        }
        self.applied_index
    }

    /// The node's directory, which a compute run never consults.
    fn directory(&self) -> Option<&dyn Directory> {
        (!self.is_compute()).then_some(&*self.dir)
    }

    // --- ids, clocks and randomness ----------------------------------------------------

    /// `"<id_term>.<id_seq>.<n>"`, `n` counting this run's calls from 0.
    /// Unique across runs because the leader never repeats `(term, seq)`; deterministic
    /// for a given invocation. Only in invocations that become log entries.
    pub fn unique_id(&mut self) -> Result<String, HostDenied> {
        if !self.is_logged_write() {
            return Err(self.denied("unique_id"));
        }
        let id = format!(
            "{}.{}.{}",
            self.inv.id_term, self.inv.id_seq, self.unique_ids
        );
        self.unique_ids += 1;
        Ok(id)
    }

    /// The wall clock the run sees (fixed per kind of run: see `time.rs`).
    #[must_use]
    pub fn wall_ms(&self) -> u64 {
        self.note(ReadSet::clock);
        time::wall_ms(&self.inv)
    }

    /// The monotonic clock the run sees, fixed for the whole run.
    #[must_use]
    pub fn monotonic_ns(&self) -> u64 {
        self.note(ReadSet::clock);
        time::monotonic_ns(&self.inv)
    }

    /// Random bytes from the run's source: seeded in a logged or compute run, the node's CSPRNG otherwise.
    pub fn random_fill(&mut self, buf: &mut [u8]) {
        self.burn_bytes(buf.len());
        self.rng.fill_bytes(buf);
    }

    // --- the app's log -----------------------------------------------------------------

    /// One line of the app's log, kept up to `MAX_LOG_BYTES` per run, and only when the
    /// embedder asked (`with_logs`); otherwise dropped at once.
    pub fn log(&mut self, line: String) {
        if !self.keep_logs || self.log_bytes > MAX_LOG_BYTES {
            return;
        }
        self.log_bytes = self.log_bytes.saturating_add(line.len());
        if self.log_bytes > MAX_LOG_BYTES {
            self.logs.push(LOG_TRUNCATED.to_owned());
            return;
        }
        self.logs.push(line);
    }
}
