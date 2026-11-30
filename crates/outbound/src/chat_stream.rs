//! A chat completion streamed as server-sent events (OpenAI's `stream: true`, as NEAR AI
//! Cloud answers it), read as it arrives into the completion a whole answer would be.
//!
//! The upstream frames each chunk as `data: {json}` and ends with `data: [DONE]`; a
//! `chat.completion.chunk` carries `choices[0].delta` (`content`, `tool_calls` by `index`),
//! `finish_reason`, and, asked with `stream_options.include_usage`, a last chunk with
//! `choices: []` and `usage`. An error after the stream began is a `data: {"error": ..}`.
//! Content is redacted as it arrives ([`StreamRedactor`]), so a secret split across
//! deltas is caught; the assembled body is redacted whole again with every other answer.

use std::collections::BTreeMap;
use std::fmt;

use eyre::Result as EyreResult;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use calimero_primitives::outbound::MAX_RESPONSE_BODY;

use crate::redact::{Redactor, StreamRedactor};
use crate::{DeltaSink, ResponseSink, ResponseTooLarge};

/// The most bytes one event may take: a chunk is a few hundred.
pub const MAX_STREAM_EVENT: usize = 64 * 1024;

/// The data that ends the stream.
const DONE: &str = "[DONE]";

/// A stream the node cannot read as a chat completion. Its words name the node's check,
/// never the stream's bytes.
#[derive(Debug)]
pub(crate) struct BadStream(&'static str);

impl fmt::Display for BadStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for BadStream {}

/// One streamed chat completion, read piece by piece.
pub(crate) struct ChatStream<'r> {
    line: Vec<u8>,
    data: Vec<u8>,
    redact: StreamRedactor<'r>,
    /// Reasoning is redacted apart from content and never answered.
    reasoning: StreamRedactor<'r>,
    sink: Option<&'r dyn DeltaSink>,
    content: String,
    id: Option<String>,
    model: Option<String>,
    finish_reason: Option<String>,
    tool_calls: BTreeMap<u32, ToolCall>,
    usage: Option<Value>,
    error: Option<Value>,
    done: bool,
}

#[derive(Default)]
struct ToolCall {
    id: Option<String>,
    kind: Option<String>,
    name: String,
    arguments: String,
}

#[derive(Deserialize)]
struct Chunk {
    id: Option<String>,
    model: Option<String>,
    #[serde(default)]
    choices: Vec<ChunkChoice>,
    usage: Option<Value>,
    error: Option<Value>,
}

#[derive(Deserialize)]
struct ChunkChoice {
    #[serde(default)]
    index: u32,
    #[serde(default)]
    delta: Delta,
    finish_reason: Option<String>,
}

#[derive(Default, Deserialize)]
struct Delta {
    content: Option<String>,
    reasoning_content: Option<String>,
    tool_calls: Option<Vec<ToolCallDelta>>,
}

#[derive(Deserialize)]
struct ToolCallDelta {
    index: u32,
    id: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    function: Option<FunctionDelta>,
}

#[derive(Deserialize)]
struct FunctionDelta {
    name: Option<String>,
    arguments: Option<String>,
}

impl<'r> ChatStream<'r> {
    pub(crate) fn new(redactor: &'r Redactor, sink: Option<&'r dyn DeltaSink>) -> Self {
        Self {
            line: Vec::new(),
            data: Vec::new(),
            redact: redactor.stream(),
            reasoning: redactor.stream(),
            sink,
            content: String::new(),
            id: None,
            model: None,
            finish_reason: None,
            tool_calls: BTreeMap::new(),
            usage: None,
            error: None,
            done: false,
        }
    }

    /// Reads the next bytes of the stream; returns the redacted content they release.
    ///
    /// # Errors
    /// An event over [`MAX_STREAM_EVENT`], or one that is no chat completion chunk.
    pub(crate) fn push(&mut self, bytes: &[u8]) -> EyreResult<String> {
        let mut released = String::new();
        for &byte in bytes {
            if byte != b'\n' {
                if self.line.len() + self.data.len() >= MAX_STREAM_EVENT {
                    return Err(BadStream("an event is longer than the node reads").into());
                }
                self.line.push(byte);
                continue;
            }
            // shortcut: a line ends at LF or CRLF only, not a lone CR; no chat API sends one.
            if self.line.last() == Some(&b'\r') {
                let _cr = self.line.pop();
            }
            let line = std::mem::take(&mut self.line);
            if line.is_empty() {
                released.push_str(&self.dispatch()?);
            } else if let Some(value) = line.strip_prefix(b"data:") {
                self.data
                    .extend_from_slice(value.strip_prefix(b" ").unwrap_or(value));
                self.data.push(b'\n');
            }
            // Any other field (`event:`, `id:`, `retry:`) and a `:` comment mean nothing here.
        }
        Ok(released)
    }

    /// One event's data, read; its redacted content.
    fn dispatch(&mut self) -> EyreResult<String> {
        let mut data = std::mem::take(&mut self.data);
        if data.pop().is_none() || self.done || self.error.is_some() {
            return Ok(String::new());
        }
        if data == DONE.as_bytes() {
            self.done = true;
            self.flush_reasoning();
            let rest = self.redact.finish();
            self.released(&rest);
            return Ok(rest);
        }
        let chunk: Chunk = serde_json::from_slice(&data)
            .map_err(|_| BadStream("an event is not a chat completion chunk"))?;
        if let Some(error) = chunk.error {
            self.error = Some(error);
            return Ok(String::new());
        }
        self.id = self.id.take().or(chunk.id);
        self.model = self.model.take().or(chunk.model);
        if chunk.usage.as_ref().is_some_and(|u| !u.is_null()) {
            self.usage = chunk.usage;
        }
        // One answer is asked for: the first choice, as a whole answer is read.
        let Some(choice) = chunk.choices.into_iter().find(|c| c.index == 0) else {
            return Ok(String::new());
        };
        if choice.finish_reason.is_some() {
            self.finish_reason = choice.finish_reason;
        }
        for call in choice.delta.tool_calls.unwrap_or_default() {
            let into = self.tool_calls.entry(call.index).or_default();
            into.id = into.id.take().or(call.id);
            into.kind = into.kind.take().or(call.kind);
            if let Some(function) = call.function {
                into.name.push_str(&function.name.unwrap_or_default());
                into.arguments
                    .push_str(&function.arguments.unwrap_or_default());
            }
        }
        if let Some(reasoning) = choice.delta.reasoning_content {
            let released = self.reasoning.push(&reasoning);
            if let (Some(sink), false) = (self.sink, released.is_empty()) {
                sink.reasoning(&released);
            }
        }
        let released = match choice.delta.content {
            Some(content) if !content.is_empty() => {
                // Reasoning ends where content begins: its held tail goes out before the answer.
                self.flush_reasoning();
                self.redact.push(&content)
            }
            _ => String::new(),
        };
        self.released(&released);
        Ok(released)
    }

    fn flush_reasoning(&mut self) {
        let rest = self.reasoning.finish();
        if let (Some(sink), false) = (self.sink, rest.is_empty()) {
            sink.reasoning(&rest);
        }
    }

    /// Redacted content, kept for the answer and handed to the sink.
    fn released(&mut self, text: &str) {
        self.content.push_str(text);
        if let (Some(sink), false) = (self.sink, text.is_empty()) {
            sink.delta(text);
        }
    }

    /// The completion a whole answer would have been, and its status: 200, or, for an
    /// error the upstream sent mid-stream, the status it names and its `{"error": ..}`.
    ///
    /// # Errors
    /// The stream ended before `[DONE]`.
    pub(crate) fn finish(self) -> EyreResult<(u16, Vec<u8>)> {
        if let Some(error) = self.error {
            let status = match error.get("type").and_then(Value::as_str) {
                Some("rate_limit_exceeded") => 429,
                Some("invalid_request_error") => 400,
                _ => 502,
            };
            return Ok((status, json!({ "error": error }).to_string().into_bytes()));
        }
        if !self.done {
            return Err(BadStream("the stream ended before [DONE]").into());
        }
        let content = self.content;
        let mut message = Map::new();
        let _role = message.insert("role".into(), json!("assistant"));
        let _content = message.insert(
            "content".into(),
            if content.is_empty() {
                Value::Null
            } else {
                json!(content)
            },
        );
        if !self.tool_calls.is_empty() {
            let calls: Vec<Value> = self
                .tool_calls
                .into_values()
                .map(|c| {
                    json!({
                        "id": c.id,
                        "type": c.kind.unwrap_or_else(|| "function".into()),
                        "function": { "name": c.name, "arguments": c.arguments },
                    })
                })
                .collect();
            let _calls = message.insert("tool_calls".into(), json!(calls));
        }
        let mut completion = json!({
            "id": self.id,
            "object": "chat.completion",
            "model": self.model,
            "choices": [{ "index": 0, "message": message, "finish_reason": self.finish_reason }],
        });
        if let Some(usage) = self.usage {
            completion["usage"] = usage;
        }
        Ok((200, completion.to_string().into_bytes()))
    }
}

/// A streamed request's response, read as it arrives: a chat completion stream when the
/// upstream answered 2xx `text/event-stream`, else the body as it came (an error status).
pub(crate) struct Streamed<'r> {
    redactor: &'r Redactor,
    sink: Option<&'r dyn DeltaSink>,
    read: usize,
    answer: Answer<'r>,
}

enum Answer<'r> {
    Waiting,
    Whole(u16, Vec<u8>),
    Chat(Box<ChatStream<'r>>),
}

impl<'r> Streamed<'r> {
    pub(crate) fn new(redactor: &'r Redactor, sink: Option<&'r dyn DeltaSink>) -> Self {
        Self {
            redactor,
            sink,
            read: 0,
            answer: Answer::Waiting,
        }
    }

    /// The status and body the run gets, before the whole-body redaction.
    ///
    /// # Errors
    /// No response came, or the stream could not be read ([`ChatStream::finish`]).
    pub(crate) fn finish(self) -> EyreResult<(u16, Vec<u8>)> {
        match self.answer {
            Answer::Waiting => Err(BadStream("no response came").into()),
            Answer::Whole(status, body) => Ok((status, body)),
            Answer::Chat(chat) => chat.finish(),
        }
    }
}

impl ResponseSink for Streamed<'_> {
    fn head(&mut self, status: u16, event_stream: bool) -> EyreResult<()> {
        self.answer = if (200..300).contains(&status) && event_stream {
            Answer::Chat(Box::new(ChatStream::new(self.redactor, self.sink)))
        } else {
            Answer::Whole(status, Vec::new())
        };
        Ok(())
    }

    fn chunk(&mut self, bytes: &[u8]) -> EyreResult<()> {
        self.read += bytes.len();
        if self.read > MAX_RESPONSE_BODY {
            return Err(ResponseTooLarge(MAX_RESPONSE_BODY).into());
        }
        match &mut self.answer {
            Answer::Waiting => Err(BadStream("a body came before its status").into()),
            Answer::Whole(_, body) => {
                body.extend_from_slice(bytes);
                Ok(())
            }
            Answer::Chat(chat) => chat.push(bytes).map(drop),
        }
    }
}

/// A whole event stream with no secret to redact, read as the node reads one in pieces:
/// its completion and status. For tests and tools that hold a recorded stream.
///
/// # Errors
/// As `ChatStream::push` and `ChatStream::finish`.
pub fn chat_completion_from_stream(stream: &[u8]) -> EyreResult<(u16, Vec<u8>)> {
    let none = Redactor::new(&[])?;
    let mut chat = ChatStream::new(&none, None);
    let _content = chat.push(stream)?;
    chat.finish()
}

#[cfg(test)]
mod tests {
    use zeroize::Zeroizing;

    use super::*;

    /// A chunk as NEAR AI streams one: re-serialized, so `usage` is `null` until the last.
    fn chunk(delta: Value, finish_reason: Value) -> String {
        let chunk = json!({
            "id": "chatcmpl-1", "object": "chat.completion.chunk", "created": 1_764_200_000,
            "model": "qwen/qwen3.8-27b-fp8", "usage": null,
            "choices": [{ "index": 0, "delta": delta, "logprobs": null, "finish_reason": finish_reason }],
        });
        format!("data: {chunk}\n\n")
    }

    fn usage_chunk() -> String {
        let chunk = json!({
            "id": "chatcmpl-1", "object": "chat.completion.chunk", "choices": [],
            "usage": { "prompt_tokens": 12, "completion_tokens": 30, "total_tokens": 42 },
        });
        format!("data: {chunk}\n\n")
    }

    fn stream(deltas: &[&str]) -> String {
        let mut out = chunk(json!({ "role": "assistant", "content": "" }), Value::Null);
        out.push_str(&chunk(
            json!({ "reasoning_content": "Let me think." }),
            Value::Null,
        ));
        for delta in deltas {
            out.push_str(&chunk(json!({ "content": delta }), Value::Null));
        }
        out.push_str(&chunk(json!({}), json!("stop")));
        out + &usage_chunk() + "data: [DONE]\n\n"
    }

    fn redactor(secrets: &[&str]) -> Redactor {
        let secrets: Vec<_> = secrets
            .iter()
            .map(|s| Zeroizing::new((*s).to_owned()))
            .collect();
        Redactor::new(&secrets).expect("a redactor")
    }

    /// `bytes` read in pieces cut at `cuts`: what each released, then the answer.
    fn read(r: &Redactor, bytes: &[u8], cuts: &[usize]) -> EyreResult<(String, u16, Value)> {
        let mut chat = ChatStream::new(r, None);
        let mut released = String::new();
        let mut at = 0;
        for &cut in cuts.iter().chain([&bytes.len()]) {
            released.push_str(&chat.push(&bytes[at..cut])?);
            at = cut;
        }
        let (status, body) = chat.finish()?;
        Ok((released, status, serde_json::from_slice(&body)?))
    }

    #[test]
    fn a_streamed_answer_reads_as_the_whole_completion_at_every_cut() {
        let bytes = stream(&["Hel", "lo, ", "wörld"]).into_bytes();
        let expected = json!({
            "id": "chatcmpl-1", "object": "chat.completion", "model": "qwen/qwen3.8-27b-fp8",
            "choices": [{
                "index": 0,
                "message": { "role": "assistant", "content": "Hello, wörld" },
                "finish_reason": "stop",
            }],
            "usage": { "prompt_tokens": 12, "completion_tokens": 30, "total_tokens": 42 },
        });
        let none = redactor(&[]);
        for cut in 0..=bytes.len() {
            let (released, status, body) = read(&none, &bytes, &[cut]).expect("read");
            assert_eq!((released.as_str(), status), ("Hello, wörld", 200));
            assert_eq!(body, expected, "cut at {cut}");
        }
        let crlf = String::from_utf8(bytes).unwrap().replace('\n', "\r\n");
        let (_, _, body) = read(&none, crlf.as_bytes(), &[]).expect("CRLF lines");
        assert_eq!(body, expected);
    }

    #[test]
    fn a_secret_split_across_deltas_is_redacted_in_what_is_released_and_answered() {
        let secret = "sk-near-0123456789";
        let r = redactor(&[secret]);
        for split in 1..secret.len() {
            let (a, b) = secret.split_at(split);
            let bytes = stream(&["the key is ", a, b, " ok"]).into_bytes();
            let (released, _, body) = read(&r, &bytes, &[]).expect("read");
            assert_eq!(released, "the key is [redacted] ok", "split at {split}");
            assert_eq!(
                body["choices"][0]["message"]["content"],
                "the key is [redacted] ok"
            );
        }
    }

    /// What a sink was handed, in order: `(reasoning?, text)`.
    #[derive(Debug, Default)]
    struct Seen(std::sync::Mutex<Vec<(bool, String)>>);

    impl DeltaSink for Seen {
        fn reasoning(&self, text: &str) {
            self.0.lock().unwrap().push((true, text.to_owned()));
        }

        fn delta(&self, text: &str) {
            self.0.lock().unwrap().push((false, text.to_owned()));
        }
    }

    #[test]
    fn reasoning_then_content_reach_the_sink_redacted_and_only_content_is_answered() {
        let secret = "sk-near-0123456789";
        let r = redactor(&[secret]);
        let (a, b) = secret.split_at(5);
        let mut bytes = chunk(json!({ "role": "assistant", "content": "" }), Value::Null);
        for piece in [format!("think {a}"), format!("{b} hard")] {
            bytes.push_str(&chunk(json!({ "reasoning_content": piece }), Value::Null));
        }
        for piece in ["the answer ", "is 42"] {
            bytes.push_str(&chunk(json!({ "content": piece }), Value::Null));
        }
        bytes.push_str(&chunk(json!({}), json!("stop")));
        bytes.push_str(&(usage_chunk() + "data: [DONE]\n\n"));
        let seen = Seen::default();
        let mut chat = ChatStream::new(&r, Some(&seen));
        let _released = chat.push(bytes.as_bytes()).expect("read");
        let (_, body) = chat.finish().expect("answered");
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["choices"][0]["message"]["content"], "the answer is 42");

        let seen = seen.0.into_inner().unwrap();
        assert!(seen.iter().all(|(_, text)| !text.is_empty()), "{seen:?}");
        let first_delta = seen.iter().position(|(r, _)| !r).expect("a delta");
        assert!(seen[first_delta..].iter().all(|(r, _)| !r), "{seen:?}");
        let joined = |reasoning: bool| {
            seen.iter()
                .filter(|(r, _)| *r == reasoning)
                .map(|(_, t)| t.as_str())
                .collect::<String>()
        };
        assert_eq!(joined(true), "think [redacted] hard");
        assert_eq!(joined(false), "the answer is 42");
    }

    #[test]
    fn tool_call_deltas_assemble_by_index() {
        let mut bytes = chunk(json!({ "role": "assistant" }), Value::Null);
        for delta in [
            json!({ "tool_calls": [{ "index": 0, "id": "call_1", "type": "function",
                "function": { "name": "weather", "arguments": "" } }] }),
            json!({ "tool_calls": [{ "index": 0, "function": { "arguments": "{\"city\":" } }] }),
            json!({ "tool_calls": [{ "index": 1, "id": "call_2", "type": "function",
                "function": { "name": "time", "arguments": "{}" } }] }),
            json!({ "tool_calls": [{ "index": 0, "function": { "arguments": "\"Paris\"}" } }] }),
        ] {
            bytes.push_str(&chunk(delta, Value::Null));
        }
        bytes.push_str(&chunk(json!({}), json!("tool_calls")));
        bytes.push_str(&(usage_chunk() + "data: [DONE]\n\n"));
        let (released, _, body) = read(&redactor(&[]), bytes.as_bytes(), &[]).expect("read");
        assert_eq!(released, "");
        assert_eq!(
            body["choices"][0]["message"],
            json!({ "role": "assistant", "content": null, "tool_calls": [
                { "id": "call_1", "type": "function",
                  "function": { "name": "weather", "arguments": "{\"city\":\"Paris\"}" } },
                { "id": "call_2", "type": "function",
                  "function": { "name": "time", "arguments": "{}" } },
            ] })
        );
        assert_eq!(body["choices"][0]["finish_reason"], "tool_calls");
    }

    #[test]
    fn comments_other_fields_and_split_data_lines_are_read_as_the_format_says() {
        let bytes = ": keep-alive\n\
            event: message\nid: 7\ndata:{\"choices\":[{\"index\":0,\n\
            data: \"delta\":{\"content\":\"hi\"}}]}\n\n\
            data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n\
            data: [DONE]\n\n";
        let (released, status, body) = read(&redactor(&[]), bytes.as_bytes(), &[]).expect("read");
        assert_eq!((released.as_str(), status), ("hi", 200));
        assert_eq!(body["choices"][0]["message"]["content"], "hi");
        assert!(body.get("usage").is_none());
    }

    #[test]
    fn an_error_mid_stream_answers_its_status_and_error() {
        for (kind, status) in [
            ("rate_limit_exceeded", 429),
            ("invalid_request_error", 400),
            ("server_error", 502),
        ] {
            let bytes = chunk(json!({ "content": "par" }), Value::Null)
                + &format!("data: {{\"error\":{{\"message\":\"busy\",\"type\":\"{kind}\"}}}}\n\n")
                + "data: [DONE]\n\n";
            let (_, got, body) = read(&redactor(&[]), bytes.as_bytes(), &[]).expect("read");
            assert_eq!(got, status);
            assert_eq!(
                body,
                json!({ "error": { "message": "busy", "type": kind } })
            );
        }
    }

    #[test]
    fn a_stream_cut_short_malformed_or_oversized_is_refused() {
        let none = redactor(&[]);
        let whole = stream(&["hi"]);
        let cut = whole.trim_end_matches("data: [DONE]\n\n");
        for bad in [cut.to_owned(), "data: {not json}\n\n".to_owned()] {
            let error = read(&none, bad.as_bytes(), &[]).expect_err("refused");
            assert!(error.downcast_ref::<BadStream>().is_some(), "{error}");
        }
        let long = format!("data: {}", "x".repeat(MAX_STREAM_EVENT));
        let error = ChatStream::new(&none, None)
            .push(long.as_bytes())
            .expect_err("too long");
        assert!(error.downcast_ref::<BadStream>().is_some());
    }
}
