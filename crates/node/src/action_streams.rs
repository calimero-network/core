//! The live text of the actions this node runs, for whoever started each to watch
//! (`GET /apps/{app}/actions/{id}/stream`): the redacted reasoning and answer of every
//! streamed chat completion an attempt makes, kept in memory only, never logged, stored or
//! replicated. A retry starts the text over; an ended stream stays for late subscribers.
//!
//! Spec: [Watching an action](https://calimero-network.github.io/core/protocol/execution/#watching-an-action)

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use calimero_outbound::DeltaSink;
use tokio::sync::mpsc;

pub const MAX_ACTION_BUFFER: usize = 1024 * 1024; // released text one action's stream keeps
pub const MAX_ACTION_STREAMS: usize = 256; // streams one node keeps, idle ones included
pub const MAX_BUFFERED: usize = 64 * 1024 * 1024; // released text all of a node's streams keep
pub const IDLE_GRACE: Duration = Duration::from_secs(60); // an ended or idle stream's life
pub const TOO_LARGE: &str = "stream too large"; // the `end` of a stream past a byte cap

/// One step of an action's stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Frame {
    Reasoning(String),
    Delta(String),
    /// A retry began: what came before is void.
    Reset,
    /// The action ended; `Some` names why it failed.
    End(Option<String>),
}

/// Why a subscription was not opened here.
#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    /// Nothing here: the action runs elsewhere, or not at all.
    Absent,
    /// The action is another account's.
    NotStarter,
    /// The node keeps [`MAX_ACTION_STREAMS`] already.
    Full,
}

/// An open subscription: what was buffered, then what follows, until [`Frame::End`].
pub struct Subscription {
    pub buffered: Vec<Frame>,
    pub live: mpsc::UnboundedReceiver<Frame>,
}

type Key = (String, String);

/// The node's action streams.
#[derive(Default)]
pub struct ActionStreams {
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    streams: HashMap<Key, Stream>,
    /// The text every stream holds.
    bytes: usize,
}

struct Stream {
    /// The account of whoever started the action: only they subscribe.
    starter: Option<String>,
    frames: Vec<Frame>,
    bytes: usize,
    ended: bool,
    /// Since when no attempt has been writing; dropped [`IDLE_GRACE`] later.
    idle_since: Option<Instant>,
    watchers: Vec<mpsc::UnboundedSender<Frame>>,
}

impl Stream {
    fn new(starter: Option<String>, now: Instant) -> Self {
        Self {
            starter,
            frames: Vec::new(),
            bytes: 0,
            ended: false,
            idle_since: Some(now),
            watchers: Vec::new(),
        }
    }

    fn send(&mut self, frame: &Frame) {
        self.watchers.retain(|w| w.send(frame.clone()).is_ok());
    }
}

impl ActionStreams {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// An attempt at `app`'s action `id` begins here: its sink (`None`: the node is full). Text
    /// from an earlier attempt is dropped and its subscribers get [`Frame::Reset`].
    pub fn begin(
        self: &Arc<Self>,
        app: &str,
        id: &str,
        starter: Option<&str>,
    ) -> Option<Arc<dyn DeltaSink>> {
        let now = Instant::now();
        let mut inner = self.lock();
        inner.sweep(now);
        let key = (app.to_owned(), id.to_owned());
        if !inner.streams.contains_key(&key) && inner.streams.len() >= MAX_ACTION_STREAMS {
            return None;
        }
        let Inner { streams, bytes } = &mut *inner;
        let stream = streams
            .entry(key.clone())
            .or_insert_with(|| Stream::new(starter.map(str::to_owned), now));
        if !stream.frames.is_empty() || stream.ended {
            *bytes -= stream.bytes;
            stream.frames.clear();
            stream.bytes = 0;
            stream.ended = false;
            stream.send(&Frame::Reset);
        }
        stream.idle_since = None;
        Some(Arc::new(Sink {
            streams: Arc::clone(self),
            key,
        }))
    }

    /// The attempt that began at `app`'s action `id` ended without ending the action (it
    /// is retried): the stream waits [`IDLE_GRACE`] for the next.
    pub fn pause(&self, app: &str, id: &str) {
        let mut inner = self.lock();
        if let Some(s) = inner.streams.get_mut(&(app.to_owned(), id.to_owned())) {
            s.idle_since = Some(Instant::now());
        }
    }

    /// `app`'s action `id` ended (`failed` names why it failed): its subscribers get
    /// [`Frame::End`]; late ones still do for [`IDLE_GRACE`].
    pub fn end(&self, app: &str, id: &str, failed: Option<String>) {
        let mut inner = self.lock();
        if let Some(s) = inner.streams.get_mut(&(app.to_owned(), id.to_owned())) {
            s.finish(Frame::End(failed), Instant::now());
        }
    }

    /// Forgets `app`'s action `id`: its subscribers' streams close without an end, so they
    /// open them again where the action now runs.
    pub fn forget(&self, app: &str, id: &str) {
        let mut inner = self.lock();
        if let Some(s) = inner.streams.remove(&(app.to_owned(), id.to_owned())) {
            inner.bytes -= s.bytes;
        }
    }

    /// Opens `account`'s subscription to `app`'s action `id`; with no stream here yet, one for
    /// the action `pending` names the starter of (`None`: none is about to run here).
    ///
    /// # Errors
    /// [`Refused`].
    pub fn subscribe(
        &self,
        app: &str,
        id: &str,
        account: &str,
        pending: impl FnOnce() -> Option<Option<String>>,
    ) -> Result<Subscription, Refused> {
        let now = Instant::now();
        let mut inner = self.lock();
        inner.sweep(now);
        let key = (app.to_owned(), id.to_owned());
        if !inner.streams.contains_key(&key) {
            let starter = pending().ok_or(Refused::Absent)?;
            if starter.as_deref() != Some(account) {
                return Err(Refused::NotStarter);
            }
            if inner.streams.len() >= MAX_ACTION_STREAMS {
                return Err(Refused::Full);
            }
            let _new = inner.streams.insert(key.clone(), Stream::new(starter, now));
        }
        let Some(stream) = inner.streams.get_mut(&key) else {
            return Err(Refused::Absent);
        };
        if stream.starter.as_deref() != Some(account) {
            return Err(Refused::NotStarter);
        }
        let (tx, live) = mpsc::unbounded_channel();
        if !stream.ended {
            stream.watchers.push(tx);
        }
        Ok(Subscription {
            buffered: stream.frames.clone(),
            live,
        })
    }

    /// The streams this node keeps, and the bytes of text they hold.
    pub fn open(&self) -> (usize, usize) {
        let inner = self.lock();
        (inner.streams.len(), inner.bytes)
    }

    /// Text released for `key`'s stream: kept and sent, or past a byte cap, its end.
    fn push(&self, key: &Key, frame: Frame) {
        let mut inner = self.lock();
        let total = inner.bytes;
        let Some(stream) = inner.streams.get_mut(key) else {
            return;
        };
        if stream.ended {
            return;
        }
        let len = match &frame {
            Frame::Reasoning(t) | Frame::Delta(t) => t.len(),
            Frame::Reset | Frame::End(_) => 0,
        };
        if stream.bytes + len > MAX_ACTION_BUFFER || total + len > MAX_BUFFERED {
            stream.finish(Frame::End(Some(TOO_LARGE.to_owned())), Instant::now());
            return;
        }
        stream.bytes += len;
        stream.send(&frame);
        stream.frames.push(frame);
        inner.bytes += len;
    }
}

impl Stream {
    /// The stream's last frame: sent, kept for late subscribers, and every watcher let go.
    fn finish(&mut self, end: Frame, now: Instant) {
        if self.ended {
            return;
        }
        self.send(&end);
        self.frames.push(end);
        self.watchers.clear();
        self.ended = true;
        self.idle_since = Some(now);
    }
}

impl Inner {
    /// Drops the streams idle for longer than [`IDLE_GRACE`].
    fn sweep(&mut self, now: Instant) {
        let mut freed = 0;
        self.streams.retain(|_, s| {
            let keep = s
                .idle_since
                .is_none_or(|at| now.duration_since(at) <= IDLE_GRACE);
            if !keep {
                freed += s.bytes;
            }
            keep
        });
        self.bytes -= freed;
    }
}

/// One attempt's sink: the outbound gate's redacted text, into its action's stream.
struct Sink {
    streams: Arc<ActionStreams>,
    key: Key,
}

impl std::fmt::Debug for Sink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sink").field("key", &self.key).finish()
    }
}

impl DeltaSink for Sink {
    fn reasoning(&self, text: &str) {
        self.streams
            .push(&self.key, Frame::Reasoning(text.to_owned()));
    }

    fn delta(&self, text: &str) {
        self.streams.push(&self.key, Frame::Delta(text.to_owned()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const APP: &str = "app-1";
    const ALICE: &str = "alice";

    fn none_pending() -> Option<Option<String>> {
        None
    }

    fn drain(rx: &mut mpsc::UnboundedReceiver<Frame>) -> Vec<Frame> {
        let mut out = Vec::new();
        while let Ok(f) = rx.try_recv() {
            out.push(f);
        }
        out
    }

    fn delta(t: &str) -> Frame {
        Frame::Delta(t.to_owned())
    }

    #[test]
    fn a_late_subscriber_gets_what_was_buffered_then_what_follows_until_the_end() {
        let s = Arc::new(ActionStreams::default());
        let sink = s.begin(APP, "a1", Some(ALICE)).expect("a sink");
        sink.reasoning("hmm");
        sink.delta("Par");
        let mut sub = s.subscribe(APP, "a1", ALICE, none_pending).expect("open");
        assert_eq!(
            sub.buffered,
            [Frame::Reasoning("hmm".to_owned()), delta("Par")]
        );
        sink.delta("is.");
        s.end(APP, "a1", None);
        sink.delta("after the end");
        assert_eq!(drain(&mut sub.live), [delta("is."), Frame::End(None)]);
        assert!(sub
            .live
            .try_recv()
            .is_err_and(|e| e == tokio::sync::mpsc::error::TryRecvError::Disconnected));

        let late = s
            .subscribe(APP, "a1", ALICE, none_pending)
            .expect("in its grace");
        assert_eq!(
            late.buffered,
            [
                Frame::Reasoning("hmm".to_owned()),
                delta("Par"),
                delta("is."),
                Frame::End(None)
            ]
        );
    }

    #[test]
    fn a_retry_resets_the_stream_and_its_subscribers() {
        let s = Arc::new(ActionStreams::default());
        let first = s.begin(APP, "a1", Some(ALICE)).expect("a sink");
        first.delta("half an ans");
        let mut sub = s.subscribe(APP, "a1", ALICE, none_pending).expect("open");
        s.pause(APP, "a1");
        let second = s.begin(APP, "a1", Some(ALICE)).expect("a sink");
        second.delta("whole");
        assert_eq!(drain(&mut sub.live), [Frame::Reset, delta("whole")]);
        let late = s.subscribe(APP, "a1", ALICE, none_pending).expect("open");
        assert_eq!(late.buffered, [delta("whole")]);
        assert_eq!(s.open(), (1, 5));
    }

    #[test]
    fn only_the_starter_subscribes_and_a_pending_action_opens_its_stream() {
        let s = Arc::new(ActionStreams::default());
        let _sink = s.begin(APP, "a1", Some(ALICE)).expect("a sink");
        assert_eq!(
            s.subscribe(APP, "a1", "bob", none_pending).err(),
            Some(Refused::NotStarter)
        );
        assert_eq!(
            s.subscribe(APP, "a2", ALICE, none_pending).err(),
            Some(Refused::Absent)
        );
        let pending = || Some(Some(ALICE.to_owned()));
        assert_eq!(
            s.subscribe(APP, "a2", "bob", pending).err(),
            Some(Refused::NotStarter)
        );
        let mut early = s.subscribe(APP, "a2", ALICE, pending).expect("open");
        assert!(early.buffered.is_empty());
        let sink = s.begin(APP, "a2", Some(ALICE)).expect("a sink");
        sink.delta("first");
        assert_eq!(drain(&mut early.live), [delta("first")], "no reset");
    }

    #[test]
    fn a_stream_past_its_buffer_ends_too_large() {
        let s = Arc::new(ActionStreams::default());
        let sink = s.begin(APP, "a1", Some(ALICE)).expect("a sink");
        let mut sub = s.subscribe(APP, "a1", ALICE, none_pending).expect("open");
        sink.delta(&"x".repeat(MAX_ACTION_BUFFER));
        sink.delta("y");
        sink.delta("z");
        s.end(APP, "a1", None);
        let got = drain(&mut sub.live);
        assert_eq!(got.len(), 2);
        assert_eq!(got[1], Frame::End(Some(TOO_LARGE.to_owned())));
    }

    #[test]
    fn the_node_keeps_at_most_its_streams_and_bytes() {
        let s = Arc::new(ActionStreams::default());
        let per = MAX_BUFFERED / 64;
        let sinks: Vec<_> = (0..64)
            .map(|i| {
                let sink = s.begin(APP, &format!("a{i}"), Some(ALICE)).expect("a sink");
                sink.delta(&"x".repeat(per));
                sink
            })
            .collect();
        assert_eq!(s.open(), (64, MAX_BUFFERED));
        let over = s.begin(APP, "over", Some(ALICE)).expect("a sink");
        over.delta("y");
        let sub = s.subscribe(APP, "over", ALICE, none_pending).expect("open");
        assert_eq!(sub.buffered, [Frame::End(Some(TOO_LARGE.to_owned()))]);
        drop(sinks);

        for i in 65..MAX_ACTION_STREAMS {
            let _sink = s.begin(APP, &format!("a{i}"), Some(ALICE)).expect("a sink");
        }
        assert!(s.begin(APP, "one-more", Some(ALICE)).is_none());
        let pending = || Some(Some(ALICE.to_owned()));
        assert_eq!(
            s.subscribe(APP, "one-more", ALICE, pending).err(),
            Some(Refused::Full)
        );
    }

    #[test]
    fn an_ended_or_idle_stream_is_dropped_after_its_grace() {
        let s = Arc::new(ActionStreams::default());
        let sink = s.begin(APP, "ended", Some(ALICE)).expect("a sink");
        sink.delta("done");
        s.end(APP, "ended", None);
        let _running = s.begin(APP, "running", Some(ALICE)).expect("a sink");
        let _idle = s.begin(APP, "retried", Some(ALICE)).expect("a sink");
        s.pause(APP, "retried");

        s.lock().sweep(Instant::now() + IDLE_GRACE / 2);
        assert_eq!(s.open(), (3, 4));
        s.lock()
            .sweep(Instant::now() + IDLE_GRACE + Duration::from_secs(1));
        assert_eq!(s.open(), (1, 0));
        assert!(s.subscribe(APP, "running", ALICE, none_pending).is_ok());
        assert_eq!(
            s.subscribe(APP, "ended", ALICE, none_pending).err(),
            Some(Refused::Absent)
        );
    }

    #[test]
    fn a_forgotten_stream_closes_its_subscribers_without_an_end() {
        let s = Arc::new(ActionStreams::default());
        let sink = s.begin(APP, "a1", Some(ALICE)).expect("a sink");
        sink.delta("so far");
        let mut sub = s.subscribe(APP, "a1", ALICE, none_pending).expect("open");
        s.forget(APP, "a1");
        sink.delta("lost");
        assert!(drain(&mut sub.live).is_empty());
        assert!(sub
            .live
            .try_recv()
            .is_err_and(|e| e == tokio::sync::mpsc::error::TryRecvError::Disconnected));
        assert_eq!(s.open(), (0, 0));
    }
}
