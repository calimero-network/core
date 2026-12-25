//! The cluster operator's ceiling on its secrets, as this node meets it: what the runs on this
//! node spent with each limited secret, per grantee, until the system log holds it.
//!
//! A run that carries one of the operator's secrets with limits gets a [`GateMeter`] for it
//! (`Node::outbound_for`), which the outbound gate asks before attaching the secret
//! ([`SecretMeter::admit`]) and tells once a request carrying it went out
//! ([`SecretMeter::sent`]). The meter reads the limits and what the system state holds
//! the grantee, and its organization, spent this UTC month, adds what this node spent and has not logged yet, and
//! refuses once a limit is reached. Every request sent is counted by the node, whatever the
//! app reports; the units an action reports with `env::usage` count toward every limited
//! secret the same run carried, whichever came first ([`RunSpend`]).
//!
//! Every [`FLUSH_EVERY`] the node logs what it spent (`NoteOperatorSecretUse`), so every node
//! reads one sum: a grantee whose runs move between nodes spends past a limit by at most what
//! the other nodes spent in one flush. What a node spent and had not logged when it stopped is
//! lost, at most one flush of it.
//!
//! Spec: [The operator's ceiling](https://calimero-network.github.io/core/protocol/secrets/#the-operators-ceiling)

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use calimero_outbound::SecretMeter;

use crate::system::{
    unit_matches, utc_month, Grantee, SecretLimits, SecretUse, SecretUseNote, SystemMachine,
    MAX_SECRET_USE_NOTES,
};

/// How often a node logs what its runs spent with the operator's limited secrets.
pub const FLUSH_EVERY: Duration = Duration::from_secs(10);

/// What the system state holds of a limited secret: its limits, and what each grantee spent
/// with it in a month. The node's is its replica of the system group ([`SystemLedger`]).
pub trait Ledger: Send + Sync {
    /// The limits of the operator's secret `name` (`None`: no such secret), what each of
    /// `grantees` spent with it in `month`, in their order, and what every run that carried
    /// it spent (its total).
    fn read(&self, name: &str, grantees: &[Grantee], month: u32) -> Option<Read>;
}

/// What [`Ledger::read`] answers: the limits, each grantee's use, and the total.
pub type Read = (SecretLimits, Vec<SecretUse>, SecretUse);

/// The node's [`Ledger`]: its applied replica of the system group.
pub struct SystemLedger(pub Arc<calimero_log::Group<SystemMachine>>);

impl Ledger for SystemLedger {
    fn read(&self, name: &str, grantees: &[Grantee], month: u32) -> Option<Read> {
        self.0.read_local(|m, _| {
            let s = &m.state;
            let secret = s.deployments.operator_secrets.get(name)?;
            let used = grantees
                .iter()
                .map(|g| s.secret_use(name, Some(g), month))
                .collect();
            Some((secret.limits.clone(), used, s.secret_use(name, None, month)))
        })
    }
}

/// Whom a run's spending with one secret counts toward, beside the secret's total.
#[derive(Clone, Debug, Default)]
pub struct Reach {
    /// The grantees the secret reached the run through.
    pub grantees: Vec<Grantee>,
    /// The instance's organization ([`Grantee::Org`]), granted or not (`limits.perOrg`).
    pub org: Option<Grantee>,
}

/// One secret and grantee's key in [`Spent`]; no grantee: the secret's total.
type Key = (String, Option<Grantee>);

/// What this node spent and the system log does not hold yet.
#[derive(Default)]
struct Spent {
    /// Not sent yet.
    pending: BTreeMap<Key, SecretUse>,
    /// In the note being logged now.
    inflight: BTreeMap<Key, SecretUse>,
}

/// This node's ceilings: the [`Ledger`], what its runs spent, and its clock.
pub struct Ceilings {
    ledger: Arc<dyn Ledger>,
    spent: Mutex<Spent>,
    /// Unix seconds now.
    now: Box<dyn Fn() -> u64 + Send + Sync>,
}

impl Ceilings {
    /// Ceilings judged on `ledger`, on this node's clock.
    #[must_use]
    pub fn new(ledger: Arc<dyn Ledger>) -> Self {
        Self::with_clock(ledger, Box::new(|| crate::types::now_ms() / 1_000))
    }

    /// Ceilings judged on `ledger`, at the Unix seconds `now` answers.
    #[must_use]
    pub fn with_clock(ledger: Arc<dyn Ledger>, now: Box<dyn Fn() -> u64 + Send + Sync>) -> Self {
        Self {
            ledger,
            spent: Mutex::default(),
            now,
        }
    }

    fn spent(&self) -> MutexGuard<'_, Spent> {
        self.spent.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The UTC month now (`yyyymm`).
    fn month(&self) -> u32 {
        utc_month((self.now)())
    }

    /// What this node spent with `name` for `grantee` in `month` that the log does not hold.
    fn local(&self, spent: &Spent, key: &Key, month: u32) -> SecretUse {
        let mut used = SecretUse {
            month,
            ..SecretUse::default()
        };
        for held in [spent.pending.get(key), spent.inflight.get(key)]
            .into_iter()
            .flatten()
        {
            used.add(&held.in_month(month));
        }
        used
    }

    /// The first limit of `name` reached this month, naming whom: one of the grantees `reach`
    /// names, its organization, or the secret's total over everything it reached.
    fn reached(&self, name: &str, reach: &Reach) -> Option<String> {
        let month = self.month();
        let lines: Vec<Grantee> = reach.grantees.iter().chain(&reach.org).cloned().collect();
        let (limits, logged, mut total) = self.ledger.read(name, &lines, month)?;
        if limits.is_empty() {
            return None;
        }
        let spent = self.spent();
        let mut lines = lines
            .iter()
            .zip(logged)
            .enumerate()
            .map(|(i, (g, mut used))| {
                used.add(&self.local(&spent, &(name.to_owned(), Some(g.clone())), month));
                (g, used, i < reach.grantees.len())
            });
        let mine = lines.find_map(|(g, used, granted)| {
            let who = match g {
                Grantee::App(_) => "the instance",
                Grantee::Org(_) => "its organization",
                Grantee::Deployment(_) => "its deployment",
            };
            if !granted {
                let limit = limits.per_org.reached(&used)?;
                return Some(format!("{limit} for {who}"));
            }
            limits
                .reached(&used)
                .map(|limit| format!("{limit} for {who}"))
        });
        mine.or_else(|| {
            total.add(&self.local(&spent, &(name.to_owned(), None), month));
            limits
                .total
                .reached(&total)
                .map(|limit| format!("{limit} for this secret"))
        })
    }

    /// Add `requests` and the reported `units` to what `grantees` spent with `name` this
    /// month, and to the secret's total: each unit to every pattern of the limits that covers
    /// it. The total counts whatever grant the run reached the secret through, `grantees`
    /// naming none of it included (a kind of grant the per-grantee limits do not know), so no
    /// grant opens a path past it.
    fn add(&self, name: &str, reach: &Reach, requests: u64, units: &BTreeMap<String, u64>) {
        let month = self.month();
        // Only a secret with a ceiling keeps use, as apply does.
        let Some((limits, _, _)) = self.ledger.read(name, &[], month) else {
            return;
        };
        // An organization the secret is granted to is one line, not two.
        let lines = reach
            .grantees
            .iter()
            .chain(&reach.org)
            .map(|g| Some(g.clone()))
            .chain([None])
            .collect::<BTreeSet<_>>()
            .into_iter()
            .filter(|g| limits.keeps(g.as_ref()));
        let mut spent = self.spent();
        for g in lines {
            let mut add = SecretUse {
                month,
                requests,
                ..SecretUse::default()
            };
            for (unit, n) in units {
                let patterns = limits.patterns(g.as_ref());
                for pattern in patterns.into_iter().filter(|p| unit_matches(p, unit)) {
                    let held = add.units.entry(pattern.to_owned()).or_default();
                    *held = held.saturating_add(*n);
                }
            }
            if add.requests == 0 && add.units.is_empty() {
                continue;
            }
            let held = spent
                .pending
                .entry((name.to_owned(), g))
                .or_insert_with(|| SecretUse {
                    month,
                    ..SecretUse::default()
                });
            // A month that turned leaves the last one's behind: it limits nothing now.
            *held = held.in_month(month.max(held.month));
            if held.month == month {
                held.add(&add);
            }
        }
    }

    /// What this node spent that the log does not hold, as the notes of one
    /// `NoteOperatorSecretUse`, held as in flight until [`Self::settle`]; empty while one is
    /// in flight, or when nothing was spent.
    pub fn take(&self) -> Vec<SecretUseNote> {
        let mut spent = self.spent();
        if !spent.inflight.is_empty() {
            return Vec::new();
        }
        let keys: Vec<Key> = spent
            .pending
            .keys()
            .take(MAX_SECRET_USE_NOTES)
            .cloned()
            .collect();
        let mut notes = Vec::with_capacity(keys.len());
        for key in keys {
            let Some(used) = spent.pending.remove(&key) else {
                continue;
            };
            notes.push(SecretUseNote {
                name: key.0.clone(),
                grantee: key.1.clone(),
                use_: used.clone(),
            });
            let _prev = spent.inflight.insert(key, used);
        }
        notes
    }

    /// The note [`Self::take`] made was logged (`logged`), or not: then what it carried is
    /// pending again, for the next one.
    pub fn settle(&self, logged: bool) {
        let mut spent = self.spent();
        let inflight = std::mem::take(&mut spent.inflight);
        if logged {
            return;
        }
        for (key, used) in inflight {
            match spent.pending.get_mut(&key) {
                Some(held) if held.month == used.month => held.add(&used),
                Some(held) if held.month > used.month => {}
                _ => {
                    let _prev = spent.pending.insert(key, used);
                }
            }
        }
    }
}

/// What one run reported, and the limited secrets it carried, so its units count toward each
/// of them whichever came first. Clones of the run's [`calimero_app_host::UnitMeter`] tell it
/// ([`Self::tap`]).
pub struct RunSpend {
    ceilings: Arc<Ceilings>,
    inner: Mutex<RunInner>,
}

#[derive(Default)]
struct RunInner {
    /// Every unit the run reported, summed.
    reported: BTreeMap<String, u64>,
    /// The limited secrets a request of the run carried, with whom each counts toward.
    carried: BTreeMap<String, Reach>,
}

impl RunSpend {
    #[must_use]
    pub fn new(ceilings: Arc<Ceilings>) -> Arc<Self> {
        Arc::new(Self {
            ceilings,
            inner: Mutex::default(),
        })
    }

    fn inner(&self) -> MutexGuard<'_, RunInner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The tap for the run's unit meter.
    #[must_use]
    pub fn tap(self: &Arc<Self>) -> calimero_app_host::UnitTap {
        let run = Arc::clone(self);
        Arc::new(move |unit: &str, n: u64| run.reported(unit, n))
    }

    /// The run reported `n` of `unit`.
    pub fn reported(&self, unit: &str, n: u64) {
        let carried = {
            let mut inner = self.inner();
            let held = inner.reported.entry(unit.to_owned()).or_default();
            *held = held.saturating_add(n);
            inner.carried.clone()
        };
        let one = BTreeMap::from([(unit.to_owned(), n)]);
        for (name, reach) in carried {
            self.ceilings.add(&name, &reach, 0, &one);
        }
    }

    /// A request of the run carrying `name` for `grantees` was sent: counted, and the first
    /// time, with what the run reported so far.
    fn sent(&self, name: &str, reach: &Reach) {
        let earlier = {
            let mut inner = self.inner();
            if inner.carried.contains_key(name) {
                BTreeMap::new()
            } else {
                let _new = inner.carried.insert(name.to_owned(), reach.clone());
                inner.reported.clone()
            }
        };
        self.ceilings.add(name, reach, 1, &earlier);
    }

    /// The meter of the operator's limited secret `name`, which reached this run's instance
    /// through `reach`.
    #[must_use]
    pub fn meter(self: &Arc<Self>, name: &str, reach: Reach) -> GateMeter {
        GateMeter {
            run: Arc::clone(self),
            name: name.to_owned(),
            reach,
        }
    }
}

/// One run's [`SecretMeter`] for one of the operator's limited secrets.
pub struct GateMeter {
    run: Arc<RunSpend>,
    name: String,
    reach: Reach,
}

impl SecretMeter for GateMeter {
    fn admit(&self) -> Result<(), String> {
        self.run
            .ceilings
            .reached(&self.name, &self.reach)
            .map_or(Ok(()), Err)
    }

    fn sent(&self) {
        self.run.sent(&self.name, &self.reach);
    }
}

#[cfg(test)]
mod tests;
