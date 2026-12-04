//! A system command judged on the state as it stands, before it is proposed.
//!
//! Spec: [Judged before it is proposed](https://calimero-network.github.io/core/protocol/system-group/#judged-before-it-is-proposed)

#[allow(
    clippy::wildcard_imports,
    reason = "judges with the same items `SystemMachine::run` reads"
)]
use super::*;

/// What `SystemMachine::run` would refuse of `cmd` if it applied next on
/// `m`, read-only: its proof ([`authorize`]), the new-work refusal, and the
/// authority and subject checks of the commands an account with no role can
/// send (`orgs::prejudge`, `apps::prejudge`). It refuses only what `run`
/// refuses on the same state; what it lets through is judged again where it
/// applies. A refusal of a subject the actor cannot see names it missing
/// (`404`), as reads do.
///
/// # Errors
/// The refusal `run` would answer, or the missing subject's.
pub fn prejudge(m: &SystemMachine, cmd: &SystemCmd) -> Result<(), Rejection> {
    let s = &m.state;
    // The entry applies at an index past this one: the marks `run` reads are
    // judged there, and a mark that lands meanwhile only makes it skip less.
    let next = m.index.saturating_add(1);
    let mut cmd = cmd.clone();
    if s.holds_current_rules(next) {
        cmd.hold_to_current_rules();
    }
    if !cmd.is_session_command() || s.proves_sessions(next) {
        let _used = authorize(s, &cmd)?;
    }
    if let Some(stall) = m.new_work_refusal(&cmd) {
        return Err(stall.rejection());
    }
    match cmd.area() {
        Area::Orgs => orgs::prejudge(s, &cmd),
        Area::Apps => apps::prejudge(s, &cmd),
        _ => Ok(()),
    }
}

/// What [`prejudge`] refuses of a command whose actor has nothing in the organization's own
/// records to act on: an organization command only a role there may make, from an actor holding
/// none (`orgs::role_bound`), or an instance command from an actor who cannot reach the instance
/// whatever root's records say (`apps::named_nowhere`). Judged on those records alone
/// (`orgs::prejudge`, `apps::prejudge`), which the organization's tenant group holds, so it needs
/// no sync of the tenant's replica of root first: that sync is a log entry, which a refused write
/// must not cost. `None` for any other command or actor, and for one those records let through;
/// [`prejudge`] judges them once the tenant is synced. A refusal here is one `run` makes too: the
/// actor may not make the command whatever its proof says.
#[must_use]
pub fn refused_without_role(m: &SystemMachine, cmd: &SystemCmd) -> Option<Rejection> {
    let s = &m.state;
    let nothing_to_act_on = match cmd.area() {
        Area::Orgs => orgs::role_bound(cmd).is_some_and(|(org, actor)| {
            !s.orgs
                .records
                .get(org)
                .is_some_and(|o| o.role(actor).is_some())
        }),
        Area::Apps => apps::named_nowhere(s, cmd),
        _ => false,
    };
    if !nothing_to_act_on {
        return None;
    }
    let mut cmd = cmd.clone();
    if s.holds_current_rules(m.index.saturating_add(1)) {
        cmd.hold_to_current_rules();
    }
    match cmd.area() {
        Area::Orgs => orgs::prejudge(s, &cmd).err(),
        _ => apps::prejudge(s, &cmd).err(),
    }
}
