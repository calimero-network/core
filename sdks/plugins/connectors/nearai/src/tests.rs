use serde_json::{json, Value};

use super::*;

const MODEL: &str = "Qwen/Qwen3.8-27B";

/// A chat completion as NEAR AI answers one, extras included: a reasoning model's
/// `reasoning_content`, `logprobs`, `matched_stop`, a model id other than the one asked for.
fn completion(message: Value, finish_reason: &str) -> Vec<u8> {
    let mut message = message;
    message["reasoning_content"] = json!("Let me think about this.");
    message["annotations"] = json!(null);
    json!({
        "id": "chatcmpl-1",
        "object": "chat.completion",
        "created": 1_764_200_000,
        "model": "qwen/qwen3.8-27b-fp8",
        "choices": [{
            "index": 0,
            "message": message,
            "logprobs": null,
            "finish_reason": finish_reason,
            "matched_stop": 151_645
        }],
        "usage": {
            "prompt_tokens": 12,
            "completion_tokens": 30,
            "total_tokens": 42,
            "reasoning_tokens": 25,
            "prompt_tokens_details": { "cached_tokens": 0 },
            "completion_tokens_details": { "reasoning_tokens": 25 }
        }
    })
    .to_string()
    .into_bytes()
}

fn assistant(content: Value) -> Value {
    json!({ "role": "assistant", "content": content })
}

fn usage() -> Usage {
    Usage {
        prompt_tokens: 12,
        completion_tokens: 30,
        total_tokens: 42,
    }
}

fn prompt(value: Value) -> Prompt {
    serde_json::from_value(value).expect("a prompt")
}

fn ask(text: &str) -> Prompt {
    prompt(json!({
        "model": MODEL, "max_tokens": 512, "messages": [{ "role": "user", "content": text }]
    }))
}

fn body_of(request: &Request) -> Value {
    serde_json::from_slice(&request.body).expect("a JSON body")
}

fn unusable(reason: &str) -> Error {
    Error::Unusable {
        reason: reason.into(),
    }
}

fn ticket_tool() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": "create_ticket",
            "description": "Open a support ticket",
            "parameters": {
                "type": "object",
                "properties": {
                    "title": { "type": "string", "maxLength": 80 },
                    "urgency": { "type": "number", "maximum": 0.5 }
                },
                "required": ["title"],
                "additionalProperties": false
            }
        }
    })
}

fn ticket_call() -> Value {
    json!({
        "id": "call_b5dc0567f4334ffea914c322",
        "type": "function",
        "function": { "name": "create_ticket", "arguments": "{\"title\": \"printer broken\"}" }
    })
}

#[test]
fn a_prompt_is_posted_as_json_with_a_retry_key_and_no_api_key() {
    let request = http_request(&ask("Capital of France?"), "run-7");
    assert_eq!(request.method, "POST");
    assert_eq!(request.url, ENDPOINT);
    let names: Vec<&str> = request.headers.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["content-type", "idempotency-key"]);
    assert_eq!(
        body_of(&request),
        json!({
            "model": MODEL,
            "max_tokens": 512,
            "messages": [{ "role": "user", "content": "Capital of France?" }]
        })
    );
}

#[test]
fn temperature_and_tools_go_out_only_when_set() {
    let mut p = ask("hi");
    p.temperature = Some(0.2);
    let body = body_of(&http_request(&p, "k"));
    assert_eq!(body["temperature"], json!(0.2));
    assert!(body.get("tools").is_none() && body.get("tool_choice").is_none());
}

#[test]
fn tools_and_a_tool_follow_up_go_out_byte_for_byte() {
    let messages = json!([
        { "role": "system", "content": "You file tickets." },
        { "role": "user", "content": "The printer is broken" },
        { "role": "assistant", "content": null, "tool_calls": [ticket_call()] },
        { "role": "tool", "tool_call_id": "call_b5dc0567f4334ffea914c322", "content": "{\"ticket\": 42}" }
    ]);
    for choice in [
        json!("auto"),
        json!("none"),
        json!("required"),
        json!({ "type": "function", "function": { "name": "create_ticket" } }),
    ] {
        let p = prompt(json!({
            "model": MODEL, "max_tokens": 512, "messages": messages,
            "tools": [ticket_tool()], "tool_choice": choice
        }));
        let request = http_request(&p, "k");
        let body = body_of(&request);
        assert_eq!(body["messages"], messages);
        assert_eq!(body["tools"], json!([ticket_tool()]));
        assert_eq!(body["tool_choice"], choice);
        // Integers stay integers in a schema.
        let text = String::from_utf8(request.body).expect("utf-8");
        assert!(text.contains("\"maxLength\":80,"), "{text}");
    }
}

#[test]
fn a_plain_answer_keeps_the_message_and_drops_near_ais_extras() {
    let got = answer(200, &completion(assistant(json!("\n\nParis.")), "stop"));
    assert_eq!(
        got,
        Ok(Answer {
            message: Message::Assistant {
                content: Some("\n\nParis.".into()),
                tool_calls: None,
            },
            finish_reason: "stop".into(),
            usage: usage(),
        })
    );
}

#[test]
fn a_tool_call_comes_back_as_the_next_requests_assistant_message() {
    let message = json!({ "role": "assistant", "content": null, "tool_calls": [ticket_call()] });
    let got = answer(200, &completion(message.clone(), "tool_calls")).expect("an answer");
    assert_eq!(got.finish_reason, "tool_calls");
    assert_eq!(serde_json::to_value(&got.message).expect("json"), message);
    // Straight into the follow-up's messages.
    let mut follow_up = ask("The printer is broken");
    follow_up.messages.push(got.message);
    assert_eq!(
        body_of(&http_request(&follow_up, "k"))["messages"][1],
        message
    );
}

#[test]
fn an_empty_answer_says_why() {
    for (content, finish, why) in [
        (
            json!(null),
            "length",
            "the model ran out of tokens before answering",
        ),
        (
            json!("\n\n"),
            "length",
            "the model ran out of tokens before answering",
        ),
        (
            json!(""),
            "content_filter",
            "the model answered nothing (finish_reason: content_filter)",
        ),
    ] {
        assert_eq!(
            answer(200, &completion(assistant(content), finish)),
            Err(unusable(why))
        );
    }
}

#[test]
fn an_error_status_carries_near_ais_message() {
    let body = json!({ "error": {
        "message": "temperature is not supported by this model",
        "type": "BadRequestError", "param": "temperature", "code": 400
    } });
    let e = answer(400, body.to_string().as_bytes()).expect_err("an error");
    assert_eq!(
        e,
        Error::Status {
            status: 400,
            message: Some("temperature is not supported by this model".into()),
        }
    );
    assert_eq!(
        e.to_string(),
        "NEAR AI answered 400: temperature is not supported by this model"
    );
    let e = answer(503, b"overloaded").expect_err("an error");
    assert_eq!(
        e,
        Error::Status {
            status: 503,
            message: None
        }
    );
    assert_eq!(e.to_string(), "NEAR AI answered 503");
}

#[test]
fn a_reply_that_is_no_chat_completion_is_unusable() {
    let no_choices = json!({
        "choices": [], "usage": { "prompt_tokens": 1, "completion_tokens": 0, "total_tokens": 1 }
    });
    assert_eq!(
        answer(200, no_choices.to_string().as_bytes()),
        Err(unusable("NEAR AI's answer has no choices"))
    );
    assert_eq!(
        answer(200, b"<html>bad gateway</html>"),
        Err(unusable(
            "NEAR AI's answer is not a chat completion: expected value at line 1 column 1"
        ))
    );
}

#[test]
fn an_error_reaches_the_app_as_a_typed_code() {
    let cases = [
        (
            Error::NotSent {
                reason: "host not approved".into(),
            },
            "NearAiNotSent",
            json!({ "reason": "host not approved" }),
        ),
        (
            Error::Status {
                status: 429,
                message: Some("slow down".into()),
            },
            "NearAiStatus",
            json!({ "status": 429, "message": "slow down" }),
        ),
        (
            unusable("the model ran out of tokens before answering"),
            "NearAiUnusable",
            json!({ "reason": "the model ran out of tokens before answering" }),
        ),
    ];
    for (e, code, fields) in cases {
        assert_eq!(AppError::from(e), AppError::with_fields(code, fields));
    }
}

fn retry_key(prompt: &Prompt, scope: &str) -> String {
    let request = http_request(prompt, scope);
    let (_, key) = request
        .headers
        .iter()
        .find(|(n, _)| n == "idempotency-key")
        .expect("a retry key");
    key.clone()
}

#[test]
fn the_retry_key_is_stable_per_request_and_differs_across_apps_and_prompts() {
    let paris = ask("Capital of France?");
    let rome = ask("Capital of Italy?");
    let key = retry_key(&paris, "app-1\0a.2.3.0");
    assert_eq!(
        key,
        retry_key(&paris, "app-1\0a.2.3.0"),
        "a retry sends the same key"
    );
    assert_ne!(
        key,
        retry_key(&rome, "app-1\0a.2.3.0"),
        "a second prompt in one action"
    );
    assert_ne!(
        key,
        retry_key(&paris, "app-2\0a.2.3.0"),
        "another app at the same log position"
    );
    assert!(
        !key.contains("a.2.3.0"),
        "the log position is not sent as is"
    );
}

/// `message` as NEAR AI streams it: a role chunk, reasoning, the content three characters
/// at a time, each tool call's arguments in pieces, then `finish_reason`, usage and `[DONE]`.
fn streamed(message: &Value, finish_reason: &str) -> Vec<u8> {
    let event = |choices: Value, usage: Value| {
        let chunk = json!({
            "id": "chatcmpl-1", "object": "chat.completion.chunk", "created": 1_764_200_000,
            "model": "qwen/qwen3.8-27b-fp8", "choices": choices, "usage": usage
        });
        format!("data: {chunk}\n\n")
    };
    let delta = |delta: Value| {
        event(
            json!([{ "index": 0, "delta": delta, "finish_reason": null }]),
            Value::Null,
        )
    };
    let mut out = delta(json!({ "role": "assistant", "content": "" }));
    out += &delta(json!({ "reasoning_content": "Let me think about this." }));
    let content: Vec<char> = message["content"]
        .as_str()
        .unwrap_or_default()
        .chars()
        .collect();
    for piece in content.chunks(3) {
        out += &delta(json!({ "content": piece.iter().collect::<String>() }));
    }
    for (index, call) in message["tool_calls"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        out += &delta(json!({ "tool_calls": [{
            "index": index, "id": call["id"], "type": "function",
            "function": { "name": call["function"]["name"], "arguments": "" }
        }] }));
        let arguments: Vec<char> = call["function"]["arguments"]
            .as_str()
            .unwrap()
            .chars()
            .collect();
        for piece in arguments.chunks(5) {
            out += &delta(json!({ "tool_calls": [{
                "index": index, "function": { "arguments": piece.iter().collect::<String>() }
            }] }));
        }
    }
    out += &event(
        json!([{ "index": 0, "delta": {}, "finish_reason": finish_reason }]),
        Value::Null,
    );
    out += &event(
        json!([]),
        json!({ "prompt_tokens": 12, "completion_tokens": 30, "total_tokens": 42 }),
    );
    (out + "data: [DONE]\n\n").into_bytes()
}

/// The JSON Pointer this crate's `Cargo.toml` signs into the key's binding.
fn declared_text() -> String {
    let manifest: toml::Value =
        toml::from_str(include_str!("../Cargo.toml")).expect("the crate's Cargo.toml");
    manifest["package"]["metadata"]["calimero"]["connector"]["secrets"]["NEAR_AI_API_KEY"]["stream"]
        ["text"]
        .as_str()
        .expect("the binding declares stream.text")
        .to_owned()
}

/// `stream` as the node answers it to a run whose request carried `secrets`.
fn through_the_node(stream: &[u8], secrets: &[&str]) -> Vec<u8> {
    calimero_outbound::read_event_stream(stream, Some(&declared_text()), secrets)
        .expect("a stream the node reads")
}

#[test]
fn a_streamed_request_asks_for_a_stream_with_its_usage() {
    let request = streamed_request(http_request(&ask("Capital of France?"), "run-7"));
    let headers: Vec<(&str, &str)> = request
        .headers
        .iter()
        .map(|(n, v)| (n.as_str(), v.as_str()))
        .collect();
    assert_eq!(headers[0].0, "content-type");
    assert_eq!(headers[2], ("calimero-stream", "sse"));
    let body = body_of(&request);
    assert_eq!(body["stream"], json!(true));
    assert_eq!(body["stream_options"], json!({ "include_usage": true }));
    assert_eq!(body["messages"][0]["content"], "Capital of France?");
}

#[test]
fn a_streamed_answer_is_the_answer_a_whole_one_is() {
    let tool_only = json!({ "role": "assistant", "content": null, "tool_calls": [ticket_call()] });
    for (message, finish_reason) in [
        (assistant(json!("Paris is the capital of France.")), "stop"),
        (tool_only, "tool_calls"),
        (assistant(json!(null)), "length"),
    ] {
        let events = through_the_node(&streamed(&message, finish_reason), &[]);
        assert_eq!(
            streamed_answer(200, &events),
            answer(200, &completion(message.clone(), finish_reason)),
            "{message}"
        );
    }
}

#[test]
fn a_key_echoed_across_deltas_reaches_the_app_redacted() {
    let key = "sk-near-0123456789abcdef";
    let message = assistant(json!(format!("Your key is {key}, keep it safe.")));
    let events = through_the_node(&streamed(&message, "stop"), &[key]);
    let Ok(Answer {
        message: Message::Assistant { content, .. },
        ..
    }) = streamed_answer(200, &events)
    else {
        panic!("an answer");
    };
    assert_eq!(
        content.as_deref(),
        Some("Your key is [redacted], keep it safe.")
    );
}

#[test]
fn an_error_mid_stream_reaches_the_app_as_an_error_status() {
    for (kind, status) in [
        ("rate_limit_exceeded", 429),
        ("invalid_request_error", 400),
        ("server_error", 502),
    ] {
        let stream = format!(
            "data: {}\n\ndata: {}\n\n",
            json!({ "choices": [{ "index": 0, "delta": { "content": "par" } }] }),
            json!({ "error": { "message": "Rate limit exceeded", "type": kind } }),
        );
        assert_eq!(
            streamed_answer(200, &through_the_node(stream.as_bytes(), &[])),
            Err(Error::Status {
                status,
                message: Some("Rate limit exceeded".into())
            })
        );
    }
}

#[test]
fn a_stream_cut_short_or_not_of_chunks_is_unusable_and_an_error_status_reads_as_whole() {
    let whole = streamed(&assistant(json!("hi")), "stop");
    let cut = &whole[..whole.len() - "data: [DONE]\n\n".len()];
    assert_eq!(
        streamed_answer(200, cut),
        Err(unusable("NEAR AI's stream ended before [DONE]"))
    );
    assert!(matches!(
        streamed_answer(200, b"data: [1]\n\n"),
        Err(Error::Unusable { reason }) if reason.contains("not a chunk")
    ));
    assert_eq!(
        streamed_answer(401, br#"{"error":{"message":"bad key"}}"#),
        Err(Error::Status {
            status: 401,
            message: Some("bad key".into())
        })
    );
}

#[test]
fn a_models_unit_is_lowercased_with_other_bytes_replaced_and_cut_to_the_hosts_cap() {
    assert_eq!(
        unit(TOKENS_IN, "Qwen/Qwen3.8-27B"),
        "tokens_in:qwen/qwen3.8-27b"
    );
    assert_eq!(unit(TOKENS_OUT, "a b@ć"), "tokens_out:a_b__");
    let long = unit(TOKENS_IN, &"M".repeat(500));
    assert_eq!(long.len(), env::MAX_USAGE_UNIT_BYTES);
    assert!(long.bytes().skip(10).all(|b| b == b'm'), "{long}");
}

// ── transcriptions ─────────────────────────────────────────────────────────

const SPEECH: &str = "openai/whisper-large-v3";

fn speech(bytes: &[u8], mime: &str) -> Audio {
    Audio {
        model: SPEECH.into(),
        mime: mime.into(),
        bytes: bytes.to_vec(),
        language: Some("en".into()),
    }
}

#[test]
fn audio_is_posted_as_a_form_with_a_stable_boundary_and_no_api_key() {
    let audio = speech(b"OggS\x00fake", "audio/ogg");
    let request = transcription_request(&audio, "run-7").expect("a request");
    assert_eq!(request.method, "POST");
    assert_eq!(request.url, TRANSCRIPTIONS_ENDPOINT);
    let names: Vec<&str> = request.headers.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["content-type", "idempotency-key"]);
    let content_type = &request.headers[0].1;
    let boundary = content_type
        .strip_prefix("multipart/form-data; boundary=")
        .expect("a form");
    let body = String::from_utf8_lossy(&request.body);
    for (name, value) in [
        ("model", SPEECH),
        ("response_format", "verbose_json"),
        ("timestamp_granularities[]", "segment"),
        ("language", "en"),
    ] {
        assert!(
            body.contains(&format!(
                "--{boundary}\r\ncontent-disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            )),
            "{name} in {body}"
        );
    }
    assert!(body
        .contains("name=\"file\"; filename=\"file.ogg\"\r\ncontent-type: audio/ogg\r\n\r\nOggS"));
    assert!(body.ends_with(&format!("\r\n--{boundary}--\r\n")));
    // A retry sends the same bytes; another app or audio, other ones.
    let again = transcription_request(&audio, "run-7").expect("a request");
    assert_eq!(again.body, request.body);
    let other = transcription_request(&audio, "run-8").expect("a request");
    assert_ne!(other.headers[1].1, request.headers[1].1);
}

#[test]
fn audio_that_is_empty_too_large_or_of_another_type_is_not_sent() {
    let empty = transcription_request(&speech(b"", "audio/ogg"), "s").expect_err("refused");
    assert_eq!(empty, unusable("the file is empty"));
    let big = vec![0_u8; MAX_AUDIO_BYTES + 1];
    let e = transcription_request(&speech(&big, "audio/webm"), "s").expect_err("refused");
    assert!(matches!(e, Error::Unusable { ref reason } if reason.contains("more than")));
    let e = transcription_request(&speech(b"x", "video/mp4"), "s").expect_err("refused");
    assert_eq!(e, unusable("a file of type video/mp4 is not taken"));
}

#[test]
fn a_transcription_keeps_its_segments_and_length() {
    let body = json!({
        "text": " So the plan for today. ",
        "language": "english",
        "duration": 7.5,
        "segments": [
            { "id": 0, "start": 0.0, "end": 3.2, "text": " So the plan", "avg_logprob": -0.2 },
            { "id": 1, "start": 3.2, "end": 7.5, "text": " for today. " },
            { "id": 2, "start": 7.5, "end": 7.5, "text": "  " }
        ]
    });
    let t = transcript(200, body.to_string().as_bytes()).expect("a transcript");
    assert_eq!(
        t,
        Transcript {
            text: "So the plan for today.".into(),
            segments: vec![
                Segment {
                    start: 0.0,
                    end: 3.2,
                    text: "So the plan".into()
                },
                Segment {
                    start: 3.2,
                    end: 7.5,
                    text: "for today.".into()
                },
            ],
            duration: 7.5,
        }
    );
    let e = transcript(413, br#"{"error":{"message":"file too large"}}"#).expect_err("an error");
    assert_eq!(
        e,
        Error::Status {
            status: 413,
            message: Some("file too large".into())
        }
    );
    let e = transcript(200, b"{}").expect_err("unusable");
    assert!(matches!(e, Error::Unusable { .. }));
}

#[test]
fn the_key_is_bound_to_the_transcriptions_endpoint_too() {
    let manifest: toml::Value =
        toml::from_str(include_str!("../Cargo.toml")).expect("the crate's Cargo.toml");
    let connector = &manifest["package"]["metadata"]["calimero"]["connector"];
    let outbound: Vec<&str> = connector["outbound"]
        .as_array()
        .expect("outbound")
        .iter()
        .filter_map(toml::Value::as_str)
        .collect();
    assert_eq!(outbound, [ENDPOINT, TRANSCRIPTIONS_ENDPOINT]);
    let paths: Vec<&str> = connector["secrets"]["NEAR_AI_API_KEY"]["paths"]
        .as_array()
        .expect("paths")
        .iter()
        .filter_map(toml::Value::as_str)
        .collect();
    assert_eq!(paths, ["/v1/chat/completions", "/v1/audio/transcriptions"]);
}

#[test]
fn a_model_or_language_that_could_change_the_form_is_not_sent() {
    let mut audio = speech(b"OggS", "audio/ogg");
    audio.model = "openai/whisper\r\n--x\r\ncontent-disposition: form-data; name=\"model\"".into();
    let e = transcription_request(&audio, "s").expect_err("refused");
    assert_eq!(e, unusable("the model is not a model id"));
    audio.model = "x".repeat(MAX_MODEL_BYTES + 1);
    assert!(transcription_request(&audio, "s").is_err());
    let mut audio = speech(b"OggS", "audio/ogg");
    for bad in ["EN", "e", "engl", "en\r\n", "e\"n"] {
        audio.language = Some(bad.into());
        let e = transcription_request(&audio, "s").expect_err("refused");
        assert_eq!(
            e,
            unusable("the language is not a 2 or 3 letter code"),
            "{bad:?}"
        );
    }
    audio.language = Some(String::new());
    let request = transcription_request(&audio, "s").expect("no language: the model detects it");
    assert!(!String::from_utf8_lossy(&request.body).contains("name=\"language\""));
}

#[test]
fn the_largest_piece_fits_the_nodes_outbound_body() {
    let audio = Audio {
        model: "m".repeat(MAX_MODEL_BYTES),
        mime: "audio/webm".into(),
        bytes: vec![0; MAX_AUDIO_BYTES],
        language: Some("eng".into()),
    };
    let request = transcription_request(&audio, "a scope").expect("a request");
    assert!(
        request.body.len() <= calimero_primitives::outbound::MAX_REQUEST_BODY,
        "{} bytes",
        request.body.len()
    );
}

#[test]
fn times_that_are_not_numbers_or_out_of_range_are_dropped_or_bounded() {
    // serde_json reads no NaN, so a huge or negative number stands in for a broken reply.
    let body = json!({
        "text": "a b",
        "duration": 1e300,
        "segments": [
            { "start": -5.0, "end": 2.0, "text": "a" },
            { "start": 3.0, "end": 1.0, "text": "b" }
        ]
    });
    let t = transcript(200, body.to_string().as_bytes()).expect("a transcript");
    assert_eq!(t.duration, MAX_PIECE_SECS);
    assert_eq!(
        t.segments,
        vec![
            Segment {
                start: 0.0,
                end: 2.0,
                text: "a".into()
            },
            Segment {
                start: 3.0,
                end: 3.0,
                text: "b".into()
            },
        ]
    );
}

#[test]
fn any_file_goes_out_with_its_fields_first_and_a_boundary_it_lacks() {
    const DOCS: FileEndpoint = FileEndpoint {
        url: "https://docs.example/v1/read",
        types: &[("application/pdf", "pdf")],
        max_bytes: 1024,
    };
    // A file that carries what a form field looks like, for the boundary it would get first.
    let mut bytes = b"%PDF-1.7 ".to_vec();
    let first = file_request(
        &DOCS,
        &[],
        &File {
            mime: "application/pdf",
            bytes: b"x",
        },
        "s",
    )
    .expect("a request");
    let first = first.headers[0]
        .1
        .trim_start_matches("multipart/form-data; boundary=")
        .to_owned();
    bytes.extend_from_slice(
        format!("\r\n--{first}\r\ncontent-disposition: form-data; name=\"model\"\r\n\r\nx\r\n")
            .as_bytes(),
    );
    let file = File {
        mime: "application/pdf",
        bytes: &bytes,
    };
    let request = file_request(&DOCS, &[("purpose", "read")], &file, "s").expect("a request");
    assert_eq!(request.url, "https://docs.example/v1/read");
    let boundary = request.headers[0]
        .1
        .trim_start_matches("multipart/form-data; boundary=");
    let marker = format!("--{boundary}");
    assert!(!bytes.windows(marker.len()).any(|w| w == marker.as_bytes()));
    let body = String::from_utf8_lossy(&request.body);
    let field = body.find("name=\"purpose\"").expect("the field");
    let pdf = body.find("%PDF").expect("the file");
    assert!(field < pdf, "fields come before the file");
    assert!(body.contains("filename=\"file.pdf\"\r\ncontent-type: application/pdf"));
    // Field names and values that could end a field are refused; so is a type it does not take.
    for fields in [
        [("purpose\r\n", "read")],
        [("purpose", "a\"b")],
        [("purpose", "a\r\nb")],
    ] {
        assert!(
            file_request(&DOCS, &fields, &file, "s").is_err(),
            "{fields:?}"
        );
    }
    let png = File {
        mime: "image/png",
        bytes: b"x",
    };
    assert_eq!(
        file_request(&DOCS, &[], &png, "s").expect_err("refused"),
        unusable("a file of type image/png is not taken")
    );
}
