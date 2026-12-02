//! A response streamed as server-sent events (`text/event-stream`), read by the format's
//! framing (`data:`, `event:`, `id:`, `:` comments, a blank line ending each event) and
//! handed back whole, event by event, with what it echoes of a secret redacted.
//!
//! The node knows no API's events. Where a binding declares the JSON Pointer to a streamed
//! answer's text, the string there in each event's data goes through one [`StreamRedactor`]
//! across events, so a secret split across events is still caught; its text moves to a later
//! event when what an earlier one ends with could begin a secret.

use std::fmt;

use eyre::Result as EyreResult;
use serde_json::Value;
use zeroize::Zeroizing;

use calimero_primitives::outbound::MAX_RESPONSE_BODY;

use crate::redact::{Redactor, StreamRedactor};
use crate::{ResponseSink, ResponseTooLarge, TextSink};

/// The most bytes one event may take.
pub const MAX_STREAM_EVENT: usize = 64 * 1024;

/// A stream the node cannot read. Its words name the node's check, never the stream's bytes.
#[derive(Debug)]
pub(crate) struct BadStream(&'static str);

impl fmt::Display for BadStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for BadStream {}

/// One event stream, read piece by piece.
pub(crate) struct EventStream<'r> {
    line: Vec<u8>,
    /// The last byte ended a line at CR, so an LF next ends nothing.
    cr: bool,
    /// Past the first line, where a byte order mark is dropped.
    started: bool,
    name: Option<String>,
    id: Option<String>,
    data: String,
    text: Option<&'r str>,
    redact: StreamRedactor<'r>,
    /// Where each piece of text the redaction releases goes.
    sink: Option<&'r dyn TextSink>,
    /// The events no later one can change.
    out: Vec<u8>,
    /// The last event with text, which takes what the redactor still holds at the end.
    last: Option<Event>,
    /// The events after `last`.
    after: Vec<u8>,
}

/// An event whose data's text is rewritten.
struct Event {
    name: Option<String>,
    id: Option<String>,
    data: Value,
}

impl<'r> EventStream<'r> {
    /// A stream whose events carry their text at the JSON Pointer `text`, if any, each
    /// piece of it released to `sink`.
    pub(crate) fn new(
        redactor: &'r Redactor,
        text: Option<&'r str>,
        sink: Option<&'r dyn TextSink>,
    ) -> Self {
        Self {
            line: Vec::new(),
            cr: false,
            started: false,
            name: None,
            id: None,
            data: String::new(),
            text,
            redact: redactor.stream(),
            sink,
            out: Vec::new(),
            last: None,
            after: Vec::new(),
        }
    }

    /// Reads the next bytes of the stream.
    ///
    /// # Errors
    /// An event over [`MAX_STREAM_EVENT`], or one that is not UTF-8.
    pub(crate) fn push(&mut self, bytes: &[u8]) -> EyreResult<()> {
        for &byte in bytes {
            let after_cr = std::mem::replace(&mut self.cr, byte == b'\r');
            match byte {
                b'\n' if after_cr => {}
                b'\r' | b'\n' => {
                    let line = std::mem::take(&mut self.line);
                    let line =
                        String::from_utf8(line).map_err(|_| BadStream("an event is not UTF-8"))?;
                    self.read_line(&line);
                }
                _ => {
                    if self.line.len() + self.data.len() >= MAX_STREAM_EVENT {
                        return Err(BadStream("an event is longer than the node reads").into());
                    }
                    self.line.push(byte);
                }
            }
        }
        Ok(())
    }

    fn read_line(&mut self, line: &str) {
        let line = if std::mem::replace(&mut self.started, true) {
            line
        } else {
            line.strip_prefix('\u{feff}').unwrap_or(line)
        };
        if line.is_empty() {
            return self.dispatch();
        }
        let (field, value) = line
            .split_once(':')
            .map_or((line, ""), |(f, v)| (f, v.strip_prefix(' ').unwrap_or(v)));
        match field {
            "data" => {
                self.data.push_str(value);
                self.data.push('\n');
            }
            "event" => self.name = Some(value.to_owned()),
            "id" if !value.contains('\0') => self.id = Some(value.to_owned()),
            // A `:` comment, `retry`, and any other field mean nothing here.
            _ => {}
        }
    }

    /// Ends the event read so far: one with no data is none.
    fn dispatch(&mut self) {
        let (name, id) = (self.name.take(), self.id.take());
        let mut data = std::mem::take(&mut self.data);
        if data.pop().is_none() {
            return;
        }
        let mut json = match self.text {
            Some(_) => serde_json::from_str::<Value>(&data).ok(),
            None => None,
        };
        let text = self
            .text
            .zip(json.as_mut())
            .and_then(|(pointer, json)| json.pointer_mut(pointer));
        if let Some(Value::String(text)) = text {
            *text = self.redact.push(text);
            self.release(text);
            self.flush_last();
            self.last = Some(Event {
                name,
                id,
                // SAFETY: `text` was found in it.
                data: json.expect("parsed"),
            });
        } else {
            let into = if self.last.is_some() {
                &mut self.after
            } else {
                &mut self.out
            };
            write_event(into, name.as_deref(), id.as_deref(), &data);
        }
    }

    fn release(&self, text: &str) {
        if let Some(sink) = self.sink.filter(|_| !text.is_empty()) {
            sink.text(text);
        }
    }

    /// Writes `last` and the events after it.
    fn flush_last(&mut self) {
        if let Some(last) = self.last.take() {
            write_event(
                &mut self.out,
                last.name.as_deref(),
                last.id.as_deref(),
                &last.data.to_string(),
            );
            self.out.append(&mut self.after);
        }
    }

    /// The events read, as an event stream: each `event:` and `id:` it set, then its data.
    /// An event the stream did not end with a blank line is dropped, as the format says.
    pub(crate) fn finish(mut self) -> Vec<u8> {
        let rest = self.redact.finish();
        self.release(&rest);
        if let Some(Value::String(text)) = self
            .last
            .as_mut()
            .zip(self.text)
            .and_then(|(last, pointer)| last.data.pointer_mut(pointer))
        {
            text.push_str(&rest);
        }
        self.flush_last();
        self.out
    }
}

fn write_event(into: &mut Vec<u8>, name: Option<&str>, id: Option<&str>, data: &str) {
    for (field, value) in [("event", name), ("id", id)] {
        if let Some(value) = value {
            into.extend_from_slice(format!("{field}: {value}\n").as_bytes());
        }
    }
    for line in data.split('\n') {
        into.extend_from_slice(format!("data: {line}\n").as_bytes());
    }
    into.push(b'\n');
}

/// A streamed request's response, read as it arrives: an event stream when the upstream
/// answered 2xx `text/event-stream`, else the body as it came (an error status).
pub(crate) struct Streamed<'r> {
    redactor: &'r Redactor,
    text: Option<&'r str>,
    sink: Option<&'r dyn TextSink>,
    read: usize,
    answer: Answer<'r>,
}

enum Answer<'r> {
    Waiting,
    Whole(u16, Vec<u8>),
    Events(u16, Box<EventStream<'r>>),
}

impl<'r> Streamed<'r> {
    pub(crate) fn new(
        redactor: &'r Redactor,
        text: Option<&'r str>,
        sink: Option<&'r dyn TextSink>,
    ) -> Self {
        Self {
            redactor,
            text,
            sink,
            read: 0,
            answer: Answer::Waiting,
        }
    }

    /// The body bytes the host sent so far, as they came (before any event was read or
    /// redacted): what the node meters as received.
    pub(crate) const fn read(&self) -> usize {
        self.read
    }

    /// The status the host answered, once its head came: known even when the body
    /// failed part-way.
    pub(crate) const fn status(&self) -> Option<u16> {
        match self.answer {
            Answer::Waiting => None,
            Answer::Whole(status, _) | Answer::Events(status, _) => Some(status),
        }
    }

    /// The status and body the run gets, before the whole-body redaction.
    ///
    /// # Errors
    /// No response came.
    pub(crate) fn finish(self) -> EyreResult<(u16, Vec<u8>)> {
        match self.answer {
            Answer::Waiting => Err(BadStream("no response came").into()),
            Answer::Whole(status, body) => Ok((status, body)),
            Answer::Events(status, events) => Ok((status, events.finish())),
        }
    }
}

impl ResponseSink for Streamed<'_> {
    fn head(&mut self, status: u16, event_stream: bool) -> EyreResult<()> {
        self.answer = if (200..300).contains(&status) && event_stream {
            Answer::Events(
                status,
                Box::new(EventStream::new(self.redactor, self.text, self.sink)),
            )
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
            Answer::Events(_, events) => events.push(bytes),
        }
    }
}

/// A recorded event stream as the node answers it to a run whose request carried `secrets`,
/// its text at the JSON Pointer `text`: for tests and tools outside the node.
///
/// # Errors
/// An event the node refuses, or more secrets than a request may carry.
pub fn read_event_stream(
    stream: &[u8],
    text: Option<&str>,
    secrets: &[&str],
) -> EyreResult<Vec<u8>> {
    let secrets: Vec<_> = secrets
        .iter()
        .map(|s| Zeroizing::new((*s).to_owned()))
        .collect();
    let redactor = Redactor::new(&secrets)?;
    let mut events = EventStream::new(&redactor, text, None);
    events.push(stream)?;
    Ok(redactor.redact(events.finish()))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn redactor(secrets: &[&str]) -> Redactor {
        let secrets: Vec<_> = secrets
            .iter()
            .map(|s| Zeroizing::new((*s).to_owned()))
            .collect();
        Redactor::new(&secrets).expect("a redactor")
    }

    /// `bytes` read in pieces cut at `cuts`.
    fn read(r: &Redactor, text: Option<&str>, bytes: &[u8], cuts: &[usize]) -> EyreResult<String> {
        let mut stream = EventStream::new(r, text, None);
        let mut at = 0;
        for &cut in cuts.iter().chain([&bytes.len()]) {
            stream.push(&bytes[at..cut])?;
            at = cut;
        }
        Ok(String::from_utf8(stream.finish()).expect("UTF-8"))
    }

    /// Each event's data, in order.
    fn data(stream: &str) -> Vec<String> {
        stream
            .split("\n\n")
            .filter(|e| !e.is_empty())
            .map(|e| {
                e.lines()
                    .filter_map(|l| l.strip_prefix("data: "))
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .collect()
    }

    #[test]
    fn events_are_framed_as_the_format_says_at_every_cut() {
        let bytes = "\u{feff}: a comment\n\
            event: note\nid: 7\nretry: 10\nunknown: x\ndata:one\ndata: two\n\n\
            data\n\n\
            event: empty\n\n\
            data: crlf\r\n\r\n\
            data: cr\r\r\
            data: {\"a\":1}\n\n\
            data: dropped, never ended";
        let expected = "event: note\nid: 7\ndata: one\ndata: two\n\n\
            data: \n\n\
            data: crlf\n\n\
            data: cr\n\n\
            data: {\"a\":1}\n\n";
        let none = redactor(&[]);
        for cut in 0..=bytes.len() {
            let got = read(&none, Some("/t"), bytes.as_bytes(), &[cut]).expect("read");
            assert_eq!(got, expected, "cut at {cut}");
        }
    }

    #[test]
    fn a_secret_split_at_every_offset_across_events_is_redacted_wherever_its_pieces_land() {
        let secret = "sk-0123456789abcdef";
        let r = redactor(&[secret]);
        let event = |t: &str| format!("data: {}\n\n", json!({ "a": [{ "t": t }], "n": 1 }));
        for split in 1..secret.len() {
            let (a, b) = secret.split_at(split);
            let bytes = event("key: ") + &event(a) + "data: [END]\n\n" + &event(b) + &event(" ok");
            let got = read(&r, Some("/a/0/t"), bytes.as_bytes(), &[]).expect("read");
            let mut text = String::new();
            for data in data(&got) {
                match serde_json::from_str::<Value>(&data) {
                    Ok(v) => {
                        assert_eq!(v["n"], 1, "the rest of the event stays");
                        text.push_str(v["a"][0]["t"].as_str().expect("text"));
                    }
                    Err(_) => assert_eq!(data, "[END]"),
                }
            }
            assert_eq!(text, "key: [redacted] ok", "split at {split}");
            assert_eq!(data(&got).len(), 5, "every event is kept");
        }
    }

    #[test]
    fn an_event_without_text_at_the_pointer_passes_as_it_came() {
        let bytes = "data: {\"t\":null}\n\ndata: {\"u\":\"x\"}\n\ndata: not json\n\n";
        let r = redactor(&["abcdefgh"]);
        let got = read(&r, Some("/t"), bytes.as_bytes(), &[]).expect("read");
        assert_eq!(got, bytes);
        assert_eq!(read(&r, None, bytes.as_bytes(), &[]).expect("read"), bytes);
    }

    #[test]
    fn an_event_too_long_or_not_utf8_is_refused() {
        let none = redactor(&[]);
        let long = format!("data: {}", "x".repeat(MAX_STREAM_EVENT));
        let lines = "data: x\n".repeat(MAX_STREAM_EVENT / 2 + 1);
        for bad in [long.as_bytes(), lines.as_bytes(), b"data: \xff\n\n"] {
            let error = read(&none, None, bad, &[]).expect_err("refused");
            assert!(error.downcast_ref::<BadStream>().is_some(), "{error}");
        }
    }

    #[test]
    fn a_stream_over_the_response_bound_is_refused() {
        let none = redactor(&[]);
        let mut streamed = Streamed::new(&none, None, None);
        streamed.head(200, true).expect("head");
        let event = "data: {}\n\n".repeat(1024);
        let mut sent = 0;
        let error = loop {
            match streamed.chunk(event.as_bytes()) {
                Ok(()) => sent += event.len(),
                Err(e) => break e,
            }
        };
        assert!(sent <= MAX_RESPONSE_BODY);
        assert!(
            error.downcast_ref::<ResponseTooLarge>().is_some(),
            "{error}"
        );
    }
}
