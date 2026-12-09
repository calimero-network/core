//! Cross-app calls, as a run makes them.
//!
//! - `xcall.send` queues a message in the run's outbox; the node delivers it after the
//!   entry commits, only if the run ends `Ok`.
//! - `xcall.call`, `xcall.view` and `xcall.batch` reach another app synchronously through
//!   the node's [`XcallHost`] and wait for its answer ([`crate::xcall`] says how calls are
//!   keyed so a re-run replays them).

use std::collections::BTreeSet;
use std::sync::Arc;

use super::{args_hash, next_occurrence, HostCore};
use crate::types::{HostDenied, InvocationKind, Xcall};
use crate::xcall::{
    sync_xcall_key, SyncXcall, XcallHost, XcallKind, XcallRequest, MAX_SYNC_XCALLS,
    MAX_SYNC_XCALL_ARGS_BYTES, MAX_SYNC_XCALL_RESULT_BYTES, XCALL_SYNC_SELF, XCALL_SYNC_TOO_MANY,
    XCALL_SYNC_UNAVAILABLE,
};

/// xcalls one run may send.
pub const MAX_XCALLS: usize = 100;
/// Bytes of an xcall's target app id or method name.
pub const MAX_XCALL_NAME_BYTES: usize = 128;
/// `xcall.send`'s soft errors (the WIT `result<_, string>`).
pub const XCALL_TOO_MANY: &str = "too many xcalls";
pub const XCALL_BAD_TARGET: &str = "malformed xcall target";
pub const MAX_XCALL_REFS: usize = 16; // refs one `xcall.send-with-bytes` carries
pub const XCALL_TOO_MANY_REFS: &str = "too many refs in an xcall";
pub const XCALL_DUPLICATE_REF: &str = "a ref is named twice";

/// A synchronous xcall's answer, or why there is none.
type Answer = Result<Vec<u8>, String>;

impl HostCore {
    /// Queues an xcall in the run's outbox: logged writes only, delivered after the entry
    /// commits and only if the run ends `Ok`. A malformed target (empty, over
    /// [`MAX_XCALL_NAME_BYTES`], a reserved `__` method) or more than [`MAX_XCALLS`] is the
    /// WIT result's error; the target and arguments count toward
    /// [`super::run_limit::MAX_RUN_BYTES`].
    pub fn xcall_send(
        &mut self,
        app: &str,
        method: &str,
        args: &[u8],
    ) -> Result<Result<(), String>, HostDenied> {
        let bytes = target_bytes(app, method, args);
        self.burn_bytes(bytes);
        if !self.is_logged_write() {
            return Err(self.denied("xcall"));
        }
        if self.xcalls.len() >= MAX_XCALLS {
            return Ok(Err(XCALL_TOO_MANY.to_owned()));
        }
        if !is_valid_target(app, method) {
            return Ok(Err(XCALL_BAD_TARGET.to_owned()));
        }
        if let Err(limit) = self.charge(bytes) {
            return Ok(Err(limit.to_string()));
        }
        self.xcalls.push(Xcall {
            app: app.to_owned(),
            method: method.to_owned(),
            args: args.to_vec(),
            refs: Vec::new(),
        });
        Ok(Ok(()))
    }

    /// [`Self::xcall_send`] with byte refs the app holds, which the target receives as its own.
    /// Beyond `send`'s checks, in order: at most [`MAX_XCALL_REFS`], none named twice, each one
    /// the provider holds ([`NO_SUCH_FILE`](crate::files::NO_SUCH_FILE): a file this run made is
    /// not held yet), then the provider's [`crate::Files::may_send_ref`] and
    /// [`crate::Files::may_send_to`].
    pub fn xcall_send_with_bytes(
        &mut self,
        app: &str,
        method: &str,
        args: &[u8],
        refs: &[String],
    ) -> Result<Result<(), String>, HostDenied> {
        self.burn_bytes(refs.iter().map(String::len).sum());
        if !self.is_logged_write() {
            return Err(self.denied("xcall"));
        }
        if refs.len() > MAX_XCALL_REFS {
            return Ok(Err(XCALL_TOO_MANY_REFS.to_owned()));
        }
        let mut seen = BTreeSet::new();
        if !refs.iter().all(|r| seen.insert(r.as_str())) {
            return Ok(Err(XCALL_DUPLICATE_REF.to_owned()));
        }
        if refs.iter().any(|id| self.provider.info(id).is_none()) {
            return Ok(Err(crate::files::NO_SUCH_FILE.to_owned()));
        }
        if let Some(why) = refs
            .iter()
            .find_map(|id| self.provider.may_send_ref(id).err())
        {
            return Ok(Err(why));
        }
        if let Err(why) = self.provider.may_send_to(app) {
            return Ok(Err(why));
        }
        if let Err(why) = self.xcall_send(app, method, args)? {
            return Ok(Err(why));
        }
        if let Some(last) = self.xcalls.last_mut() {
            last.refs = refs.to_vec();
        }
        Ok(Ok(()))
    }

    /// Runs `method` of `app` synchronously, as one logged call of that app under a key
    /// derived from this run's (see [`crate::sync_xcall_key`]), and hands back its JSON
    /// result. Calls, timers and actions (`HostDenied` elsewhere: a delivered xcall makes
    /// none, so chains are one hop). A malformed target, the app itself, more than
    /// [`MAX_SYNC_XCALLS`], arguments over [`MAX_SYNC_XCALL_ARGS_BYTES`], an answer over
    /// [`MAX_SYNC_XCALL_RESULT_BYTES`] or the target's failure is the WIT result's error.
    pub fn xcall_call(
        &mut self,
        app: &str,
        method: &str,
        args: &[u8],
    ) -> Result<Answer, HostDenied> {
        self.burn_bytes(target_bytes(app, method, args));
        if !self.may_xcall(XcallKind::Call) {
            return Err(self.denied("xcall.call"));
        }
        let host = match self.sync_target(app, method, args) {
            Ok(host) => host,
            Err(e) => return Ok(Err(e)),
        };
        let key = self.next_sync_key(&host.key(), app, method, args);
        let answer = self.blocking(|_| bounded(host.call(app, method, args, &key)))?;
        Ok(self.answered(answer))
    }

    /// Runs view `method` of `app` on its latest committed state and hands back its JSON
    /// result. Calls, timers, views and actions (`HostDenied` elsewhere); refusals as for
    /// [`Self::xcall_call`].
    pub fn xcall_view(
        &mut self,
        app: &str,
        method: &str,
        args: &[u8],
    ) -> Result<Answer, HostDenied> {
        self.burn_bytes(target_bytes(app, method, args));
        if !self.may_xcall(XcallKind::View) {
            return Err(self.denied("xcall.view"));
        }
        self.give_up_read_set("the view reads another app");
        let host = match self.sync_target(app, method, args) {
            Ok(host) => host,
            Err(e) => return Ok(Err(e)),
        };
        let answer = self.blocking(|_| bounded(host.view(app, method, args)))?;
        Ok(self.answered(answer))
    }

    /// Runs every request of `requests` at once (the node's [`XcallHost::batch`]) and
    /// answers each in order, as [`Self::xcall_call`] and [`Self::xcall_view`] would have
    /// one after another: the same checks per request, each counted as one synchronous
    /// xcall, a call keyed with the occurrence it would have had in sequence (so a re-run
    /// replays it). A batch with a call where calls are refused, or any batch where views
    /// are, is `HostDenied`. A batch that would take the run past [`MAX_SYNC_XCALLS`] is
    /// refused whole: every request that passed its own checks answers
    /// [`XCALL_SYNC_TOO_MANY`] and none is counted.
    pub fn xcall_batch(&mut self, requests: &[XcallRequest]) -> Result<Vec<Answer>, HostDenied> {
        self.burn_bytes(requests.iter().fold(0usize, |n, r| {
            n.saturating_add(target_bytes(&r.app, &r.method, &r.args))
        }));
        if !self.may_xcall(XcallKind::View) {
            return Err(self.denied("xcall.batch"));
        }
        self.give_up_read_set("the view reads another app");
        if requests.iter().any(|r| r.kind == XcallKind::Call) && !self.may_xcall(XcallKind::Call) {
            return Err(self.denied("xcall.call"));
        }
        // `Some` is a request's answer already (its own check refused it); `None` is to send.
        let mut answers: Vec<Option<Answer>> = requests
            .iter()
            .map(|r| self.sync_check(&r.app, &r.method, &r.args).err().map(Err))
            .collect();
        let passed = answers.iter().filter(|a| a.is_none()).count();
        if passed == 0 {
            return Ok(answers.into_iter().flatten().collect());
        }
        let host = match &self.xcall_host {
            None => Err(XCALL_SYNC_UNAVAILABLE),
            Some(_) if self.sync_xcalls as usize + passed > MAX_SYNC_XCALLS as usize => {
                Err(XCALL_SYNC_TOO_MANY)
            }
            Some(host) => Ok(Arc::clone(host)),
        };
        let host = match host {
            Ok(host) => host,
            Err(refusal) => {
                return Ok(answers
                    .into_iter()
                    .map(|a| a.unwrap_or_else(|| Err(refusal.to_owned())))
                    .collect());
            }
        };
        // Within `MAX_SYNC_XCALLS` (checked above), so it fits.
        self.sync_xcalls += u32::try_from(passed).unwrap_or(MAX_SYNC_XCALLS);
        let run_key = host.key();
        let keys: Vec<Option<String>> = requests
            .iter()
            .zip(&answers)
            .map(|(r, a)| match (a, r.kind) {
                (None, XcallKind::Call) => {
                    Some(self.next_sync_key(&run_key, &r.app, &r.method, &r.args))
                }
                _ => None,
            })
            .collect();
        let sent: Vec<SyncXcall<'_>> = requests
            .iter()
            .zip(&answers)
            .zip(&keys)
            .filter(|((_, a), _)| a.is_none())
            .map(|((r, _), key)| SyncXcall {
                app: &r.app,
                method: &r.method,
                args: &r.args,
                key: key.as_deref(),
            })
            .collect();
        let mut replies = self.blocking(|_| host.batch(&sent))?.into_iter();
        for answer in answers.iter_mut().filter(|a| a.is_none()) {
            let reply = replies
                .next()
                .unwrap_or_else(|| Err("the node gave no answer to this xcall".to_owned()));
            *answer = Some(self.answered(bounded(reply)));
        }
        Ok(answers.into_iter().flatten().collect())
    }

    /// Whether this run may make a synchronous xcall of `kind`: calls in calls, timers and
    /// actions; views there and in views; never in a compute run.
    fn may_xcall(&self, kind: XcallKind) -> bool {
        if self.is_compute() {
            return false;
        }
        match self.inv.kind {
            InvocationKind::Call | InvocationKind::Timer | InvocationKind::Action => true,
            InvocationKind::View => kind == XcallKind::View,
            InvocationKind::XcallDeliver | InvocationKind::Init | InvocationKind::Migrate => false,
        }
    }

    /// The key of the next synchronous call of `app`'s `method` with `args` in this run, and
    /// that call counted for the occurrence of the next identical one.
    fn next_sync_key(&mut self, run_key: &str, app: &str, method: &str, args: &[u8]) -> String {
        let occurrence = next_occurrence(
            &mut self.sync_occurrences,
            (app.to_owned(), method.to_owned(), args_hash(args)),
        );
        sync_xcall_key(run_key, app, method, args, occurrence)
    }

    /// The checks of one synchronous xcall that need nothing from the node: its target and
    /// the size of its arguments.
    fn sync_check(&self, app: &str, method: &str, args: &[u8]) -> Result<(), String> {
        if !is_valid_target(app, method) {
            return Err(XCALL_BAD_TARGET.to_owned());
        }
        if app == self.app_id {
            return Err(XCALL_SYNC_SELF.to_owned());
        }
        if args.len() > MAX_SYNC_XCALL_ARGS_BYTES {
            return Err("xcall arguments too large".to_owned());
        }
        Ok(())
    }

    /// The checks every synchronous xcall makes before it reaches the node, and its count.
    fn sync_target(
        &mut self,
        app: &str,
        method: &str,
        args: &[u8],
    ) -> Result<Arc<dyn XcallHost>, String> {
        self.sync_check(app, method, args)?;
        let Some(host) = self.xcall_host.clone() else {
            return Err(XCALL_SYNC_UNAVAILABLE.to_owned());
        };
        if self.sync_xcalls >= MAX_SYNC_XCALLS {
            return Err(XCALL_SYNC_TOO_MANY.to_owned());
        }
        self.sync_xcalls += 1;
        Ok(host)
    }
}

/// Whether `app` and `method` may be an xcall's target: both 1 to
/// [`MAX_XCALL_NAME_BYTES`] bytes, and the method not a reserved `__` one.
fn is_valid_target(app: &str, method: &str) -> bool {
    let fits = |s: &str| !s.is_empty() && s.len() <= MAX_XCALL_NAME_BYTES;
    fits(app) && fits(method) && !method.starts_with("__")
}

/// A synchronous xcall's answer, refused past [`MAX_SYNC_XCALL_RESULT_BYTES`].
fn bounded(answer: Answer) -> Answer {
    match answer {
        Ok(out) if out.len() > MAX_SYNC_XCALL_RESULT_BYTES => {
            Err("xcall answer too large".to_owned())
        }
        other => other,
    }
}

/// The bytes an xcall hands the host: its target and arguments.
fn target_bytes(app: &str, method: &str, args: &[u8]) -> usize {
    app.len()
        .saturating_add(method.len())
        .saturating_add(args.len())
}
