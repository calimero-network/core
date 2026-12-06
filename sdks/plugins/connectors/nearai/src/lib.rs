//! One exchange with NEAR AI Cloud's chat completions (OpenAI-compatible) from an app's
//! [action](https://calimero-network.github.io/core/protocol/execution/#actions-component-apps):
//! [`chat`] posts a [`Prompt`] to [`ENDPOINT`] and parses the reply into an [`Answer`] or an
//! [`Error`]; [`chat_streamed`] asks for the reply streamed and reads it into the same.
//! [`transcribe`] posts a piece of [`Audio`] to [`TRANSCRIPTIONS_ENDPOINT`] (speech to text)
//! and parses the reply into a [`Transcript`] with its segments' times.
//!
//! The request carries no key: the app's manifest binds `NEAR_AI_API_KEY` to this endpoint
//! and the node attaches it (README). What an app keeps, who may ask and how much stay the
//! app's.

use std::collections::BTreeMap;

use calimero_sdk::prelude::*;
use calimero_sdk::Request;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// NEAR AI Cloud's chat completions: the URL an app's manifest declares in `outbound`.
pub const ENDPOINT: &str = "https://cloud-api.near.ai/v1/chat/completions";
/// NEAR AI Cloud's audio transcriptions: the other URL an app's manifest declares in `outbound`.
pub const TRANSCRIPTIONS_ENDPOINT: &str = "https://cloud-api.near.ai/v1/audio/transcriptions";
/// The most audio one [`transcribe`] sends: under the node's 256 KiB outbound body with room
/// for the form around it. About 30 s of Opus at 32 kbit/s.
pub const MAX_AUDIO_BYTES: usize = 240 * 1024;
/// The usage unit a transcription reports, followed by `:<model>`: the audio's length in ms.
const AUDIO_MS: &str = "audio_ms";
/// The longest model name [`transcribe`] sends: it goes into the form as text.
pub const MAX_MODEL_BYTES: usize = 128;
/// The longest a piece's reported length counts as, seconds: [`MAX_AUDIO_BYTES`] of the most
/// compressed audio a transcription takes holds far less, so a longer one is the reply's error.
const MAX_PIECE_SECS: f64 = 3_600.0;
/// The header that has the node read the answer as server-sent events, and its value.
const STREAM_HEADER: (&str, &str) = ("calimero-stream", "sse");
/// The event that ends a completion's stream.
const DONE: &str = "[DONE]";
/// The usage units an answer reports, each followed by `:<model>`.
const TOKENS_IN: &str = "tokens_in";
const TOKENS_OUT: &str = "tokens_out";

/// One chat message, as OpenAI-compatible APIs take it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, AbiType)]
#[serde(tag = "role", rename_all = "lowercase", deny_unknown_fields)]
pub enum Message {
    System {
        content: String,
    },
    User {
        content: String,
    },
    /// `content` is `null` when the model only called tools.
    Assistant {
        content: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_calls: Option<Vec<ToolCall>>,
    },
    /// A tool's result, answering the call `tool_call_id`.
    Tool {
        tool_call_id: String,
        content: String,
    },
}

/// A call the model made; `arguments` is the JSON text it wrote, kept as a string.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, AbiType)]
pub struct ToolCall {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: Function,
    pub function: FunctionCall,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, AbiType)]
pub struct FunctionCall {
    pub name: String,
    pub arguments: String,
}

/// The only kind of tool: `"function"`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, AbiType)]
#[serde(rename_all = "lowercase")]
pub enum Function {
    Function,
}

/// A tool the model may call.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, AbiType)]
#[serde(deny_unknown_fields)]
pub struct Tool {
    #[serde(rename = "type")]
    pub kind: Function,
    pub function: FunctionDef,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, AbiType)]
#[serde(deny_unknown_fields)]
pub struct FunctionDef {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// A JSON Schema object.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parameters: Option<BTreeMap<String, Json>>,
}

/// `"auto"`, `"none"`, `"required"`, or `{ "type": "function", "function": { "name" } }`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, AbiType)]
#[serde(untagged)]
pub enum ToolChoice {
    Mode(ToolMode),
    Named { r#type: Function, function: Named },
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, AbiType)]
#[serde(rename_all = "lowercase")]
pub enum ToolMode {
    Auto,
    None,
    Required,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, AbiType)]
#[serde(deny_unknown_fields)]
pub struct Named {
    pub name: String,
}

/// Any JSON value, for a tool's schema: the ABI has no free-form type. Integers are tried
/// before floats so `80` goes out as `80`, not `80.0`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, AbiType)]
#[serde(untagged)]
#[abi(plain)]
pub enum Json {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    String(String),
    List(Vec<Json>),
    Object(BTreeMap<String, Json>),
}

/// What goes to NEAR AI: the request body, as is.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, AbiType)]
pub struct Prompt {
    pub model: String,
    pub messages: Vec<Message>,
    pub max_tokens: u32,
    /// Sent only when set: some models refuse it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<Tool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<ToolChoice>,
}

/// The model's answer: its message, as the next request's messages take it back, why it
/// stopped, and what it cost.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, AbiType)]
pub struct Answer {
    /// Always `assistant`.
    pub message: Message,
    pub finish_reason: String,
    pub usage: Usage,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, AbiType)]
pub struct Usage {
    pub prompt_tokens: u32,
    pub completion_tokens: u32,
    pub total_tokens: u32,
}

/// Why [`chat`] has no answer. Into an [`AppError`] with code `NearAiNotSent`,
/// `NearAiStatus` or `NearAiUnusable` and these fields.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// The request did not go out, or no response came back: the node's reason.
    #[error("not sent: {reason}")]
    NotSent { reason: String },
    /// NEAR AI answered an error status, with its error's message when it sent one.
    #[error("NEAR AI answered {status}{}", message.as_ref().map(|m| format!(": {m}")).unwrap_or_default())]
    Status {
        status: u16,
        message: Option<String>,
    },
    /// NEAR AI answered, but with nothing to use: no answer, or not a chat completion.
    #[error("{reason}")]
    Unusable { reason: String },
}

impl From<Error> for AppError {
    fn from(e: Error) -> Self {
        match e {
            Error::NotSent { reason } => {
                AppError::with_fields("NearAiNotSent", json!({ "reason": reason }))
            }
            Error::Status { status, message } => AppError::with_fields(
                "NearAiStatus",
                json!({ "status": status, "message": message }),
            ),
            Error::Unusable { reason } => {
                AppError::with_fields("NearAiUnusable", json!({ "reason": reason }))
            }
        }
    }
}

/// Sends `request` to NEAR AI and parses its reply, reporting its tokens as the app's usage
/// (`tokens_in:<model>`, `tokens_out:<model>`).
///
/// # Errors
///
/// [`Error`]: not sent, an error status, or an answer with nothing to use.
pub fn chat(ctx: &mut ActionCtx, request: &Prompt) -> Result<Answer, Error> {
    let response = ctx
        .fetch(&http_request(request, &retry_scope(ctx)))
        .map_err(|e| Error::NotSent {
            reason: fetch_reason(e),
        })?;
    answer(response.status, &response.body).inspect(|a| report(&request.model, &a.usage))
}

/// [`chat`], with the answer streamed: the node reads it as server-sent events, redacting
/// the key from the text across events, and this reads them into the same [`Answer`].
///
/// # Errors
///
/// As [`chat`], or [`Error::Unusable`] for a stream cut short.
pub fn chat_streamed(ctx: &mut ActionCtx, request: &Prompt) -> Result<Answer, Error> {
    let http = http_request(request, &retry_scope(ctx));
    let response = ctx
        .fetch(&streamed_request(http))
        .map_err(|e| Error::NotSent {
            reason: fetch_reason(e),
        })?;
    streamed_answer(response.status, &response.body).inspect(|a| report(&request.model, &a.usage))
}

/// Reports an answer's tokens under the model the app asked for. A refused report (the app's
/// 33rd unit, a node that meters none) leaves the answer, which NEAR AI has already billed.
fn report(model: &str, usage: &Usage) {
    let _in = env::usage(&unit(TOKENS_IN, model), u64::from(usage.prompt_tokens));
    let _out = env::usage(&unit(TOKENS_OUT, model), u64::from(usage.completion_tokens));
}

/// `<what>:<model>` as a unit the node takes: lowercased, any other byte `_`, cut to fit.
fn unit(what: &str, model: &str) -> String {
    let model = model.chars().map(|c| match c.to_ascii_lowercase() {
        c @ ('a'..='z' | '0'..='9' | '_' | ':' | '.' | '/' | '-') => c,
        _ => '_',
    });
    let mut unit: String = what.chars().chain([':']).chain(model).collect();
    unit.truncate(env::MAX_USAGE_UNIT_BYTES);
    unit
}

/// The SDK's `Fetch` error carries its reason as `message`.
fn fetch_reason(e: AppError) -> String {
    match e.fields.get("message").and_then(Value::as_str) {
        Some(message) => message.to_owned(),
        None => e.to_string(),
    }
}

/// This app's action, as the node names it on every attempt.
fn retry_scope(ctx: &ActionCtx) -> String {
    format!("{}\0{}", env::app_id(), ctx.key())
}

/// The POST of `prompt`; no `authorization`: the node attaches the bound key.
/// The retry key hashes app, action and body: stable across retries, apart across apps and prompts.
fn http_request(prompt: &Prompt, scope: &str) -> Request {
    // SAFETY: every map key is a `String`, and serde_json writes a non-finite float as null.
    let body = serde_json::to_vec(prompt).expect("a prompt is JSON");
    let retry_key = hex::encode(
        Sha256::new()
            .chain_update(scope.as_bytes())
            .chain_update([0])
            .chain_update(&body)
            .finalize(),
    );
    Request::post(ENDPOINT, body)
        .header("content-type", "application/json")
        .header("idempotency-key", &retry_key)
}

/// `request` asking for its answer streamed, with its usage last.
fn streamed_request(mut request: Request) -> Request {
    // SAFETY: `http_request` wrote a JSON object.
    let mut body: Value = serde_json::from_slice(&request.body).expect("a JSON body");
    body["stream"] = json!(true);
    body["stream_options"] = json!({ "include_usage": true });
    request.body = body.to_string().into_bytes();
    request.header(STREAM_HEADER.0, STREAM_HEADER.1)
}

/// The part of NEAR AI's response kept; serde skips the rest.
#[derive(Deserialize)]
struct Response {
    choices: Vec<Choice>,
    usage: Usage,
}

#[derive(Deserialize)]
struct Choice {
    message: Reply,
    finish_reason: String,
}

#[derive(Deserialize)]
struct Reply {
    content: Option<String>,
    #[serde(default)]
    tool_calls: Option<Vec<ToolCall>>,
}

/// An OpenAI-compatible error response; serde skips its `type`, `param` and `code`.
#[derive(Deserialize)]
struct ErrorBody {
    error: ErrorDetail,
}

#[derive(Deserialize)]
struct ErrorDetail {
    message: String,
}

/// NEAR AI's reply to one request, parsed from its known shape.
fn answer(status: u16, body: &[u8]) -> Result<Answer, Error> {
    if !(200..300).contains(&status) {
        return Err(Error::Status {
            status,
            message: serde_json::from_slice::<ErrorBody>(body)
                .ok()
                .map(|e| e.error.message),
        });
    }
    let response: Response = serde_json::from_slice(body).map_err(|e| Error::Unusable {
        reason: format!("NEAR AI's answer is not a chat completion: {e}"),
    })?;
    let Some(choice) = response.choices.into_iter().next() else {
        return Err(Error::Unusable {
            reason: "NEAR AI's answer has no choices".into(),
        });
    };
    assistant_answer(
        choice.message.content,
        choice.message.tool_calls,
        choice.finish_reason,
        response.usage,
    )
}

/// The model's message as an [`Answer`], or why it has none to use.
fn assistant_answer(
    content: Option<String>,
    tool_calls: Option<Vec<ToolCall>>,
    finish_reason: String,
    usage: Usage,
) -> Result<Answer, Error> {
    // A reasoning model's content may be only the blank lines after its reasoning.
    let content = content.filter(|c| !c.trim().is_empty());
    let tool_calls = tool_calls.filter(|c| !c.is_empty());
    if content.is_none() && tool_calls.is_none() {
        let reason = match finish_reason.as_str() {
            "length" => "the model ran out of tokens before answering".into(),
            other => format!("the model answered nothing (finish_reason: {other})"),
        };
        return Err(Error::Unusable { reason });
    }
    Ok(Answer {
        message: Message::Assistant {
            content,
            tool_calls,
        },
        finish_reason,
        usage,
    })
}

/// One `chat.completion.chunk` of a stream; serde skips the rest.
#[derive(Deserialize)]
struct Chunk {
    #[serde(default)]
    choices: Vec<ChunkChoice>,
    usage: Option<Usage>,
    error: Option<StreamError>,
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
    tool_calls: Option<Vec<ToolCallDelta>>,
}

#[derive(Deserialize)]
struct ToolCallDelta {
    index: u32,
    id: Option<String>,
    function: Option<FunctionDelta>,
}

#[derive(Deserialize)]
struct FunctionDelta {
    name: Option<String>,
    arguments: Option<String>,
}

/// An error NEAR AI sends after the stream began, in place of a chunk.
#[derive(Deserialize)]
struct StreamError {
    message: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
}

/// A streamed reply, as the node answers it: each event's data, read into the [`Answer`] a
/// whole reply would be. A status other than 2xx carries an error as a whole reply does.
fn streamed_answer(status: u16, body: &[u8]) -> Result<Answer, Error> {
    if !(200..300).contains(&status) {
        return answer(status, body);
    }
    let unusable = |reason: &str| Error::Unusable {
        reason: format!("NEAR AI's stream {reason}"),
    };
    let text = std::str::from_utf8(body).map_err(|_| unusable("is not UTF-8"))?;
    let mut content = String::new();
    let mut tool_calls: BTreeMap<u32, ToolCall> = BTreeMap::new();
    let (mut finish_reason, mut usage) = (None, None);
    for data in event_data(text) {
        if data == DONE {
            return assistant_answer(
                Some(content),
                Some(tool_calls.into_values().collect()),
                finish_reason.ok_or_else(|| unusable("has no finish_reason"))?,
                usage.ok_or_else(|| unusable("has no usage"))?,
            );
        }
        let chunk: Chunk = serde_json::from_str(&data)
            .map_err(|e| unusable(&format!("has an event that is not a chunk: {e}")))?;
        if let Some(error) = chunk.error {
            let status = match error.kind.as_deref() {
                Some("rate_limit_exceeded") => 429,
                Some("invalid_request_error") => 400,
                _ => 502,
            };
            return Err(Error::Status {
                status,
                message: error.message,
            });
        }
        usage = chunk.usage.or(usage);
        // One answer is asked for: the first choice, as a whole reply is read.
        let Some(choice) = chunk.choices.into_iter().find(|c| c.index == 0) else {
            continue;
        };
        finish_reason = choice.finish_reason.or(finish_reason);
        content.push_str(&choice.delta.content.unwrap_or_default());
        for call in choice.delta.tool_calls.unwrap_or_default() {
            let into = tool_calls.entry(call.index).or_insert_with(|| ToolCall {
                id: String::new(),
                kind: Function::Function,
                function: FunctionCall {
                    name: String::new(),
                    arguments: String::new(),
                },
            });
            if into.id.is_empty() {
                into.id = call.id.unwrap_or_default();
            }
            let function = call.function.unwrap_or(FunctionDelta {
                name: None,
                arguments: None,
            });
            into.function
                .name
                .push_str(&function.name.unwrap_or_default());
            into.function
                .arguments
                .push_str(&function.arguments.unwrap_or_default());
        }
    }
    Err(unusable(&format!("ended before {DONE}")))
}

/// Each event's data in an event stream as the node writes one: `data: ` lines, the event
/// ended by a blank line.
fn event_data(stream: &str) -> impl Iterator<Item = String> + '_ {
    stream.split("\n\n").filter_map(|event| {
        let lines: Vec<&str> = event
            .lines()
            .filter_map(|l| l.strip_prefix("data: "))
            .collect();
        (!lines.is_empty()).then(|| lines.join("\n"))
    })
}

// ── transcriptions ─────────────────────────────────────────────────────────

/// A piece of speech to transcribe: its encoded bytes as a file holds them (`audio/webm`,
/// `audio/ogg`, `audio/wav`, `audio/mpeg`, `audio/mp4`), at most [`MAX_AUDIO_BYTES`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, AbiType)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Audio {
    /// The speech model, e.g. `openai/whisper-large-v3`.
    pub model: String,
    pub mime: String,
    /// base64url in JSON, as the ABI writes bytes.
    #[serde(with = "calimero_sdk::json::bytes_b64url")]
    pub bytes: Vec<u8>,
    /// The spoken language as an ISO-639-1 code; none: the model detects it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
}

/// What was said, whole and in segments with their times in seconds from the piece's start.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, AbiType)]
#[serde(rename_all = "camelCase")]
pub struct Transcript {
    pub text: String,
    pub segments: Vec<Segment>,
    /// The piece's length, seconds.
    pub duration: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, AbiType)]
#[serde(rename_all = "camelCase")]
pub struct Segment {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

/// A file sent in a form: its type and its bytes, as a file holds them.
#[derive(Clone, Debug, PartialEq)]
pub struct File<'a> {
    pub mime: &'a str,
    pub bytes: &'a [u8],
}

/// An endpoint that takes a file in a form: its URL (which the connector's manifest declares,
/// and which the key is bound to), the file types it takes with the extension each file is
/// named with, and the largest file one request carries. A new kind of file (a document, an
/// image) is one more of these and a function that reads its answer.
#[derive(Clone, Copy, Debug)]
pub struct FileEndpoint {
    pub url: &'static str,
    pub types: &'static [(&'static str, &'static str)],
    pub max_bytes: usize,
}

/// The audio types a transcription takes, by the file name extension the form gives them.
const AUDIO_TYPES: [(&str, &str); 6] = [
    ("audio/webm", "webm"),
    ("audio/ogg", "ogg"),
    ("audio/wav", "wav"),
    ("audio/x-wav", "wav"),
    ("audio/mpeg", "mp3"),
    ("audio/mp4", "m4a"),
];

/// NEAR AI's audio transcriptions, as a [`FileEndpoint`].
pub const TRANSCRIPTIONS: FileEndpoint = FileEndpoint {
    url: TRANSCRIPTIONS_ENDPOINT,
    types: &AUDIO_TYPES,
    max_bytes: MAX_AUDIO_BYTES,
};

/// The longest a form field's value is.
pub const MAX_FIELD_BYTES: usize = 256;

/// Sends `file` with `fields` to `endpoint` as a form, and answers the response's status and
/// body for the caller to read. No `authorization`: the node attaches the bound key, and only
/// to the URLs the manifest binds it to.
///
/// # Errors
///
/// [`Error::Unusable`] before sending for an empty, too large or untaken file, or a field a form
/// cannot carry; else
/// [`Error::NotSent`] for a request that did not go out.
pub fn send_file(
    ctx: &mut ActionCtx,
    endpoint: &FileEndpoint,
    fields: &[(&str, &str)],
    file: &File<'_>,
) -> Result<(u16, Vec<u8>), Error> {
    let request = file_request(endpoint, fields, file, &retry_scope(ctx))?;
    let response = ctx.fetch(&request).map_err(|e| Error::NotSent {
        reason: fetch_reason(e),
    })?;
    Ok((response.status, response.body))
}

/// Sends `audio` to NEAR AI's speech model and parses what was said, reporting the audio's
/// length as the app's usage (`audio_ms:<model>`).
///
/// # Errors
///
/// [`Error::Unusable`] before sending for audio that is empty, too large or of a type it does
/// not take, or a model or language that is not one; else as [`chat`].
pub fn transcribe(ctx: &mut ActionCtx, audio: &Audio) -> Result<Transcript, Error> {
    let request = transcription_request(audio, &retry_scope(ctx))?;
    let response = ctx.fetch(&request).map_err(|e| Error::NotSent {
        reason: fetch_reason(e),
    })?;
    transcript(response.status, &response.body).inspect(|t| {
        // Seconds to ms; a refused report leaves the transcript, as for `chat`.
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a piece's length is bounded to an hour"
        )]
        let ms = (t.duration * 1000.0).round() as u64;
        let _ms = env::usage(&unit(AUDIO_MS, &audio.model), ms);
    })
}

/// The transcription form for `audio`: its model and language checked as what they are.
fn transcription_request(audio: &Audio, scope: &str) -> Result<Request, Error> {
    let unusable = |reason: &str| {
        Err(Error::Unusable {
            reason: reason.into(),
        })
    };
    let model_ok = (1..=MAX_MODEL_BYTES).contains(&audio.model.len())
        && audio
            .model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_./:".contains(&b));
    if !model_ok {
        return unusable("the model is not a model id");
    }
    let language = audio.language.as_deref().filter(|l| !l.is_empty());
    if language
        .is_some_and(|l| !(2..=3).contains(&l.len()) || !l.bytes().all(|b| b.is_ascii_lowercase()))
    {
        return unusable("the language is not a 2 or 3 letter code");
    }
    let mut fields = vec![
        ("model", audio.model.as_str()),
        ("response_format", "verbose_json"),
        ("timestamp_granularities[]", "segment"),
    ];
    if let Some(language) = language {
        fields.push(("language", language));
    }
    let file = File {
        mime: &audio.mime,
        bytes: &audio.bytes,
    };
    file_request(&TRANSCRIPTIONS, &fields, &file, scope)
}

/// The multipart POST of `file` and `fields` to `endpoint`. Every field comes before the file,
/// field names and values are only characters that cannot end a field or start another, and
/// the boundary is one the file does not contain, so nothing in the caller's bytes reads as a
/// field. The boundary and the retry key hash app, action, fields and file: a retry sends the
/// same bytes.
fn file_request(
    endpoint: &FileEndpoint,
    fields: &[(&str, &str)],
    file: &File<'_>,
    scope: &str,
) -> Result<Request, Error> {
    let unusable = |reason: String| Err(Error::Unusable { reason });
    if file.bytes.is_empty() {
        return unusable("the file is empty".into());
    }
    if file.bytes.len() > endpoint.max_bytes {
        return unusable(format!(
            "the file is {} bytes, more than the {} one request takes",
            file.bytes.len(),
            endpoint.max_bytes
        ));
    }
    let Some((_, ext)) = endpoint.types.iter().find(|(m, _)| *m == file.mime) else {
        return unusable(format!("a file of type {} is not taken", file.mime));
    };
    let name_ok = |n: &str| {
        !n.is_empty()
            && n.len() <= 64
            && n.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-[].".contains(&b))
    };
    let value_ok = |v: &str| {
        v.len() <= MAX_FIELD_BYTES && v.bytes().all(|b| (0x20..0x7f).contains(&b) && b != b'"')
    };
    if let Some((name, _)) = fields.iter().find(|(n, v)| !name_ok(n) || !value_ok(v)) {
        return unusable(format!(
            "the form field {name:?} is not one a form can carry"
        ));
    }
    let mut hash = Sha256::new()
        .chain_update(scope.as_bytes())
        .chain_update([0])
        .chain_update(endpoint.url.as_bytes());
    for (name, value) in fields {
        hash = hash
            .chain_update([0])
            .chain_update(name.as_bytes())
            .chain_update([0])
            .chain_update(value.as_bytes());
    }
    let digest = hex::encode(hash.chain_update([0]).chain_update(file.bytes).finalize());
    // A boundary the file does not contain: the first of the digest's that is absent.
    let boundary = (0..)
        .map(|n: u32| format!("calimero-{}-{n}", &digest[..24]))
        .find(|b| {
            let marker = format!("--{b}");
            !file
                .bytes
                .windows(marker.len())
                .any(|w| w == marker.as_bytes())
        })
        .expect("a file of bounded size lacks some boundary");
    let mut body = Vec::with_capacity(file.bytes.len() + 1024);
    for (name, value) in fields {
        body.extend_from_slice(
            format!("--{boundary}\r\ncontent-disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n")
                .as_bytes(),
        );
    }
    body.extend_from_slice(
        format!(
            "--{boundary}\r\ncontent-disposition: form-data; name=\"file\"; filename=\"file.{ext}\"\r\ncontent-type: {}\r\n\r\n",
            file.mime
        )
        .as_bytes(),
    );
    body.extend_from_slice(file.bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    Ok(Request::post(endpoint.url, body)
        .header(
            "content-type",
            &format!("multipart/form-data; boundary={boundary}"),
        )
        .header("idempotency-key", &digest))
}

/// The part of a `verbose_json` transcription kept; serde skips the rest (words, language).
#[derive(Deserialize)]
struct TranscriptionResponse {
    text: String,
    #[serde(default)]
    segments: Vec<SegmentResponse>,
    #[serde(default)]
    duration: Option<f64>,
}

#[derive(Deserialize)]
struct SegmentResponse {
    start: f64,
    end: f64,
    text: String,
}

/// NEAR AI's reply to one transcription, parsed from its known shape.
fn transcript(status: u16, body: &[u8]) -> Result<Transcript, Error> {
    if !(200..300).contains(&status) {
        return Err(Error::Status {
            status,
            message: serde_json::from_slice::<ErrorBody>(body)
                .ok()
                .map(|e| e.error.message),
        });
    }
    let r: TranscriptionResponse = serde_json::from_slice(body).map_err(|e| Error::Unusable {
        reason: format!("NEAR AI's answer is not a transcription: {e}"),
    })?;
    // Times as the app can use them: finite, from 0 to the longest a piece is, never ending
    // before they start; a segment with a time that is not a number is dropped.
    let secs = |t: f64| t.is_finite().then(|| t.clamp(0.0, MAX_PIECE_SECS));
    let segments: Vec<Segment> = r
        .segments
        .into_iter()
        .filter_map(|s| {
            let (start, end) = (secs(s.start)?, secs(s.end)?);
            Some(Segment {
                start,
                end: end.max(start),
                text: s.text.trim().to_owned(),
            })
        })
        .filter(|s| !s.text.is_empty())
        .collect();
    let duration = r
        .duration
        .and_then(secs)
        .unwrap_or_else(|| segments.last().map_or(0.0, |s| s.end));
    Ok(Transcript {
        text: r.text.trim().to_owned(),
        segments,
        duration,
    })
}

#[cfg(test)]
mod tests;
