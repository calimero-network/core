//! The size of the log entry a node writes for a run, for an embedder that runs apps without a
//! log (the SDK's test harness): the node refuses an entry over `calimero_log::MAX_ENTRY_BYTES`
//! and logs the run as a `HostDenied` trap with detail [`crate::ENTRY_TOO_LARGE`] instead,
//! whatever [`crate::MAX_RUN_BYTES`] let through, because the entry carries its keys, field
//! names and JSON values on top of what the run wrote.
//!
//! [`entry_bytes`] is the length of `calimero-node`'s `encode_entry` for the same run (its
//! format byte, then the command as CBOR: `{ "op": <name>, "args": <its fields> }`), field by
//! field (pinned there by `the_host_cores_entry_size_is_the_logs`). A CBOR map's length does
//! not depend on the order of its entries, so the fields are built in any order. It leaves out
//! what only a node knows: an xcall delivery's source fields, and the marks of files and started
//! compute runs (their keys and segment hashes are the node's).

use calimero_cbor::Value as Cbor;
use serde_json::{json, Value};

use crate::action::HttpExchange;
use crate::types::{Audience, Caller, Outcome, Status, TrapKind};

/// The cap a node puts on one log entry (`calimero_log::MAX_ENTRY_BYTES`).
pub const MAX_ENTRY_BYTES: usize = 1024 * 1024;

/// What a logged run's entry records besides its outcome.
#[derive(Clone, Copy, Debug)]
pub enum EntryOf<'a> {
    /// A call or an xcall delivery (`componentCall`): the method, its JSON args and caller.
    Call {
        method: &'a str,
        args: &'a [u8],
        caller: &'a Caller,
    },
    /// A timer tick (`componentTick`).
    Tick {
        timer: &'a str,
        scheduled_ms: u64,
        previous_ms: Option<u64>,
    },
    /// `init` (`componentInit`): the bundle's hex hash.
    Init { bundle: &'a str },
}

/// The ids and times every run's entry carries.
#[derive(Clone, Copy, Debug)]
pub struct EntryIds {
    pub ts_ms: u64,
    pub base_index: u64,
    pub id_term: u64,
    pub id_seq: u64,
}

/// Bytes of the log entry a node writes for a run of `of` that ended in `out`.
#[must_use]
pub fn entry_bytes(of: EntryOf<'_>, ids: EntryIds, out: &Outcome) -> usize {
    let mut entry: Vec<(Cbor, Cbor)> = Vec::new();
    let mut put = |k: &str, v: Cbor| entry.push((Cbor::Text(k.to_owned()), v));
    let op = match of {
        EntryOf::Call {
            method,
            args,
            caller,
        } => {
            put("method", text(method));
            put(
                "args",
                cbor(&serde_json::from_slice(args).unwrap_or(Value::Null)),
            );
            put("caller", cbor(&caller_json(caller)));
            put("idempotencyKey", Cbor::Null);
            put("consent", Cbor::Null);
            "componentCall"
        }
        EntryOf::Tick {
            timer,
            scheduled_ms,
            previous_ms,
        } => {
            put("timer", text(timer));
            put("scheduledMs", int(scheduled_ms));
            put("previousMs", previous_ms.map_or(Cbor::Null, int));
            "componentTick"
        }
        EntryOf::Init { bundle } => {
            // `componentInit`'s fields are not renamed: snake case.
            put("bundle", text(bundle));
            put("compute_bundle", Cbor::Null);
            put("ts_ms", int(ids.ts_ms));
            put("base_index", int(ids.base_index));
            put("id_term", int(ids.id_term));
            put("id_seq", int(ids.id_seq));
            put("outcome", outcome_cbor(out));
            return encoded_len("componentInit", entry);
        }
    };
    put("tsMs", int(ids.ts_ms));
    put("baseIndex", int(ids.base_index));
    put("idTerm", int(ids.id_term));
    put("idSeq", int(ids.id_seq));
    put("outcome", outcome_cbor(out));
    encoded_len(op, entry)
}

/// The length of an entry: its format byte, then `{ "op": op, "args": fields }`.
fn encoded_len(op: &str, fields: Vec<(Cbor, Cbor)>) -> usize {
    let entry = Cbor::Map(vec![
        (text("op"), text(op)),
        (text("args"), Cbor::Map(fields)),
    ]);
    calimero_cbor::to_vec_in_order(&entry).map_or(usize::MAX, |v| 1 + v.len())
}

fn text(s: &str) -> Cbor {
    Cbor::Text(s.to_owned())
}

fn int(n: impl Into<i128>) -> Cbor {
    Cbor::Integer(n.into())
}

/// A JSON value as CBOR writes it: numbers as integers where they are, objects as maps.
fn cbor(v: &Value) -> Cbor {
    match v {
        Value::Null => Cbor::Null,
        Value::Bool(b) => Cbor::Bool(*b),
        Value::Number(n) => match (n.as_u64(), n.as_i64()) {
            (Some(u), _) => int(u),
            (_, Some(i)) => int(i),
            _ => Cbor::Float(n.as_f64().unwrap_or_default()),
        },
        Value::String(s) => Cbor::Text(s.clone()),
        Value::Array(items) => Cbor::Array(items.iter().map(cbor).collect()),
        Value::Object(o) => Cbor::Map(o.iter().map(|(k, v)| (text(k), cbor(v))).collect()),
    }
}

/// A list of `(name, value)` pairs, as `Vec<(String, String)>` encodes: arrays of two.
fn pairs(p: &[(String, String)]) -> Cbor {
    Cbor::Array(
        p.iter()
            .map(|(a, b)| Cbor::Array(vec![text(a), text(b)]))
            .collect(),
    )
}

fn caller_json(caller: &Caller) -> Value {
    match caller {
        Caller::Account(account) => json!({ "kind": "account", "account": account }),
        Caller::ApiKey { key_id, account } => {
            json!({ "kind": "apiKey", "key": key_id, "account": account })
        }
        Caller::Public => json!({ "kind": "public" }),
        Caller::System => json!({ "kind": "system" }),
        Caller::App(app) => json!({ "kind": "app", "app": app }),
        Caller::Visitor { link, key } => json!({ "kind": "visitor", "link": link, "key": key }),
    }
}

fn audience_json(audience: &Audience) -> Value {
    match audience {
        Audience::All => json!({ "kind": "all" }),
        Audience::Caller => json!({ "kind": "caller" }),
        Audience::Accounts(accounts) => json!({ "kind": "accounts", "accounts": accounts }),
        Audience::Team(team) => json!({ "kind": "team", "team": team }),
        Audience::OrgMembers(org) => json!({ "kind": "orgMembers", "org": org }),
        Audience::OrgAdmins(org) => json!({ "kind": "orgAdmins", "org": org }),
        Audience::Visitors(keys) => json!({ "kind": "visitors", "keys": keys }),
    }
}

fn trap_name(kind: TrapKind) -> &'static str {
    match kind {
        TrapKind::OutOfFuel => "OutOfFuel",
        TrapKind::Timeout => "Timeout",
        TrapKind::Cancelled => "Cancelled",
        TrapKind::Unavailable => "Unavailable",
        TrapKind::OutOfMemory => "OutOfMemory",
        TrapKind::StackOverflow => "StackOverflow",
        TrapKind::Fault => "Fault",
        TrapKind::HostDenied => "HostDenied",
    }
}

/// JSON of `bytes`, `null` when empty (the node's `args` of an xcall or action without any).
fn json_or_null(bytes: &[u8]) -> Value {
    if bytes.is_empty() {
        return Value::Null;
    }
    serde_json::from_slice(bytes).unwrap_or(Value::Null)
}

fn http_cbor(x: &HttpExchange) -> Cbor {
    let mut record = vec![
        (text("method"), text(&x.request.method)),
        (text("url"), text(&x.request.url)),
        (text("headers"), pairs(&x.request.headers)),
        (text("body"), Cbor::Bytes(x.request.body.clone())),
        (text("bodyLen"), int(x.request_body_len as u64)),
    ];
    let (headers, body) = match &x.response {
        Ok(r) => {
            record.push((text("status"), int(r.status)));
            (pairs(&r.headers), r.body.clone())
        }
        Err(e) => {
            record.push((text("error"), text(e)));
            (Cbor::Array(Vec::new()), Vec::new())
        }
    };
    record.push((text("responseHeaders"), headers));
    record.push((text("responseBody"), Cbor::Bytes(body)));
    record.push((text("responseBodyLen"), int(x.response_body_len as u64)));
    Cbor::Map(record)
}

fn outcome_cbor(out: &Outcome) -> Cbor {
    let (status, error) = match &out.status {
        Status::Ok => ("ok", Value::Null),
        Status::AppError { code, message } => (
            "appError",
            json!({
                "code": code,
                "fields": serde_json::from_str::<Value>(message)
                    .unwrap_or_else(|_| Value::String(message.clone())),
            }),
        ),
        Status::Trap { kind, detail } => (
            "trap",
            json!({ "kind": trap_name(*kind), "detail": detail }),
        ),
    };
    let ok = out.status == Status::Ok;
    let mut o = vec![
        (text("status"), text(status)),
        (
            text("result"),
            if ok {
                cbor(&json_or_null(&out.result))
            } else {
                Cbor::Null
            },
        ),
        (text("error"), cbor(&error)),
    ];
    let diff: Vec<Cbor> = if ok {
        out.diff
            .iter()
            .map(|w| {
                Cbor::Map(vec![
                    (text("key"), Cbor::Bytes(w.key.clone())),
                    (
                        text("value"),
                        w.value.clone().map_or(Cbor::Null, Cbor::Bytes),
                    ),
                ])
            })
            .collect()
    } else {
        Vec::new()
    };
    let bytes_written: u64 = if ok {
        out.diff
            .iter()
            .map(|w| (w.key.len() + w.value.as_ref().map_or(0, Vec::len)) as u64)
            .sum()
    } else {
        0
    };
    o.push((text("diff"), Cbor::Array(diff)));
    let events: Vec<Cbor> = if ok {
        out.events
            .iter()
            .map(|e| {
                Cbor::Map(vec![
                    (text("kind"), text(&e.name)),
                    (text("data"), cbor(&json_or_null(&e.data))),
                    (text("audience"), cbor(&audience_json(&e.audience))),
                ])
            })
            .collect()
    } else {
        Vec::new()
    };
    let n_events = events.len();
    o.push((text("events"), Cbor::Array(events)));
    if ok && !out.xcalls.is_empty() {
        let xcalls = out
            .xcalls
            .iter()
            .map(|x| {
                cbor(&json!({ "app": x.app, "method": x.method, "args": json_or_null(&x.args) }))
            })
            .collect();
        o.push((text("xcalls"), Cbor::Array(xcalls)));
    }
    if ok && !out.actions.is_empty() {
        let actions = out
            .actions
            .iter()
            .map(|a| {
                cbor(&json!({ "id": a.id, "method": a.method, "args": json_or_null(&a.args) }))
            })
            .collect();
        o.push((text("actions"), Cbor::Array(actions)));
    }
    if !out.http.is_empty() {
        o.push((
            text("http"),
            Cbor::Array(out.http.iter().map(http_cbor).collect()),
        ));
    }
    o.push((
        text("usage"),
        cbor(&json!({
            "fuel": out.usage.fuel,
            "wallMs": u64::try_from(out.usage.cpu.as_millis()).unwrap_or(u64::MAX),
            "writes": out.usage.writes,
            "bytesWritten": bytes_written,
            "events": n_events,
        })),
    ));
    Cbor::Map(o)
}
