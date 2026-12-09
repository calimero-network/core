# calimero-connector-nearai

One exchange with [NEAR AI Cloud](https://cloud-api.near.ai)'s chat completions (OpenAI-compatible) from a Calimero app's [action](https://calimero-network.github.io/core/protocol/execution/#actions-component-apps).

```rust
pub fn chat(ctx: &mut ActionCtx, request: &Prompt) -> Result<Answer, Error>
pub fn chat_streamed(ctx: &mut ActionCtx, request: &Prompt) -> Result<Answer, Error>
```

`chat` posts the prompt to `https://cloud-api.near.ai/v1/chat/completions` with `content-type: application/json` and an `idempotency-key` hashed from the app, the action and the request body: the same on every retry of the action, different across apps and prompts.

`transcribe` posts a piece of audio (`audio/webm`, `audio/ogg`, `audio/wav`, `audio/mpeg` or `audio/mp4`, at most 240 KiB, about 30 s of Opus) to `https://cloud-api.near.ai/v1/audio/transcriptions` as a form asking for `verbose_json` with segment times, and answers the text, its segments (start and end in seconds) and the piece's length. Its boundary and `idempotency-key` hash the app, the action and the audio, so a retry sends the same bytes. It reports the audio's length as `audio_ms:<model>`.

`send_file` is what `transcribe` is built on: it posts any file, with form fields, to a `FileEndpoint` (a URL the connector declares and binds the key to, the file types it takes and the largest file). The fields go before the file, their names and values are checked so none can end a field or start another, and the boundary is one the file does not contain. A new kind of file is one more endpoint and a function that reads its answer.
It never sends a key: the node attaches the instance's `NEAR_AI_API_KEY` through the manifest's credential binding, and the app never sees it.
What an app keeps, who may ask and how much stay the app's own.

`chat_streamed` asks NEAR AI for the answer streamed (`"stream": true`, with its usage last) and the node to read it as server-sent events (`calimero-stream: sse`).
The binding declares where each event carries the text (`stream.text`, `/choices/0/delta/content`), so the node redacts the key from it across events; this crate reads the events into the same `Answer`, tool calls by index included.
An error NEAR AI sends mid-stream comes back as `Status` (429 for `rate_limit_exceeded`, 400 for `invalid_request_error`, else 502), and a stream cut short as `Unusable`.
It needs a cluster at 1.0.0-rc.40 or later.

## Add it to an app

Take it from core by tag, the same tag as `calimero-sdk` (one core tag for every core crate):

```toml
[dependencies]
calimero-sdk = { git = "https://github.com/calimero-network/core", tag = "<core tag>" }
calimero-connector-nearai = { git = "https://github.com/calimero-network/core", tag = "<core tag>" }
```

List it in the app's `Cargo.toml`, and `meroctl app pack` signs the connector's endpoint and key binding into the manifest ([Connectors](https://calimero-network.github.io/core/build/packaging-signing/#connectors)):

```toml
[package.metadata.calimero]
connectors = ["calimero-connector-nearai"]
```

The connector declares them in its own `Cargo.toml`: the endpoints `https://cloud-api.near.ai/v1/chat/completions` and `https://cloud-api.near.ai/v1/audio/transcriptions`, and `NEAR_AI_API_KEY` sent as `authorization: Bearer <key>` on both, with where a streamed answer carries its text.
`pack` prints both as it adds them.

## Call it from an action

```rust
use calimero_connector_nearai::{chat, Answer, Prompt};

#[app::action(wall_secs = 120)]
pub fn ask(ctx: &mut ActionCtx, prompt: Prompt) -> app::Result<Answer> {
    Ok(chat(ctx, &prompt)?)
}
```

A model can take longer than an action's default 10 s, so declare up to 300 s with `wall_secs`; the request waits as long.
An action that declares more than 10 s is not retried after a timeout, because NEAR AI may already have charged for the request: it fails, and the app's `onActionFailed` decides.
The request body, tools and history included, may be up to 256 KiB.

Each answer's tokens are reported as the app's usage (`env::usage`): `tokens_in:<model>` (its `prompt_tokens`) and `tokens_out:<model>` (its `completion_tokens`), `<model>` the prompt's model lowercased with any byte outside `[a-z0-9_:./-]` as `_`.
The node counts them in `calimero_app_units_total` ([Usage an app reports](https://calimero-network.github.io/core/operate/observability/#usage-an-app-reports)); an app may use 16 models before its units run out, and a report refused then leaves the answer as it is.

`Prompt`, `Answer` and the message types derive `AbiType`, so they can be a method's arguments or result.
They keep OpenAI's snake_case field names on the wire.
An answer's `message` goes straight back into the next prompt's `messages`, which is how a tool call's result returns to the model.

## Errors

`Error` converts into the SDK's `AppError` (`?` in a method returning `app::Result`):

| Variant | Code | Fields | When |
| --- | --- | --- | --- |
| `NotSent` | `NearAiNotSent` | `reason` | The node did not send the request (host not approved, timeout) |
| `Status` | `NearAiStatus` | `status`, `message` | NEAR AI answered an error status; `message` is its error's, or `null` |
| `Unusable` | `NearAiUnusable` | `reason` | No answer to use, e.g. "the model ran out of tokens before answering" |
