//! A job's files delivered to its app as calls of the app's `#[app::job_delivery]` method.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::jobs::{Delivery, DeliveryEnd, FinalDelivery, Job, JobState};
use super::xcall::{DeadLetter, XCALL_WINDOW_MS};
use super::{parse_hex32, AppMachine, CallBody, CallEntry, Caller, Status};
use crate::error::ApiError;

pub const APP_REFUSED: &str = "APP_REFUSED"; // the app's method refused it or failed
pub const NO_DELIVERY_METHOD: &str = "NO_DELIVERY_METHOD"; // the running release marks none
pub const QUOTA_EXCEEDED: &str = "QUOTA_EXCEEDED"; // the app may hold no more files
pub const FILE_GONE: &str = "FILE_GONE"; // the job no longer holds the file
pub const TIMEOUT: &str = "TIMEOUT"; // not delivered within the retry window

/// Which job's delivery a call carries.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeliveryFrom {
    pub job: String,
    pub index: u32,
}

/// The leader's backoff for the delivery at the head of an app's queue, which blocks the rest:
/// which delivery, its attempts and the app time of the next one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Backoff {
    pub from: DeliveryFrom,
    pub attempts: u32,
    pub next_at: u64,
}

impl Backoff {
    /// The attempts and next time `held` keeps for `from`: none once the delivery it was made
    /// for ended, by any path, and another heads the queue.
    #[must_use]
    pub fn of(held: Option<&Self>, from: &DeliveryFrom) -> Option<(u32, u64)> {
        held.filter(|b| b.from == *from)
            .map(|b| (b.attempts, b.next_at))
    }
}

/// What came of one delivery attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Settled {
    Logged,
    Retry,
    Dead(&'static str),
}

/// What an attempt that ended `ran` means for a delivery queued at `queued_ms`, at `now_ms`.
/// `ran` is whether the logged call timed out, or why it was refused.
pub fn settle(ran: &Result<bool, ApiError>, queued_ms: u64, now_ms: u64) -> Settled {
    let late = now_ms >= queued_ms.saturating_add(XCALL_WINDOW_MS);
    match ran {
        Ok(false) => Settled::Logged,
        Err(e) if e.code == QUOTA_EXCEEDED => Settled::Dead(QUOTA_EXCEEDED),
        // A refusal before the log is the node's (a method an upgrade moved), never the app's.
        Ok(true) | Err(_) => retry_until(late),
    }
}

fn retry_until(late: bool) -> Settled {
    if late {
        Settled::Dead(TIMEOUT)
    } else {
        Settled::Retry
    }
}

/// Whether `code` is one the leader may end a delivery with: `APP_REFUSED` is only ever the
/// logged call's own answer.
fn is_delivery_code(code: &str) -> bool {
    [NO_DELIVERY_METHOD, QUOTA_EXCEEDED, FILE_GONE, TIMEOUT].contains(&code)
}

impl AppMachine {
    /// The pending delivery queued first.
    #[must_use]
    pub fn next_delivery(&self) -> Option<(DeliveryFrom, Delivery)> {
        let rows = self.state.component.tables.job_deliveries();
        let ((job, index), delivery) = rows.first("queued", &[])?;
        Some((DeliveryFrom { job, index }, delivery))
    }

    /// The args and the app's copy of the file a call of delivery `from` carries; a job's final
    /// delivery carries no file.
    #[must_use]
    pub fn delivery_call(&self, from: &DeliveryFrom) -> Option<(Value, Option<CallBody>)> {
        let c = &self.state.component;
        let row = (c.tables.job_deliveries()).get(&(from.job.clone(), from.index))?;
        let job = c.tables.jobs().get(&from.job)?;
        let mut args = json!({
            "job": from.job,
            "index": from.index,
            "name": row.name,
            "submitter": job.principal.account().unwrap_or_default(),
            "via": job.via,
        });
        if let Some(end) = &row.end {
            args["end"] = json!(end);
            return Some((args, None));
        }
        let kept = c.blobs.records.get(&parse_hex32(&row.file.as_ref()?.id)?)?;
        let segments: Vec<[u8; 32]> = (kept.file.segments.iter())
            .map(|s| parse_hex32(s))
            .collect::<Option<_>>()?;
        let id = crate::files::file_id(&segments);
        let copy = CallBody {
            mark: kept.mark(&id)?,
            uploader: format!("job:{}", from.job),
            visitor: None,
            sources: kept.file.sources.clone(),
            known: c.blobs.records.contains_key(&id),
        };
        Some((args, Some(copy)))
    }

    /// Whether `call` is exactly what the node's delivery `from` makes: the system's plain call,
    /// with the delivery's args and, when it ran `Ok`, the app's copy of its file.
    pub(super) fn is_delivery(&self, from: &DeliveryFrom, call: &CallEntry) -> bool {
        let Some((args, copy)) = self.delivery_call(from) else {
            return false;
        };
        let ran = call.outcome.status == Status::Ok;
        let received: Vec<CallBody> = copy.filter(|_| ran).into_iter().collect();
        call.caller == Caller::System
            && call.args == args
            && call.received == received
            && call.body.is_none()
            && call.xcall.is_none()
            && call.via.is_none()
    }

    /// Ends delivery `from`: counted as delivered, or dead-lettered with `code`; a job's final
    /// delivery is counted in neither. Whether it was pending.
    pub(super) fn end_delivery(
        &mut self,
        from: &DeliveryFrom,
        code: Option<&str>,
        ts_ms: u64,
    ) -> bool {
        let c = &mut self.state.component;
        let key = (from.job.clone(), from.index);
        let Some(row) = c.tables.job_deliveries().remove(&key) else {
            return false;
        };
        if let Some(mut job) = c.tables.jobs().get(&from.job) {
            if row.end.is_some() {
                job.final_delivery = None;
            } else if let Some(code) = code {
                job.dead_deliveries += 1;
                if let Err(at) = job.dead_codes.binary_search(&code.to_owned()) {
                    job.dead_codes.insert(at, code.to_owned());
                }
            } else {
                job.delivered += 1;
            }
            self.queue_final(&mut job, ts_ms);
            self.release_when_done(&job);
            let _old = (self.state.component.tables.jobs()).insert(job.id.clone(), job);
        }
        if let Some(code) = code {
            let c = &mut self.state.component;
            let letter = DeadLetter {
                seq: u64::from(from.index),
                job: Some(from.job.clone()),
                app: self.app_id.to_string(),
                method: c.head.job_delivery.clone().unwrap_or_default(),
                reason: code.to_owned(),
                at_ms: ts_ms,
            };
            c.head.xcall.push_dead(&c.tables, letter);
        }
        true
    }

    /// Queues `job`'s final delivery once it ended and every earlier delivery is resolved; none
    /// when the head has no delivery method. Owed once, so a replay queues nothing.
    pub(super) fn queue_final(&mut self, job: &mut Job, ts_ms: u64) {
        let resolved = job.delivered + job.dead_deliveries >= job.delivery_count;
        if job.state == JobState::Running
            || job.final_delivery != Some(FinalDelivery::Owed)
            || !resolved
        {
            return;
        }
        let c = &mut self.state.component;
        if c.head.job_delivery.is_none() {
            job.final_delivery = None;
            return;
        }
        let row = Delivery {
            file: None,
            name: String::new(),
            queued_ms: ts_ms,
            end: Some(DeliveryEnd {
                state: job.state,
                reason: job.reason.clone(),
                delivered: job.delivered,
                dropped: job.dead_deliveries,
                dropped_codes: job.dead_codes.clone(),
            }),
        };
        let _new = (c.tables.job_deliveries()).insert((job.id.clone(), job.delivery_count), row);
        job.final_delivery = Some(FinalDelivery::Queued);
    }

    /// Applies `componentJobDeliveryDone`: a pending delivery ends dead-lettered with a fixed code.
    pub(super) fn apply_delivery_done(
        &mut self,
        from: &DeliveryFrom,
        code: &str,
        ts_ms: u64,
    ) -> bool {
        let head = &mut self.state.component.head;
        head.last_ts_ms = head.last_ts_ms.max(ts_ms);
        self.may_end_delivery(from, code) && self.end_delivery(from, Some(code), ts_ms)
    }

    /// Whether `componentJobDeliveryDone` would end pending delivery `from` with `code`: the
    /// leader proposes only such an ending.
    #[must_use]
    pub fn may_end_delivery(&self, from: &DeliveryFrom, code: &str) -> bool {
        let c = &self.state.component;
        let unmarked = code != NO_DELIVERY_METHOD || c.head.job_delivery.is_none();
        let row = (c.tables.job_deliveries()).get(&(from.job.clone(), from.index));
        let has_file = row.as_ref().is_some_and(|r| r.end.is_none());
        let fits = code != FILE_GONE || has_file;
        is_delivery_code(code) && unmarked && fits && row.is_some()
    }
}
