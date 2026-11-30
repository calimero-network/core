//! Parallel builds on one group ([`Group::propose_parallel`]): the slow part of several
//! proposals (the node's guest runs) runs at once, each on the state ahead of the log as it
//! stood when the run began; then, one at a time and in the order the runs began, each is
//! checked against the state it will follow and appended as [`Group::propose_pipelined`]
//! appends, or run again there when what it read has changed.
//!
//! Spec: [Parallel runs within one app](https://calimero-network.github.io/core/protocol/write-path/#parallel-runs-within-one-app).

use std::collections::BTreeSet;
use std::sync::atomic::Ordering;
use std::sync::{Arc, PoisonError};

use tokio::sync::{watch, MutexGuard, Semaphore};

use crate::{machine, Basis, Group, Leadership, Machine, Proposal, Proposed, Spec, WriteError};

/// The most runs of one group that run at once in [`Group::propose_parallel`]; the next one
/// waits for a slot before it reads the state. Each holds a guest instance and its state's
/// snapshot, and a run whose reads were overwritten is work thrown away, so the cap bounds
/// both the memory and the waste.
pub const MAX_PARALLEL_RUNS: usize = 8;

/// How many times a build that holds its turn ([`Group::propose_parallel`]) tries again when
/// the applied state moved under it (an entry from elsewhere) before it answers
/// [`WriteError::Unavailable`].
const MAX_TRIES_IN_TURN: usize = 8;

/// One step of a parallel build ([`Group::propose_parallel`]).
pub enum Step<'m, M, P, R> {
    /// Under the proposal lock, on the state ahead of the log (the applied state with the
    /// entries in flight applied, as [`Group::propose_pipelined`] reads it) and its index.
    /// Answer [`Stepped::Run`] with everything the run needs, owned; take here what must be
    /// unique to the run (ids, timestamps), since runs that read the same state run at once.
    Read(&'m M, u64),
    /// No lock held, beside the group's other runs. Answer [`Stepped::Ran`] with what the run
    /// made and what it read, or [`Stepped::Again`] for a run that would reach outside the
    /// group (another app's call, an outbound request): it is run again alone, on the applied
    /// state, before any later run is appended.
    Run(P),
    /// Under the proposal lock, at this run's turn, on the state the entry will follow and its
    /// index ([`Basis::digest`] is that state's). Answer the entry ([`Stepped::Done`]) if
    /// everything the run read still holds there, else [`Stepped::Again`]: the build runs
    /// again on that state, still in its turn.
    Settle(&'m M, u64, R),
}

/// What a step of a parallel build answers.
pub enum Stepped<P, R> {
    /// The proposal.
    Done(Proposal),
    /// Go on in [`Step::Run`] with this.
    Run(P),
    /// Go on in [`Step::Settle`] with this.
    Ran(R),
    /// Run again: alone on the applied state when answered in [`Step::Run`], on the state the
    /// entry will follow when answered in [`Step::Settle`].
    Again,
}

/// What the runs of one group share ([`Group::propose_parallel`]).
pub(crate) struct Parallel {
    /// One permit per run that may run at once.
    slots: Semaphore,
    turns: std::sync::Mutex<Turns>,
    /// The turn being served: the oldest run not yet appended.
    serving: watch::Sender<u64>,
}

#[derive(Default)]
struct Turns {
    /// The next turn handed out.
    issued: u64,
    /// Turns given up out of order (the run's caller went away, or it failed before its turn).
    done: BTreeSet<u64>,
}

impl Parallel {
    pub(crate) fn new() -> Self {
        Self {
            slots: Semaphore::new(MAX_PARALLEL_RUNS),
            turns: std::sync::Mutex::new(Turns::default()),
            serving: watch::channel(0).0,
        }
    }

    /// The next turn, after every turn handed out before.
    fn turn(self: &Arc<Self>) -> Turn {
        let mut turns = self.turns.lock().unwrap_or_else(PoisonError::into_inner);
        let n = turns.issued;
        turns.issued += 1;
        Turn {
            parallel: Arc::clone(self),
            n,
        }
    }

    /// How many turns are handed out and not yet served.
    fn waiting(&self) -> u64 {
        let issued = self
            .turns
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .issued;
        issued - *self.serving.borrow()
    }
}

/// A run's place in the order its entry is appended in: taken as it reads the state, served
/// once every earlier one is, and given up when dropped (served or not).
struct Turn {
    parallel: Arc<Parallel>,
    n: u64,
}

impl Turn {
    /// Wait until every earlier turn is served or given up.
    async fn come(&self) {
        let mut rx = self.parallel.serving.subscribe();
        let _ours = rx.wait_for(|serving| *serving == self.n).await;
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut turns = self
            .parallel
            .turns
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let _new = turns.done.insert(self.n);
        self.parallel.serving.send_modify(|serving| {
            while turns.done.remove(serving) {
                *serving += 1;
            }
        });
    }
}

impl<M: Machine> Group<M> {
    /// [`Self::propose_pipelined`] with the build's slow part run beside other proposals' (up
    /// to [`MAX_PARALLEL_RUNS`] at once), each on the state ahead of the log as it stood when
    /// its run began; the entries are still appended one at a time, in the order the runs
    /// began, each on the digest chain [`Self::propose_pipelined`] keeps.
    /// ([Parallel runs within one app](https://calimero-network.github.io/core/protocol/write-path/#parallel-runs-within-one-app))
    ///
    /// `build` gets [`Step::Read`] under the proposal lock (with [`Basis::ahead`] set: other
    /// runs may be appended first), [`Step::Run`] with no lock, then, at the run's turn and
    /// under the lock again, [`Step::Settle`] on the state its entry will follow, with that
    /// state's digest to put in it. A settle that finds the run's reads overwritten answers
    /// [`Stepped::Again`] and the build runs again in its turn, with the lock held, as
    /// [`Self::propose_pipelined`] builds; a run that would reach outside the group answers
    /// it from [`Step::Run`] and runs again in its turn alone, on the applied state once the
    /// entries in flight have their answers ([`Basis::ahead`] clear). With nothing in flight
    /// and no other run waiting, the proposal is built that way at once, so a lone call runs
    /// as it does through [`Self::propose_pipelined`]. A proposal answered from the read step
    /// (a replay, a refusal) is built again the same way.
    ///
    /// The contract on the machine is [`Self::propose_pipelined`]'s: it applies an entry only
    /// on a state of the digest the entry carries.
    pub async fn propose_parallel<P, R, F>(&self, mut build: F) -> Result<Proposed, WriteError>
    where
        F: FnMut(Step<'_, M, P, R>, Basis) -> Stepped<P, R>,
    {
        let slot = self
            .parallel
            .slots
            .acquire()
            .await
            .map_err(|e| WriteError::Unavailable(e.to_string()))?;
        let guard = self.propose_lock.lock().await;
        self.pipeline.room().await;
        let leadership = self.led_term().await?;
        self.catch_up(leadership).await?;
        let spec = self.ahead_of_log(leadership).await;
        if spec.is_none() && self.parallel.waiting() == 0 {
            // Nothing in flight and no run beside it: built alone, on the applied state.
            drop(slot);
            return self
                .build_in_turn(guard, leadership, None, &mut build)
                .await;
        }
        let (read, basis) = match &spec {
            Some(s) => {
                let basis = Basis {
                    leadership,
                    digest: s.digest.to_bytes(),
                    ahead: true,
                };
                (build(Step::Read(&s.machine, s.last), basis), basis)
            }
            None => {
                let st = machine::read_applied(&self.shared)
                    .map_err(|e| WriteError::Unavailable(e.to_string()))?;
                let basis = Basis {
                    leadership,
                    digest: st.digest.to_bytes(),
                    ahead: true,
                };
                (
                    build(Step::Read(&st.machine, st.applied_index()), basis),
                    basis,
                )
            }
        };
        let Stepped::Run(handed) = read else {
            drop(slot);
            return self
                .build_in_turn(guard, leadership, spec, &mut build)
                .await;
        };
        let turn = self.parallel.turn();
        self.keep_ahead(spec);
        drop(guard);

        let ran = build(Step::Run(handed), basis);
        drop(slot);

        turn.come().await;
        let guard = self.propose_lock.lock().await;
        self.pipeline.room().await;
        let leadership = self.led_term().await?;
        self.catch_up(leadership).await?;
        let Stepped::Ran(ran) = ran else {
            // Out of the group, or a reply made from a state ahead of the log: alone, on the
            // applied state.
            self.pipeline.drained().await;
            self.pipeline.broken.store(false, Ordering::Release);
            self.keep_ahead(None);
            return self
                .build_in_turn(guard, leadership, None, &mut build)
                .await;
        };
        let spec = self.ahead_of_log(leadership).await;
        let settled = match &spec {
            Some(s) => {
                let basis = Basis {
                    leadership,
                    digest: s.digest.to_bytes(),
                    ahead: true,
                };
                build(Step::Settle(&s.machine, s.last, ran), basis)
            }
            None => {
                let st = machine::read_applied(&self.shared)
                    .map_err(|e| WriteError::Unavailable(e.to_string()))?;
                let basis = Basis {
                    leadership,
                    digest: st.digest.to_bytes(),
                    ahead: false,
                };
                build(Step::Settle(&st.machine, st.applied_index(), ran), basis)
            }
        };
        let result = match settled {
            Stepped::Done(Proposal::Append(cmd)) => {
                self.append_ahead(guard, spec, leadership, cmd).await
            }
            // What it read changed, or it answers without an entry: built again, in its turn.
            _ => {
                self.build_in_turn(guard, leadership, spec, &mut build)
                    .await
            }
        };
        drop(turn);
        result
    }

    /// The build of [`Self::propose_parallel`] with the proposal lock held throughout, on
    /// `spec` (the state ahead of the log; the applied state when `None`): read, run and
    /// settle, as [`Self::propose_pipelined`] builds. A run that would reach outside the group
    /// from a state ahead of the log, or a reply made there, is built again on the applied
    /// state once the entries in flight have their answers.
    async fn build_in_turn<P, R, F>(
        &self,
        guard: MutexGuard<'_, ()>,
        leadership: Leadership,
        mut spec: Option<Spec<M>>,
        build: &mut F,
    ) -> Result<Proposed, WriteError>
    where
        F: FnMut(Step<'_, M, P, R>, Basis) -> Stepped<P, R>,
    {
        for _ in 0..MAX_TRIES_IN_TURN {
            let ahead = spec.is_some();
            let (stepped, built_at) = match &spec {
                Some(s) => {
                    let basis = Basis {
                        leadership,
                        digest: s.digest.to_bytes(),
                        ahead: true,
                    };
                    let read = build(Step::Read(&s.machine, s.last), basis);
                    let ran = match read {
                        Stepped::Run(p) => build(Step::Run(p), basis),
                        other => other,
                    };
                    let settled = match ran {
                        // Nothing moved the state ahead of the log meanwhile: the lock is held.
                        Stepped::Ran(r) => build(Step::Settle(&s.machine, s.last, r), basis),
                        other => other,
                    };
                    (settled, s.last)
                }
                None => {
                    let (read, basis, read_at) = {
                        let st = machine::read_applied(&self.shared)
                            .map_err(|e| WriteError::Unavailable(e.to_string()))?;
                        let basis = Basis {
                            leadership,
                            digest: st.digest.to_bytes(),
                            ahead: false,
                        };
                        let at = st.applied_index();
                        (build(Step::Read(&st.machine, at), basis), basis, at)
                    };
                    let ran = match read {
                        // Off the read lock: an entry that commits meanwhile applies.
                        Stepped::Run(p) => build(Step::Run(p), basis),
                        other => other,
                    };
                    match ran {
                        Stepped::Ran(r) => {
                            let st = machine::read_applied(&self.shared)
                                .map_err(|e| WriteError::Unavailable(e.to_string()))?;
                            let at = st.applied_index();
                            let basis = Basis {
                                digest: st.digest.to_bytes(),
                                ..basis
                            };
                            (build(Step::Settle(&st.machine, at, r), basis), at)
                        }
                        other => (other, read_at),
                    }
                }
            };
            match stepped {
                Stepped::Done(Proposal::Append(cmd)) => {
                    return self.append_ahead(guard, spec, leadership, cmd).await;
                }
                Stepped::Done(Proposal::Reply(output)) if !ahead => {
                    // A read: confirmed as `propose_held` confirms one.
                    let read = self.confirm_leader().await?;
                    if built_at >= read {
                        return Ok(Proposed {
                            index: built_at,
                            output,
                            appended: false,
                        });
                    }
                }
                Stepped::Again if !ahead => {
                    // The applied state moved under the build (an entry from elsewhere).
                }
                Stepped::Done(Proposal::Reply(_)) | Stepped::Again => {
                    // Rests on entries in flight, or would reach outside the group: alone, on
                    // the applied state once they have their answers.
                    spec = None;
                    self.pipeline.drained().await;
                    self.pipeline.broken.store(false, Ordering::Release);
                }
                Stepped::Run(_) | Stepped::Ran(_) => {
                    return Err(WriteError::Unavailable(
                        "a parallel build answered a step out of order".into(),
                    ));
                }
            }
        }
        Err(WriteError::Unavailable(
            "the applied state kept moving under the build".into(),
        ))
    }
}
