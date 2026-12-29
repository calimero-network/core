//! A call's byte body held on the app's leader: its hold, the per-account caps and the budget of
//! bodies no file kept.

use std::collections::HashMap;
#[cfg(feature = "testing")]
use std::sync::atomic::Ordering;
use std::sync::Arc;

use axum::body::Bytes;
use calimero_log::Group;

use super::{mark_of, room, Session, State, UploadOp, UNKNOWN_CODE};
use crate::app::AppMachine;
use crate::component::{parse_hex32, FileMark};
use crate::error::ApiError;
use crate::files::PART_BYTES;
use crate::node::component::files::{files_unavailable, FILES_UNAVAILABLE};
use crate::node::Node;
use crate::types::AppRecord;

/// Bytes of one account's bodies, per app, that no file kept in the window: beyond it, no body begins.
pub(in crate::node::component) const MAX_UNUSED_BODY_BYTES: u64 = 256 << 20;
/// The same for one public link's visitors together, per app: their bodies are kept under the
/// link ([`crate::component::link_uploader`]), never the visitor's key, which a visitor mints
/// for free, so fresh keys share one budget, inside the app's ceiling below
/// ([Bodies from visitors](https://calimero-network.github.io/core/protocol/blobs/#bodies-from-visitors)).
#[allow(
    dead_code,
    reason = "named for the docs: the link's budget is an uploader's, this cap"
)]
pub(in crate::node::component) const MAX_UNUSED_LINK_BODY_BYTES: u64 = MAX_UNUSED_BODY_BYTES;
/// An app's ceiling over all accounts, in account caps: sign-ups do not multiply it past this.
const APP_UNUSED_BODY_CAPS: u64 = 16;
/// The least a body counts toward that cap: it holds a segment and an entry, however short.
const MIN_UNUSED_BODY_BYTES: u64 = PART_BYTES as u64;
/// How long an unused body counts: the sweep frees its disk after the same time.
const UNUSED_BODY_WINDOW_MS: u64 = crate::node::segments::SEGMENT_GRACE.as_millis() as u64;

/// The code of a call whose byte body did not reach a majority of the app's replicas.
const BYTES_UNAVAILABLE: &str = "BYTES_UNAVAILABLE";

/// What an account's bodies came to, as `(app, account)` to `(time ms, bytes, blob id)`: each
/// counts until the app holds its file, however late the call that records it ends.
pub(super) type Unused = HashMap<(String, String), Vec<(u64, u64, [u8; 32])>>;

/// A call's body held on the app's leader; dropping it, on any exit, ends the session.
pub struct BodyHold {
    node: Arc<Node>,
    app: AppRecord,
    account: String,
    upload: String,
    /// The peer that holds the session.
    at: Option<String>,
}

impl Drop for BodyHold {
    fn drop(&mut self) {
        let (node, app, account) = (
            Arc::clone(&self.node),
            self.app.clone(),
            self.account.clone(),
        );
        let (upload, mut at) = (std::mem::take(&mut self.upload), self.at.take());
        // Outside a runtime the session lapses on its own.
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            drop(rt.spawn(async move {
                let _ended = node
                    .upload_op(&app, &account, UploadOp::Abort { upload }, &mut at)
                    .await;
            }));
        }
    }
}

/// What a body of `size` bytes counts as toward the unused-body caps.
fn unused_cost(size: u64) -> u64 {
    size.max(MIN_UNUSED_BODY_BYTES)
}

/// `429` when `unused` bytes no call kept, the `in_flight` bodies and this `size` pass `cap`.
fn unused_room(cap: u64, unused: u64, in_flight: u64, size: u64) -> Result<(), ApiError> {
    if unused.saturating_add(in_flight).saturating_add(size) > cap {
        return Err(ApiError::new(
            429,
            "TOO_MANY_UNUSED_BODIES",
            "this account, public link or app has as many request bodies that no call kept as it may; wait or send fewer",
        ));
    }
    Ok(())
}

/// `429` when `bodies` in flight (their `bytes`) and this `size` pass `max_bodies` or the whole
/// parts they may hold.
fn body_room(bodies: usize, bytes: u64, size: u64, max_bodies: usize) -> Result<(), ApiError> {
    room(
        (bodies, bytes, size),
        (max_bodies, max_bodies as u64 * PART_BYTES as u64),
        (
            "TOO_MANY_BODIES",
            "this caller has as many request bodies in flight as it may",
        ),
    )
}

/// `503 BYTES_UNAVAILABLE`: [`files_unavailable`] for a call's byte body, with `Retry-After`.
pub(crate) fn bytes_unavailable() -> ApiError {
    let mut e = files_unavailable();
    e.code = BYTES_UNAVAILABLE.to_owned();
    e.message = "the replicas could not take the body; retry with the same key".to_owned();
    e.retry_after = Some(1);
    e
}

/// The bytes `key` has in `unused` within the window ending `now` whose file no `held` app
/// has; the others are dropped.
fn unused_bytes(
    unused: &mut Unused,
    key: &(String, String),
    now: u64,
    held: impl Fn(&[u8; 32]) -> bool,
) -> u64 {
    let Some(spent) = unused.get_mut(key) else {
        return 0;
    };
    spent.retain(|(at, _, id)| now.saturating_sub(*at) < UNUSED_BODY_WINDOW_MS && !held(id));
    let total = spent.iter().map(|(_, bytes, _)| bytes).sum();
    if spent.is_empty() {
        let _gone = unused.remove(key);
    }
    total
}

#[cfg(test)]
mod tests;

impl Node {
    /// A call's byte body on a majority of the app's voters, unlogged and uncharged: its mark. It
    /// stays counted and kept until the hold drops, then goes unless an entry records it.
    pub async fn store_body(
        &self,
        app: &AppRecord,
        bytes: Bytes,
        account: &str,
        content_type: Option<String>,
    ) -> Result<(FileMark, BodyHold), ApiError> {
        if bytes.len() > PART_BYTES {
            return Err(crate::node::part_too_large());
        }
        let this = self.this.lock().ok().and_then(|w| w.upgrade());
        let begin = UploadOp::BeginBody {
            size: bytes.len() as u64,
            content_type,
        };
        let mut at = None;
        let begun = self.upload_op(app, account, begin, &mut at).await?;
        let upload = begun["uploadId"].as_str().unwrap_or_default().to_owned();
        let mut hold = BodyHold {
            node: this.ok_or_else(|| ApiError::unavailable("the node is stopping"))?,
            app: app.clone(),
            account: account.to_owned(),
            upload: upload.clone(),
            at,
        };
        let part = UploadOp::Part {
            upload: upload.clone(),
            k: 0,
            bytes,
        };
        let sealed = async {
            let _next = self.upload_op(app, account, part, &mut hold.at).await?;
            let complete = UploadOp::Complete { upload };
            self.upload_op(app, account, complete, &mut hold.at).await
        }
        .await
        .map_err(|e| {
            // A new leader does not know the upload the old one began for this body.
            if [FILES_UNAVAILABLE, UNKNOWN_CODE].contains(&e.code.as_str()) {
                bytes_unavailable()
            } else {
                e
            }
        })?;
        let mark =
            serde_json::from_value(sealed).map_err(|e| ApiError::internal(&e.to_string()))?;
        Ok((mark, hold))
    }

    /// Counts a body against its account's budget until the app holds its file, even one a call
    /// still running records after the hold ended; the segments are left to the sweep.
    pub(super) fn note_unused_body(&self, session: &Session, st: &State) {
        let Some(id) = mark_of(st).ok().and_then(|m| parse_hex32(&m.id)) else {
            return;
        };
        if st.segments.is_empty() {
            return;
        }
        let key = (session.app_id.clone(), session.account.clone());
        let now = self.app_clock().now_ms();
        let mut unused =
            (self.uploads.unused.lock()).unwrap_or_else(std::sync::PoisonError::into_inner);
        let cost = unused_cost(session.size);
        unused.entry(key).or_default().push((now, cost, id));
    }

    /// What the bodies no file kept add up to at `now`: `key`'s, and its whole app's.
    fn unused_now(&self, g: &Group<AppMachine>, key: &(String, String), now: u64) -> (u64, u64) {
        let held = |id: &[u8; 32]| g.read_local(|m, _| m.holds_blob(id));
        let mut unused =
            (self.uploads.unused.lock()).unwrap_or_else(std::sync::PoisonError::into_inner);
        let mine = unused_bytes(&mut unused, key, now, held);
        let keys: Vec<_> = (unused.keys().filter(|k| k.0 == key.0)).cloned().collect();
        let app = (keys.iter())
            .map(|k| unused_bytes(&mut unused, k, now, held))
            .sum();
        (mine, app)
    }

    #[cfg(feature = "testing")]
    fn unused_cap(&self) -> u64 {
        self.probes.unused_body_cap.load(Ordering::Relaxed)
    }

    #[cfg(not(feature = "testing"))]
    #[allow(clippy::unused_self)]
    fn unused_cap(&self) -> u64 {
        MAX_UNUSED_BODY_BYTES
    }

    /// What `account`'s bodies no file kept add up to on `app_id` now (feature `testing`).
    #[cfg(feature = "testing")]
    pub fn unused_body_bytes(&self, app_id: &str, account: &str) -> u64 {
        let key = (app_id.to_owned(), account.to_owned());
        let g = self.hosted(app_id).expect("the app is here");
        self.unused_now(&g, &key, self.app_clock().now_ms()).0
    }

    /// Rejects a body that passes its account's or its app's caps on bodies in flight and bodies
    /// no file kept; `open` is the leader's sessions.
    pub(super) fn body_quota(
        &self,
        open: &HashMap<String, Arc<Session>>,
        app: &AppRecord,
        account: &str,
        (size, now): (u64, u64),
    ) -> Result<(), ApiError> {
        let owner = account;
        let bodies = || open.values().filter(|s| s.app_id == app.app_id);
        let mine = || bodies().filter(|s| s.account == owner);
        let (count, bytes) = mine().fold((0, 0), |(n, b), s| (n + 1, b + s.size));
        let max_bodies = self.sys(|s| s.fleet.quotas.max_bodies_per_account) as usize;
        body_room(count, bytes, size, max_bodies)?;
        let cost = unused_cost(size);
        let in_flight = |held: &mut dyn Iterator<Item = &Arc<Session>>| -> u64 {
            held.map(|s| unused_cost(s.size)).sum()
        };
        let key = (app.app_id.clone(), owner.to_owned());
        // Which bodies a file kept is the app's to say, which it cannot while a snapshot installs.
        let g = (self.hosted(&app.app_id))
            .ok_or_else(|| ApiError::unavailable("this replica installs a snapshot"))?;
        let (unused, app_unused) = self.unused_now(&g, &key, now);
        unused_room(self.unused_cap(), unused, in_flight(&mut mine()), cost)?;
        let app_cap = self.unused_cap().saturating_mul(APP_UNUSED_BODY_CAPS);
        unused_room(app_cap, app_unused, in_flight(&mut bodies()), cost)
    }
}
