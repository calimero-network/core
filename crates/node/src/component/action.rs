//! A component app's actions: durable runs outside the log
//! ([Actions](https://calimero-network.github.io/core/protocol/execution/#actions-component-apps)).
//!
//! - **Started**: a client's call of an `#[app::action]` method, or `start-action`
//!   in a call, a timer or a delivered xcall, puts the action on the entry's outcome (`Outcome::actions`); when
//!   the entry applies, the action is recorded as pending (the app table `actions` by id, `super::tables::Actions`,
//!   `ActionsHead::pending`), with its caller and start time.
//! - **Run**: the app's leader runs pending actions in a bounded worker pool
//!   (`Node::run_actions`, admitted by [`Runner`]), outside the serial log, as `kind = action` with the starter's
//!   caller, the wall clock it declares (10 s by default), storage off, views and calls through the node, and
//!   outbound HTTP through the outbound gate. A new leader resumes every pending action
//!   with the same key.
//! - **Ended**: `componentActionEnd` records each attempt that timed out (retried
//!   with backoff, [`MAX_ATTEMPTS`] in all, unless it declared a longer budget) and the final end: done, or failed with a
//!   reason, which also sends an `ActionFailed` event to the starter and runs the app's
//!   `onActionFailed`, if it has one. An app error, a fault or out-of-fuel fails at once.

use std::collections::{BTreeSet, HashMap, VecDeque};

use calimero_app_host::{TrapKind, DEFAULT_ACTION_WALL_SECS};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::app::Status;
use crate::component::{trap_name, Outcome};
use crate::types::Caller;

use super::tables::AppTables;

/// Pending actions one app keeps; an action started past it fails at once.
pub const MAX_PENDING_ACTIONS: usize = 1_000;
/// Attempts an action gets before it fails for good.
pub const MAX_ATTEMPTS: u32 = 5;
/// Actions one node runs at once, across its apps.
pub const MAX_ACTION_WORKERS: usize = 8;
/// Actions one owner's apps run at once on a node, however many instances it has.
pub const MAX_RUNNING_PER_OWNER: usize = 2;
/// Long actions (over the default wall clock) one node runs at once: short ones keep the rest.
pub const MAX_RUNNING_LONG: usize = MAX_ACTION_WORKERS / 2;
/// Wall seconds, waiting included, one owner's long actions run on a node per rolling hour.
pub const MAX_ACTION_SECS_PER_OWNER_HOUR: u64 = 1_800;
/// The `kind` of the reason a long action fails with once its owner's hour is spent.
pub const QUOTA_EXCEEDED: &str = "QuotaExceeded";
/// That rolling hour, kept as one-minute buckets.
const BUDGET_WINDOW_MINUTES: u64 = 60;
const _: () = assert!(MAX_RUNNING_PER_OWNER < MAX_RUNNING_LONG); // one owner never fills the long half
/// The first retry's wait; each later one doubles.
pub const RETRY_BASE_MS: u64 = 1_000;
/// Bytes of a failed action's reason.
pub const MAX_ACTION_REASON_BYTES: usize = 512;

/// An action as a run's outcome carries it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ActionOut {
    pub id: String,
    pub method: String,
    pub args: Value,
}

/// A pending action, as the host keeps it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionRecord {
    pub id: String,
    pub method: String,
    pub args: Value,
    /// Who started it: its runs and calls act as them.
    pub caller: Caller,
    /// The entry timestamp it was started at: its monotonic clock.
    pub started_ms: u64,
    /// Attempts that timed out so far.
    #[serde(default)]
    pub attempts: u32,
}

/// The app's pending actions, in its `ComponentHead`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionsHead {
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub pending: BTreeSet<String>,
}

impl ActionsHead {
    /// Record the actions an applied entry started. One past [`MAX_PENDING_ACTIONS`] (or a
    /// repeated id) is returned instead, to fail at once.
    pub fn start(
        &mut self,
        tables: &AppTables,
        actions: &[ActionOut],
        caller: &Caller,
        ts_ms: u64,
    ) -> Vec<ActionOut> {
        let mut refused = Vec::new();
        for a in actions {
            if self.pending.len() >= MAX_PENDING_ACTIONS || self.pending.contains(&a.id) {
                refused.push(a.clone());
                continue;
            }
            let record = ActionRecord {
                id: a.id.clone(),
                method: a.method.clone(),
                args: a.args.clone(),
                caller: caller.clone(),
                started_ms: ts_ms,
                attempts: 0,
            };
            let _new = tables.actions().insert(a.id.clone(), record);
            let _new = self.pending.insert(a.id.clone());
        }
        refused
    }

    /// An attempt of `record` timed out: count it.
    pub fn retried(&mut self, tables: &AppTables, mut record: ActionRecord) {
        record.attempts = record.attempts.saturating_add(1);
        let _new = tables.actions().insert(record.id.clone(), record);
    }

    /// The action ended for good: no longer pending.
    pub fn ended(&mut self, tables: &AppTables, id: &str) -> bool {
        let _gone = tables.actions().remove(id);
        self.pending.remove(id)
    }
}

/// A failure reason, cut to [`MAX_ACTION_REASON_BYTES`].
#[must_use]
pub fn reason(text: &str) -> String {
    let mut out = text.to_owned();
    if out.len() > MAX_ACTION_REASON_BYTES {
        let mut cut = MAX_ACTION_REASON_BYTES;
        while !out.is_char_boundary(cut) {
            cut -= 1;
        }
        out.truncate(cut);
    }
    out
}

/// How an attempt ends: `(failure reason, retry)`. A timed-out action that declared more
/// than the default wall clock fails at once: the far side may already have charged for it.
#[must_use]
pub fn attempt_end(out: &Outcome, attempts: u32, wall_secs: u32) -> (Option<String>, bool) {
    let timed_out = out.error["kind"] == trap_name(TrapKind::Timeout);
    match out.status {
        Status::Ok => (None, false),
        _ if timed_out && wall_secs > DEFAULT_ACTION_WALL_SECS => {
            (Some(format!("timed out after {wall_secs}s")), false)
        }
        _ if out.is_retryable() && attempts + 1 < MAX_ATTEMPTS => (None, true),
        _ if out.is_retryable() => (Some(format!("timed out {MAX_ATTEMPTS} times")), false),
        _ => (Some(reason(&out.error.to_string())), false),
    }
}

/// A running action's (app, action id).
pub type RunKey = (String, String);

/// This node's action runner: the actions it runs for whom, and each owner's long-action
/// milliseconds in the last hour, by minute. Per node, never replicated.
#[derive(Debug, Default)]
pub struct Runner {
    running: HashMap<RunKey, Hold>,
    spent: HashMap<String, VecDeque<(u64, u64)>>,
}

/// What a held action takes: a worker of its owner's, or none while its refusal is logged.
#[derive(Debug)]
enum Hold {
    Run { owner: String, long: bool },
    Refused,
}

/// Whether the runner takes an action now.
#[derive(Debug, PartialEq, Eq)]
pub enum Admit {
    /// Run it now.
    Run,
    /// Running already, or a cap is reached: a later pass tries again.
    Wait,
    /// Its owner's long-action budget is spent: it fails with this reason, unrun.
    Refuse(String),
}

impl Runner {
    /// Whether `key` of `owner`'s app, declaring `wall_secs`, runs now: at most
    /// [`MAX_RUNNING_PER_OWNER`] of an owner's and [`MAX_RUNNING_LONG`] long ones at once.
    pub fn admit(&mut self, key: RunKey, owner: &str, wall_secs: u32, now_ms: u64) -> Admit {
        let admitted = self.would_admit(&key, owner, wall_secs, now_ms);
        let hold = match &admitted {
            Admit::Wait => return admitted,
            Admit::Refuse(_) => Hold::Refused,
            Admit::Run => Hold::Run {
                owner: owner.to_owned(),
                long: wall_secs > DEFAULT_ACTION_WALL_SECS,
            },
        };
        let _held = self.running.insert(key, hold);
        admitted
    }

    /// Whether an action of app `app` runs here now.
    #[cfg(feature = "testing")]
    pub(crate) fn runs(&self, app: &str) -> bool {
        self.running.keys().any(|(a, _)| a == app)
    }

    /// What [`Self::admit`] would answer, holding nothing.
    #[must_use]
    pub fn would_admit(&self, key: &RunKey, owner: &str, wall_secs: u32, now_ms: u64) -> Admit {
        if self.running.contains_key(key) {
            return Admit::Wait;
        }
        let long = wall_secs > DEFAULT_ACTION_WALL_SECS;
        if long && self.spent_ms(owner, now_ms) >= MAX_ACTION_SECS_PER_OWNER_HOUR * 1_000 {
            return Admit::Refuse(budget_spent());
        }
        let (mut owners, mut longs) = (0, 0);
        for hold in self.running.values() {
            if let Hold::Run { owner: o, long: l } = hold {
                owners += usize::from(o == owner);
                longs += usize::from(*l);
            }
        }
        if owners >= MAX_RUNNING_PER_OWNER || (long && longs >= MAX_RUNNING_LONG) {
            return Admit::Wait;
        }
        Admit::Run
    }

    /// `key` ended at `now_ms` after `ran_ms` of wall clock, charged to its owner if long.
    pub fn done(&mut self, key: &RunKey, now_ms: u64, ran_ms: u64) {
        let minute = now_ms / 60_000;
        self.spent.retain(|_, q| {
            q.retain(|&(m, _)| in_window(m, minute));
            !q.is_empty()
        });
        let Some(Hold::Run { owner, long: true }) = self.running.remove(key) else {
            return;
        };
        let q = self.spent.entry(owner).or_default();
        match q.back_mut() {
            Some((m, ms)) if *m == minute => *ms = ms.saturating_add(ran_ms),
            _ => q.push_back((minute, ran_ms)),
        }
    }

    /// The milliseconds `owner`'s long actions ran in the hour up to `now_ms`.
    #[must_use]
    pub fn spent_ms(&self, owner: &str, now_ms: u64) -> u64 {
        let minute = now_ms / 60_000;
        self.spent.get(owner).map_or(0, |q| {
            q.iter()
                .filter(|&&(m, _)| in_window(m, minute))
                .fold(0, |sum, &(_, ms)| sum.saturating_add(ms))
        })
    }
}

/// The app whose owner an action counts against: the sending app for one an xcall started as
/// that app, so a sender cannot spend its target's share; else the action's own app.
#[must_use]
pub fn charged_app<'a>(app_id: &'a str, record: &'a ActionRecord) -> &'a str {
    match &record.caller {
        Caller::App { app } => app,
        _ => app_id,
    }
}

/// Whether bucket `m` is in the hour up to `minute`.
fn in_window(m: u64, minute: u64) -> bool {
    m + BUDGET_WINDOW_MINUTES > minute
}

/// The reason a long action fails with once its owner's hour is spent; `kind` is
/// [`QUOTA_EXCEEDED`], as a trap's reason names its kind.
fn budget_spent() -> String {
    json!({
        "kind": QUOTA_EXCEEDED,
        "detail": format!(
            "{MAX_ACTION_SECS_PER_OWNER_HOUR} s of long actions per owner per hour spent on this node"
        ),
    })
    .to_string()
}

/// The wait before attempt `attempts + 1`: [`RETRY_BASE_MS`] doubling.
#[must_use]
pub fn retry_after_ms(attempts: u32) -> u64 {
    RETRY_BASE_MS.saturating_mul(1_u64 << attempts.min(10))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retries_back_off_and_reasons_are_bounded() {
        assert_eq!(retry_after_ms(0), RETRY_BASE_MS);
        assert_eq!(retry_after_ms(3), 8 * RETRY_BASE_MS);
        assert_eq!(retry_after_ms(40), retry_after_ms(10));
        assert_eq!(reason(&"é".repeat(400)).len(), MAX_ACTION_REASON_BYTES);
    }

    #[test]
    fn a_timed_out_action_on_the_default_budget_is_retried_and_a_longer_one_fails() {
        let timeout = Outcome::trap(TrapKind::Timeout, "wall clock exceeded");
        let unavailable = Outcome::trap(TrapKind::Unavailable, "no instance slot");
        let short = DEFAULT_ACTION_WALL_SECS;
        assert_eq!(attempt_end(&Outcome::default(), 0, 120), (None, false));
        assert_eq!(attempt_end(&timeout, 0, short), (None, true));
        assert_eq!(
            attempt_end(&timeout, MAX_ATTEMPTS - 1, short),
            (Some(format!("timed out {MAX_ATTEMPTS} times")), false)
        );
        assert_eq!(
            attempt_end(&timeout, 0, short + 1),
            (Some(format!("timed out after {}s", short + 1)), false)
        );
        // The node never ran it: nothing was sent, so a long action retries too.
        assert_eq!(attempt_end(&unavailable, 0, 120), (None, true));
        let fault = Outcome::trap(TrapKind::Fault, "boom");
        let (failed, retry) = attempt_end(&fault, 0, short);
        assert!(failed.unwrap().contains("boom") && !retry);
    }

    #[test]
    fn asking_whether_an_action_would_run_holds_nothing() {
        let mut r = Runner::default();
        for n in 0..3 {
            assert_eq!(r.would_admit(&key("one", n), "org-a", SHORT, 0), Admit::Run);
        }
        for n in 0..2 {
            assert_eq!(r.admit(key("one", n), "org-a", SHORT, 0), Admit::Run);
        }
        let more = r.would_admit(&key("two", 0), "org-a", SHORT, 0);
        assert_eq!(more, Admit::Wait, "the owner's slots are taken");
    }

    const SHORT: u32 = DEFAULT_ACTION_WALL_SECS;
    const LONG: u32 = calimero_app_host::MAX_ACTION_WALL_SECS;
    const HOUR_MS: u64 = 3_600_000;

    fn key(app: &str, n: usize) -> RunKey {
        (app.to_owned(), format!("a.1.{n}.0"))
    }

    #[test]
    fn two_instances_of_one_owner_share_its_cap() {
        let mut r = Runner::default();
        assert_eq!(r.admit(key("one", 0), "org-a", LONG, 0), Admit::Run);
        assert_eq!(r.admit(key("two", 0), "org-a", LONG, 0), Admit::Run);
        assert_eq!(r.admit(key("two", 1), "org-a", SHORT, 0), Admit::Wait);
        assert_eq!(r.admit(key("three", 0), "org-a", LONG, 0), Admit::Wait);
        assert_eq!(
            r.admit(key("one", 0), "org-b", SHORT, 0),
            Admit::Wait,
            "already running"
        );
        assert_eq!(r.admit(key("other", 0), "org-b", LONG, 0), Admit::Run);
        r.done(&key("one", 0), 0, 0);
        assert_eq!(r.admit(key("three", 0), "org-a", LONG, 0), Admit::Run);
    }

    #[test]
    fn long_actions_take_at_most_half_the_pool_and_short_ones_still_run() {
        let mut r = Runner::default();
        let owner = |n: usize| format!("org-{n}");
        let app = |n: usize| format!("app-{n}");
        for n in 0..MAX_RUNNING_LONG {
            assert_eq!(
                r.admit(key(&app(n), 0), &owner(n), LONG, 0),
                Admit::Run,
                "{n}"
            );
        }
        let n = MAX_RUNNING_LONG;
        assert_eq!(r.admit(key(&app(n), 0), &owner(n), LONG, 0), Admit::Wait);
        for n in MAX_RUNNING_LONG..MAX_ACTION_WORKERS {
            assert_eq!(
                r.admit(key(&app(n), 1), &owner(n), SHORT, 0),
                Admit::Run,
                "{n}"
            );
        }
        r.done(&key(&app(0), 0), 0, 0);
        assert_eq!(r.admit(key(&app(n), 0), &owner(n), LONG, 0), Admit::Run);
    }

    #[test]
    fn a_spent_budget_refuses_long_actions_until_the_hour_rolls() {
        let mut r = Runner::default();
        let budget_ms = MAX_ACTION_SECS_PER_OWNER_HOUR * 1_000;
        let mut now = 0;
        for n in 0..(MAX_ACTION_SECS_PER_OWNER_HOUR / u64::from(LONG)) as usize {
            assert_eq!(
                r.admit(key("app", n), "org-a", LONG, now),
                Admit::Run,
                "{n}"
            );
            now += u64::from(LONG) * 1_000;
            r.done(&key("app", n), now, u64::from(LONG) * 1_000);
        }
        assert!(r.spent_ms("org-a", now) >= budget_ms);
        let Admit::Refuse(why) = r.admit(key("app", 99), "org-a", LONG, now) else {
            panic!("a spent budget runs no long action");
        };
        let why: Value = serde_json::from_str(&why).unwrap();
        assert_eq!(why["kind"], QUOTA_EXCEEDED);
        r.done(&key("app", 99), now, 0);
        assert_eq!(
            r.admit(key("app", 98), "org-a", SHORT, now),
            Admit::Run,
            "short ones run"
        );
        assert_eq!(
            r.admit(key("app", 97), "org-b", LONG, now),
            Admit::Run,
            "other owners run"
        );
        // The first run's seconds leave the window an hour after they were spent.
        let later = u64::from(LONG) * 1_000 + HOUR_MS;
        assert!(r.spent_ms("org-a", later) < budget_ms);
        assert_eq!(r.admit(key("app", 99), "org-a", LONG, later), Admit::Run);
        assert_eq!(r.spent_ms("org-a", now + 2 * HOUR_MS), 0);
    }

    #[test]
    fn the_budget_keeps_a_bounded_state() {
        let mut r = Runner::default();
        for minute in 0..(10 * BUDGET_WINDOW_MINUTES) {
            let owner = format!("org-{minute}");
            let k = key("app", minute as usize);
            assert_eq!(
                r.admit(k.clone(), &owner, LONG, minute * 60_000),
                Admit::Run
            );
            r.done(&k, minute * 60_000, 1);
        }
        assert!(
            r.spent.len() as u64 <= BUDGET_WINDOW_MINUTES,
            "{}",
            r.spent.len()
        );
        assert!(r
            .spent
            .values()
            .all(|q| q.len() as u64 <= BUDGET_WINDOW_MINUTES));
    }

    #[test]
    fn an_action_a_delivery_started_counts_against_the_sender() {
        let record = |caller: Caller| ActionRecord {
            id: "a.1.2.0".to_owned(),
            method: "explode".to_owned(),
            args: Value::Null,
            caller,
            started_ms: 0,
            attempts: 0,
        };
        let sent = record(Caller::App {
            app: "sender".to_owned(),
        });
        assert_eq!(charged_app("target", &sent), "sender");
        let own = record(Caller::Account {
            account: "alice".to_owned(),
        });
        assert_eq!(charged_app("target", &own), "target");
        assert_eq!(charged_app("target", &record(Caller::System)), "target");
    }
}
