//! A view answered as a stream of byte parts (`bytes.answer-stream`), as the chunked body of
//! the record, the bytes and their SHA-256 ([Byte streams of views](https://calimero-network.github.io/core/protocol/blobs/#byte-streams-of-views)).

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::http::{header, HeaderValue};
use axum::response::{IntoResponse, Response};
use calimero_sealed::file::{StreamPiece, StreamRecord, STREAM_CONTENT_TYPE};
use futures_util::{stream, StreamExt};
use ring::digest::{Context, SHA256};
use tokio::sync::{mpsc, oneshot};
use tokio_stream::wrappers::ReceiverStream;
use tracing::{debug, warn};

use super::app_export::Holder;
use super::bytes_egress::EgressWatch;
use super::files::sealed_file;
use super::{grants_admit, may_handle_files, parse_blob_id, Principal, Reach};
use crate::component::blobs::FileSeal;
use crate::error::ApiError;
use crate::event_streams::{EventStreams, Full, Shares, StreamSlot};
use crate::node::{require_caught_up, Node, FORWARD_TIMEOUT};
use crate::system::{ByteCaps, Quotas};
use crate::types::{AppRecord, Caller};

const SEND_IDLE: Duration = Duration::from_secs(30); // a reader that takes nothing this long is dropped
const SUB_CHUNK: usize = 256 << 10; // the most bytes one chunk of a stream carries
const DEADLINE_FLOOR: Duration = Duration::from_secs(60); // a stream's time before its size counts
const MIN_RATE: u64 = 64 << 10; // bytes a second a stream's deadline allows for
const DEADLINE_CAP: Duration = Duration::from_secs(6 * 3600); // no stream holds its slot longer
const LOAD_SLACK: u64 = 64 << 20; // what an answer may load beyond the bytes it sends
const RECORD_READS: usize = 16; // file records asked of the leader at once
const LOAD_BUDGET_MIB: u64 = 4096; // MiB an app's streams may load a minute beyond what they send
const MIB: u64 = 1 << 20; // the unit loads are charged in

/// A part of the answer as the view named it: a file's id and its byte range, if any.
pub(crate) type Part = (String, Option<(u64, u64)>);

/// The pieces of one part, or `500` for a range or a record that does not fit its file.
pub(crate) fn pieces_of(
    size: u64,
    segments: &[String],
    range: Option<(u64, u64)>,
) -> Result<Vec<StreamPiece>, ApiError> {
    calimero_sealed::file::pieces_of(size, segments, range)
        .map_err(|e| ApiError::internal(&e.to_string()))
}

/// A file as its leader holds it: its size and its record.
type Record = (u64, FileSeal);

/// The size and record of `app`'s file `id` as its leader holds it, else 404.
async fn record_of(node: &Node, app: &AppRecord, id: &str) -> Result<Record, ApiError> {
    let raw = parse_blob_id(id)?;
    sealed_file(node, app, &raw, |seal| {
        !seal.log && seal.leaves() && !(seal.scope.is_some() && node.scope_lost(&app.app_id, seal))
    })
    .await
}

/// The bytes `pieces` load beyond the `size` sent, or `422` past the slack. A segment loads again
/// whenever it differs from the previous piece's: the sender keeps only the last one.
fn excess_loads(pieces: &[StreamPiece], size: u64) -> Result<u64, ApiError> {
    let mut previous = None;
    let loaded: u64 = (pieces.iter())
        .filter(|p| previous.replace(&p.segment) != Some(&p.segment))
        .map(|p| p.segment_len)
        .sum();
    let excess = loaded.saturating_sub(size);
    if excess > LOAD_SLACK {
        return Err(ApiError::new(
            422,
            "STREAM_TOO_SPARSE",
            "the stream would load far more bytes than it sends: name larger ranges",
        ));
    }
    Ok(excess)
}

/// `429` when `app`'s streams have loaded their budget of bytes beyond what they send this
/// minute; loads that are sent are free, so dense downloads never count.
fn charge_loads(node: &Node, app: &str, excess: u64) -> Result<(), ApiError> {
    let budget = tuned!(node, VIEW_STREAM_LOAD_BUDGET, LOAD_BUDGET_MIB);
    let cost = excess.div_ceil(MIB) as f64;
    if cost > 0.0
        && !(node.api_limits.exports()).take_many(
            &format!("stream-loads:{app}"),
            budget as f64,
            cost,
        )
    {
        return Err(ApiError::new(
            429,
            "RATE_LIMITED",
            "this app's streams have loaded too much beyond what they send; try again later",
        ));
    }
    Ok(())
}

/// Whether a test made every file of the node's streams run-scoped.
fn scope_forced(node: &Node) -> bool {
    #[cfg(feature = "testing")]
    return crate::testing::VIEW_STREAM_SCOPE
        .get(&node.config.data_dir)
        .is_some();
    #[cfg(not(feature = "testing"))]
    return {
        let _ = node;
        false
    };
}

/// Whether `seal`'s run scope is gone for `app` on this node.
fn scope_gone(node: &Node, app: &str, seal: &FileSeal) -> bool {
    #[cfg(feature = "testing")]
    if let Some(lost) = crate::testing::VIEW_STREAM_SCOPE.update(&node.config.data_dir, |left| {
        let lost = *left == 0;
        *left = left.saturating_sub(1);
        lost
    }) {
        return lost;
    }
    node.scope_lost(app, seal)
}

/// The segments of the run-scoped files a stream reads, with the record that names the scope.
type Scoped = HashMap<String, Arc<FileSeal>>;

/// What the stream sends, in order: every part's pieces, and the run-scoped files among them.
/// Refused before any byte if a ref is not one the app holds or the answer loads too much.
async fn plan(
    node: &Node,
    app: &AppRecord,
    parts: &[Part],
) -> Result<(StreamRecord, Scoped, Option<String>, Vec<String>), ApiError> {
    let ids: Vec<String> = parts
        .iter()
        .map(|(id, _)| id.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let results: Vec<_> = stream::iter(ids.clone())
        .map(|id| async move { record_of(node, app, &id).await })
        .buffered(RECORD_READS)
        .collect()
        .await;
    let records: HashMap<&String, Record> = ids
        .iter()
        .zip(results)
        .map(|(id, record)| Ok((id, record?)))
        .collect::<Result<_, ApiError>>()?;
    let mut pieces = Vec::new();
    for (id, range) in parts {
        let (size, seal) = &records[id];
        pieces.extend(pieces_of(*size, &seal.segments, *range)?);
    }
    let size = pieces.iter().map(|p| p.len).sum();
    charge_loads(node, &app.app_id, excess_loads(&pieces, size)?)?;
    let mut scoped = Scoped::new();
    let forced = scope_forced(node);
    for (_, seal) in (records.values()).filter(|(_, s)| forced || s.scope.is_some()) {
        let shared = Arc::new(seal.clone());
        scoped.extend(
            seal.segments
                .iter()
                .map(|h| (h.clone(), Arc::clone(&shared))),
        );
    }
    let content_type = parts
        .first()
        .and_then(|(id, _)| records[id].1.content_type.clone());
    let sources: BTreeSet<String> = (records.values())
        .flat_map(|(_, seal)| seal.sources.iter().cloned())
        .collect();
    Ok((
        StreamRecord {
            size,
            pieces,
            manifest: None,
        },
        scoped,
        content_type,
        sources.into_iter().collect(),
    ))
}

/// The shares of streams `caps` allow.
fn shares_of(caps: &ByteCaps) -> Shares {
    (
        caps.view_streams_per_node as usize,
        caps.view_streams_per_account as usize,
        caps.view_streams_per_app as usize,
        caps.anonymous_view_streams_per_app as usize,
        caps.anonymous_view_streams_per_node as usize,
    )
}

/// The streams a node serves; each is admitted under the cluster's current shares ([`slot`]).
pub(crate) fn streams() -> EventStreams {
    EventStreams::with_shares(shares_of(&Quotas::default().byte_caps()))
}

/// What a stream still has to send; the slot frees when it drops, whether the stream ended, the
/// client left or its reader stalled.
struct Sending {
    node: Arc<Node>,
    app: String,
    peers: Vec<String>,
    scoped: Scoped,
    head: Option<Vec<u8>>,
    pieces: VecDeque<StreamPiece>,
    rest: Bytes,
    hasher: Context,
    done: bool,
    /// Only the bytes, with no record and no trailer: a public view's answer.
    raw: bool,
    last: Option<(String, Bytes)>,
    /// A stream asked about again as it goes: an outside caller's, and any whose bytes were received
    /// from other apps: its check that egress is still open.
    egress: Option<EgressWatch>,
    /// A member's export: whose right to it is asked about again as it goes.
    holder: Option<Holder>,
    /// A directory holding segments the store lacks (a whole-app export's state).
    local: Option<PathBuf>,
    _slot: StreamSlot,
    _hold: Option<Box<dyn Send>>,
}

impl Sending {
    fn new(
        node: &Arc<Node>,
        app: &AppRecord,
        slot: StreamSlot,
        head: Option<Vec<u8>>,
        pieces: Vec<StreamPiece>,
    ) -> Self {
        Self {
            node: Arc::clone(node),
            app: app.app_id.clone(),
            peers: node.other_replicas(app),
            scoped: Scoped::new(),
            head,
            pieces: pieces.into(),
            rest: Bytes::new(),
            hasher: Context::new(&SHA256),
            done: false,
            raw: false,
            last: None,
            egress: None,
            holder: None,
            local: None,
            _slot: slot,
            _hold: None,
        }
    }
}

/// The next chunk: the record, each piece in sub-chunks, the trailer. A segment that cannot be
/// had ends the body in an error, so a cut stream never looks whole.
async fn next(mut s: Sending) -> Option<(Result<Bytes, io::Error>, Sending)> {
    if s.done {
        return None;
    }
    if let Some(head) = s.head.take() {
        return Some((Ok(head.into()), s));
    }
    if s.rest.is_empty() {
        let Some(piece) = s.pieces.pop_front() else {
            s.done = true;
            if s.raw {
                return None;
            }
            let trailer = Bytes::copy_from_slice(s.hasher.clone().finish().as_ref());
            return Some((Ok(trailer), s));
        };
        let from = usize::try_from(piece.offset).unwrap_or(usize::MAX);
        let to = from.saturating_add(usize::try_from(piece.len).unwrap_or(usize::MAX));
        match segment(&mut s, &piece).await {
            Ok(bytes) => s.rest = bytes.slice(from..to),
            Err(why) => {
                warn!(segment = %piece.segment, "a segment could not be read; the stream ends cut short");
                debug!(segment = %piece.segment, "{why}");
                s.done = true;
                return Some((Err(io::Error::other(why)), s));
            }
        }
    }
    if let Some(watch) = s.egress.as_mut() {
        if let Err(why) = watch.keep(&s.node).await {
            s.done = true;
            return Some((Err(io::Error::other(why)), s));
        }
    }
    if let Some(holder) = s.holder.as_mut() {
        let in_flight = s.last.as_ref().map(|(hash, _)| hash.as_str());
        if !holder.keeps(&s.node, in_flight).await {
            s.done = true;
            return Some((Err(io::Error::other("the right to export was lost")), s));
        }
    }
    let chunk = s.rest.split_to(SUB_CHUNK.min(s.rest.len()));
    s.hasher.update(&chunk);
    Some((Ok(chunk), s))
}

/// Whether `segment` belongs to a run-scoped file whose scope `lost` says is gone.
fn scope_cut(scoped: &Scoped, segment: &str, lost: impl Fn(&FileSeal) -> bool) -> bool {
    scoped.get(segment).is_some_and(|seal| lost(seal.as_ref()))
}

/// The segment `piece` names: the one the last piece loaded, else read, checked and kept. A scoped
/// file's scope is judged for every piece, a cached segment's too.
async fn segment(s: &mut Sending, piece: &StreamPiece) -> Result<Bytes, &'static str> {
    if scope_cut(&s.scoped, &piece.segment, |seal| {
        scope_gone(&s.node, &s.app, seal)
    }) {
        return Err("the run scope of a file of the stream is gone");
    }
    if let Some((hash, bytes)) = &s.last {
        if *hash == piece.segment {
            return Ok(bytes.clone());
        }
    }
    if let Some(dir) = &s.local {
        if let Ok(bytes) = tokio::fs::read(dir.join(&piece.segment)).await {
            if bytes.len() as u64 != piece.segment_len {
                return Err("a segment is not the length its file lists");
            }
            let bytes = Bytes::from(bytes);
            s.last = Some((piece.segment.clone(), bytes.clone()));
            return Ok(bytes);
        }
    }
    let loading = s.node.segment_from(&piece.segment, &s.peers);
    let bytes = match tokio::time::timeout(FORWARD_TIMEOUT, loading).await {
        Ok(Ok(bytes)) if bytes.len() as u64 == piece.segment_len => Bytes::from(bytes),
        Ok(Ok(_)) => return Err("a segment is not the length its file lists"),
        _ => return Err("a segment of the stream could not be had"),
    };
    s.last = Some((piece.segment.clone(), bytes.clone()));
    Ok(bytes)
}

/// Sends chunks as the reader takes them; stops when it leaves, idles past `idle` or the whole
/// outlasts `deadline`. `whole` fires only once the trailer went out.
async fn feed(
    mut s: Sending,
    tx: mpsc::Sender<Result<Bytes, io::Error>>,
    (idle, deadline): (Duration, Duration),
    whole: oneshot::Sender<()>,
) {
    let sending = async {
        while let Some((chunk, rest)) = next(s).await {
            s = rest;
            let failed = chunk.is_err();
            if !matches!(tokio::time::timeout(idle, tx.send(chunk)).await, Ok(Ok(()))) || failed {
                return false;
            }
        }
        true
    };
    if let Ok(true) = tokio::time::timeout(deadline, sending).await {
        let _sent = whole.send(());
    }
}

/// How long a reader may take nothing, and how long a stream of `size` bytes may last.
fn time_limits(node: &Node, size: u64) -> (Duration, Duration) {
    tuned!(node, VIEW_STREAM_LIMITS, (SEND_IDLE, deadline_for(size)))
}

/// How long a stream of `size` bytes may hold its slot.
fn deadline_for(size: u64) -> Duration {
    (DEADLINE_FLOOR + Duration::from_secs(size / MIN_RATE)).min(DEADLINE_CAP)
}

/// The exports a node serves, held to one account's share only: no other app's or account's
/// streams keep an organization from taking its data out.
pub(crate) fn export_streams() -> EventStreams {
    let account = shares_of(&Quotas::default().byte_caps()).1;
    EventStreams::with_limits(usize::MAX, account, usize::MAX, 0, 0)
}

/// A slot for one stream of `account` on `app` under the cluster's current caps, or the share it
/// would go past.
pub(crate) fn slot(node: &Node, account: Option<&str>, app: &str) -> Result<StreamSlot, ApiError> {
    let shares = shares_of(&node.sys(|s| s.fleet.quotas.byte_caps()));
    slot_of(&node.view_streams, shares, account, app)
}

/// A slot for one export by `account` (`whole`: of the whole app, which may use the node's last
/// slots), or `429` past its share or the cluster's current cap.
pub(super) fn export_slot(
    node: &Node,
    account: &str,
    app: &str,
    whole: bool,
) -> Result<StreamSlot, ApiError> {
    let caps = node.sys(|s| s.fleet.quotas.byte_caps());
    let cap = if whole {
        caps.export_streams_per_node
    } else {
        caps.ref_export_streams_per_node
    };
    let (_, per_account, ..) = node.export_streams.shares();
    let shares = (cap as usize, per_account, usize::MAX, 0, 0);
    (node.export_streams.take_within(shares, Some(account), app)).map_err(|full| match full {
        Full::Node => ApiError::at_cap(
            "RATE_LIMITED",
            "this node is streaming as many exports as it may; try again shortly",
        ),
        other => refusal(other),
    })
}

fn slot_of(
    streams: &Arc<EventStreams>,
    shares: Shares,
    account: Option<&str>,
    app: &str,
) -> Result<StreamSlot, ApiError> {
    streams.take_within(shares, account, app).map_err(refusal)
}

/// The refusal of a stream that would go past `full`'s share.
fn refusal(full: Full) -> ApiError {
    match full {
        Full::Node => ApiError::busy("this node serves as many streams as it can; try again"),
        Full::Account => ApiError::at_cap(
            "RATE_LIMITED",
            "this caller has reached its share of streams on this node; close one or try later",
        ),
        Full::App => ApiError::at_cap(
            "RATE_LIMITED",
            "this app has reached its share of streams on this node; try another node or later",
        ),
    }
}

/// The files `parts` name, each once, as hex.
fn refs_of(parts: &[Part]) -> Result<Vec<String>, ApiError> {
    let mut refs = Vec::new();
    for (id, _) in parts {
        let hex = hex::encode(parse_blob_id(id)?);
        if !refs.contains(&hex) {
            refs.push(hex);
        }
    }
    Ok(refs)
}

/// The streamed answer for the signed-in `p`, inside the app when the organization or the
/// instance's grants (a site grant, for a session opened on its site) admit it. On an app page
/// even the owner and members need the origins of the bytes open.
pub(super) async fn serve_session(
    node: &Arc<Node>,
    app: &AppRecord,
    p: &Principal,
    parts: &[Part],
) -> Result<Response, ApiError> {
    answer(node, app, &p.caller, parts, false, &p.reach()).await
}

/// The streamed answer for `parts` of `app` to `caller`, who is on no page of the app.
pub(crate) async fn serve(
    node: &Arc<Node>,
    app: &AppRecord,
    caller: &Caller,
    parts: &[Part],
    raw: bool,
) -> Result<Response, ApiError> {
    answer(node, app, caller, parts, raw, &Reach::default()).await
}

/// The streamed answer for `parts` of `app` to `caller`: refused before any byte unless an outside
/// caller has open, logged egress, and an inside one has the apps its bytes were received from open
/// ([Bytes egress](https://calimero-network.github.io/core/protocol/blobs/#bytes-egress)).
/// With `raw`, only the bytes, as the first file's content type and length.
async fn answer(
    node: &Arc<Node>,
    app: &AppRecord,
    caller: &Caller,
    parts: &[Part],
    raw: bool,
    via: &Reach,
) -> Result<Response, ApiError> {
    let slot = slot(node, caller.account(), &app.app_id)?;
    node.caught_up_in_org(app).await?;
    let member = may_handle_files(node, app, caller.account());
    let inside = member || grants_admit(node, app, caller.account(), via.site.as_ref());
    if !inside && !node.declares_bytes_egress(&app.app_id, &app.bundle) {
        return Err(ApiError::not_found("no such stream"));
    }
    let (record, scoped, content_type, sources) = plan(node, app, parts).await?;
    let origins_free = member && !via.page;
    let egress = !inside || (!origins_free && !sources.is_empty());
    if egress {
        let refs = (refs_of(parts)?, sources.as_slice());
        node.egress_stream(app, caller, refs, record.size, inside)
            .await?;
    }
    let limits = time_limits(node, record.size);
    let head = if raw {
        None
    } else {
        Some(
            record
                .head()
                .map_err(|e| ApiError::internal(&e.to_string()))?,
        )
    };
    let size = record.size;
    let mut sending = Sending::new(node, app, slot, head, record.pieces);
    sending.scoped = scoped;
    sending.raw = raw;
    sending.egress = egress.then(|| EgressWatch::new(app.clone(), sources, inside));
    let body = launch(sending, limits);
    if !raw {
        return Ok(([(header::CONTENT_TYPE, STREAM_CONTENT_TYPE)], body).into_response());
    }
    Ok(raw_response(content_type.as_deref(), size, body))
}

fn launch(sending: Sending, limits: (Duration, Duration)) -> Body {
    let (tx, rx) = mpsc::channel(1);
    let (whole, ended_whole) = oneshot::channel();
    let _feeder = tokio::spawn(feed(sending, tx, limits, whole));
    let cut = stream::once(async move {
        ended_whole
            .await
            .err()
            .map(|_| Err(io::Error::other("the stream was cut")))
    })
    .filter_map(std::future::ready);
    Body::from_stream(ReceiverStream::new(rx).chain(cut))
}

/// An export's stream: `record` (a whole-app export's manifest first), the segments `local` holds
/// for the state and the store's for the files. `holder`'s right is asked about again as it
/// goes; `hold` is dropped when the stream ends.
pub(super) fn serve_export(
    node: &Arc<Node>,
    app: &AppRecord,
    slot: StreamSlot,
    record: StreamRecord,
    local: Option<PathBuf>,
    holder: Holder,
    hold: Box<dyn Send>,
) -> Result<Response, ApiError> {
    let head = record
        .head()
        .map_err(|e| ApiError::internal(&e.to_string()))?;
    let limits = time_limits(node, record.size);
    let mut sending = Sending::new(node, app, slot, Some(head), record.pieces);
    sending.local = local;
    sending.holder = Some(holder);
    sending._hold = Some(hold);
    let body = launch(sending, limits);
    Ok(([(header::CONTENT_TYPE, STREAM_CONTENT_TYPE)], body).into_response())
}

/// A public stream's answer: the first file's content type and the length of the bytes.
fn raw_response(content_type: Option<&str>, size: u64, body: Body) -> Response {
    let content_type = content_type
        .and_then(|t| HeaderValue::from_str(t).ok())
        .unwrap_or_else(|| HeaderValue::from_static("application/octet-stream"));
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CONTENT_LENGTH, HeaderValue::from(size)),
        ],
        body,
    )
        .into_response()
}

/// The headers [`serve`] with `raw` would send for `parts`, from their plan alone: no slot, no
/// egress row and no segment is read, so a `HEAD` costs the log nothing.
pub(crate) async fn head(
    node: &Arc<Node>,
    app: &AppRecord,
    parts: &[Part],
) -> Result<Response, ApiError> {
    require_caught_up(node.org_fresh(&app.org).await)?;
    let (record, _, content_type, sources) = plan(node, app, parts).await?;
    if !node.sources_open(&sources).await? {
        return Err(ApiError::not_found("no such stream"));
    }
    Ok(raw_response(
        content_type.as_deref(),
        record.size,
        Body::empty(),
    ))
}

#[cfg(test)]
mod tests;
