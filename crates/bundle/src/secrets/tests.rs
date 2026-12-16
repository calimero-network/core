use serde_json::{json, Value};

use super::*;
use crate::test_support::manifest_json;
use crate::BundleManifest;

#[test]
fn a_binding_reads_as_a_person_would_say_it() {
    let openai = BundleSecret::header(
        "api.openai.com",
        &["/v1/"],
        "authorization",
        Some("Bearer {}"),
    );
    assert_eq!(
        openai.describe("OPENAI_API_KEY"),
        "sends OPENAI_API_KEY as the Authorization header (Bearer …) to api.openai.com under /v1/"
    );
    assert_eq!(
        BundleSecret::header("api.acme.com", &["/"], "x-api-key", None).describe("K"),
        "sends K as the X-Api-Key header to api.acme.com, any path"
    );
    assert_eq!(
        BundleSecret::body_field("challenges.cloudflare.com", &["/a", "/b"], "secret")
            .describe("TURNSTILE_SECRET"),
        "sends TURNSTILE_SECRET as the body field \"secret\" to challenges.cloudflare.com under /a, /b"
    );
}

/// A path prefix covers a path on whole segments only.
#[test]
fn a_path_prefix_covers_whole_segments_only() {
    for (prefix, path) in [
        ("/v1/charges", "/v1/charges"),
        ("/v1/charges", "/v1/charges/ch_1"),
        ("/v1/", "/v1/customers"),
        ("/", "/anything/at/all"),
    ] {
        assert!(path_covers(prefix, path), "{prefix} {path}");
    }
    for (prefix, path) in [
        ("/v1/charges", "/v1/chargesX"),
        ("/v1/charges", "/v1/charge"),
        ("/v1/charges", "/v1"),
        ("/v1/", "/v1"),
        ("/v1/charges", "/V1/charges"),
    ] {
        assert!(!path_covers(prefix, path), "{prefix} {path}");
    }
    assert!(is_secret_path("/"));
    assert!(is_secret_path("/v1/charges"));
    for bad in [
        "",
        "v1",
        "/v1?x",
        "/v1#x",
        "/v 1",
        "/v1/../admin",
        "/%2e%2e",
    ] {
        assert!(!is_secret_path(bad), "{bad:?}");
    }
}

/// Fewer paths on the same host and place is a narrowing; a wider path, another
/// place or another host is not.
#[test]
fn a_binding_narrows_only_to_paths_its_earlier_one_covered() {
    let before = BundleSecret::header("api.acme.com", &["/v1/"], "x-key", None);
    let narrower = BundleSecret::header("api.acme.com", &["/v1/charges"], "x-key", None);
    assert!(narrower.narrows(&before));
    assert!(before.narrows(&before));
    assert!(!before.narrows(&narrower));
    assert!(!BundleSecret::header("api.acme.com", &["/"], "x-key", None).narrows(&before));
    assert!(!BundleSecret::header("api.acme.com", &["/v1/"], "x-other", None).narrows(&before));
}

#[test]
fn a_format_holds_one_slot_and_nothing_else_to_fill() {
    assert!(is_secret_format("{}"));
    assert!(is_secret_format("Bearer {}"));
    assert!(is_secret_format("Token token={}, v=1"));
    for bad in [
        "",
        "Bearer",
        "{}{}",
        "{} {",
        "Bearer {}\r\n",
        "Bearer {x}",
        "é{}",
    ] {
        assert!(!is_secret_format(bad), "{bad:?}");
    }
    assert!(!is_secret_format(&format!(
        "{}{SECRET_FORMAT_SLOT}",
        "x".repeat(MAX_SECRET_FORMAT_BYTES - 1)
    )));
}

#[test]
fn a_secret_is_never_bound_to_a_header_the_node_sets_itself() {
    assert!(is_secret_header("authorization"));
    assert!(is_secret_header("x-api-key"));
    for bad in [
        "",
        "Authorization",
        "host",
        "cookie",
        "content-type",
        "content-length",
        "proxy-authorization",
        "proxy-anything",
        "x_api_key",
        "x-api-key\r",
    ] {
        assert!(!is_secret_header(bad), "{bad:?}");
    }
}

/// A manifest sending under `outbound` and declaring `secrets`.
fn with_secrets(outbound: &[&str], secrets: Value) -> BundleManifest {
    serde_json::from_value(manifest_json(
        "com.example.s",
        json!({ "outbound": outbound, "secrets": secrets }),
    ))
    .unwrap()
}

/// Whether `secrets` is refused when the manifest is read, before any check.
fn unreadable(secrets: Value) -> bool {
    serde_json::from_value::<BundleManifest>(manifest_json("p", json!({ "secrets": secrets })))
        .is_err()
}

/// A binding may say where a streamed answer from where it goes carries its text: a JSON
/// Pointer into each event's data, read back as written.
#[test]
fn a_secret_declares_where_a_streamed_answer_carries_its_text() {
    let out = ["https://api.example.com/v1/"];
    let with = |stream: Value| {
        with_secrets(
            &out,
            json!({ "K": { "host": "api.example.com", "paths": ["/v1/"],
                "header": "authorization", "stream": stream } }),
        )
    };
    for text in ["/items/0/text", "/a~1b/~0c", "/"] {
        let ok = with(json!({ "text": text }));
        assert_eq!(ok.check_secrets(), Ok(()), "{text}");
        let declared = ok.secrets.as_ref().unwrap()["K"].stream.clone();
        assert_eq!(declared.map(|s| s.text).as_deref(), Some(text));
        let again: BundleManifest =
            serde_json::from_value(serde_json::to_value(&ok).unwrap()).unwrap();
        assert_eq!(again.secrets, ok.secrets);
    }
    let long = format!("/{}", "a".repeat(MAX_STREAM_TEXT_BYTES));
    for bad in [
        "",
        "items/0",
        "/a~2",
        "/a~",
        "/a b",
        "/\u{e9}",
        long.as_str(),
    ] {
        assert_eq!(
            with(json!({ "text": bad })).check_secrets(),
            Err(SecretsError::BadStream("K".into())),
            "{bad:?}"
        );
    }
    assert!(unreadable(
        json!({ "K": { "host": "api.example.com", "paths": ["/v1/"],
        "header": "authorization", "stream": { "text": "/t", "more": 1 } } })
    ));
}

/// A binding may take its value only from the deployment (`from: "deployment"`): read back
/// as written, said in its words, and only that value; a binding without it serializes as
/// before, byte for byte, so a release that does not restrict it signs and installs alike.
#[test]
fn a_secret_may_take_its_value_only_from_the_deployment() {
    let out = ["https://api.example.com/v1/"];
    let bound = json!({ "host": "api.example.com", "paths": ["/v1/"], "header": "authorization",
        "format": "Bearer {}" });
    let mut restricted = bound.clone();
    restricted["from"] = json!("deployment");
    let ok = with_secrets(&out, json!({ "K": restricted }));
    assert_eq!(ok.check_secrets(), Ok(()));
    let k = &ok.secrets.as_ref().unwrap()["K"];
    assert_eq!(k.from, Some(SecretFrom::Deployment));
    assert!(!k.takes_instance_value());
    assert_eq!(serde_json::to_value(k).unwrap(), restricted);
    assert_eq!(
        k.describe("K"),
        "sends K as the Authorization header (Bearer …) to api.example.com under /v1/, \
         its value from the deployment or an operator, never the instance's own"
    );

    let plain = with_secrets(&out, json!({ "K": bound }));
    let k = &plain.secrets.as_ref().unwrap()["K"];
    assert!(k.takes_instance_value());
    assert_eq!(serde_json::to_value(k).unwrap(), bound, "no `from` written");
    assert_eq!(
        k.describe("K"),
        "sends K as the Authorization header (Bearer …) to api.example.com under /v1/"
    );

    for bad in [
        json!("app"),
        json!("any"),
        json!("Deployment"),
        json!(null),
        json!(1),
    ] {
        let mut b = bound.clone();
        b["from"] = bad.clone();
        // `null` reads as absent, as every optional field of a binding does.
        assert_eq!(unreadable(json!({ "K": b })), !bad.is_null(), "{bad}");
    }
}

/// Keeping or adding the restriction narrows a binding (no more sources of its value);
/// lifting it widens one, as a wider path does.
#[test]
fn lifting_the_deployment_restriction_widens_a_binding() {
    let any = BundleSecret::header("api.acme.com", &["/v1/"], "x-key", None);
    let deployment = BundleSecret {
        from: Some(SecretFrom::Deployment),
        ..any.clone()
    };
    assert!(deployment.narrows(&any), "adding it");
    assert!(deployment.narrows(&deployment), "keeping it");
    assert!(!any.narrows(&deployment), "lifting it");
}

/// A secret is a credential bound to one host the release sends to, path prefixes there
/// under its `outbound` prefixes, and one place: a header (with a format) or a body
/// field; names, counts, paths, places and descriptions are bounded, and two secrets
/// never share a place on a path.
#[test]
fn declared_secrets_are_bound_to_one_host_and_one_place() {
    let out = [
        "https://api.openai.com/v1/",
        "https://challenges.cloudflare.com/turnstile/v0/siteverify",
    ];
    let ok = with_secrets(
        &out,
        json!({
            "OPENAI_API_KEY": { "host": "api.openai.com", "paths": ["/v1/"], "header": "authorization",
                "format": "Bearer {}", "description": "OpenAI key", "required": true },
            "TURNSTILE_SECRET": { "host": "challenges.cloudflare.com", "paths": ["/turnstile/v0/siteverify"], "bodyField": "secret" },
        }),
    );
    assert_eq!(ok.check_secrets(), Ok(()));
    let secrets = ok.secrets.as_ref().unwrap();
    assert!(secrets["OPENAI_API_KEY"].required);
    assert_eq!(
        secrets["OPENAI_API_KEY"].placement(),
        Some(SecretPlacement::Header {
            name: "authorization",
            format: "Bearer {}"
        })
    );
    assert_eq!(
        secrets["TURNSTILE_SECRET"].placement(),
        Some(SecretPlacement::BodyField("secret"))
    );
    // Signed as written: it reads back the same.
    let again: BundleManifest = serde_json::from_value(serde_json::to_value(&ok).unwrap()).unwrap();
    assert_eq!(again.secrets, ok.secrets);

    let err = |secrets| with_secrets(&out, secrets).check_secrets().unwrap_err();
    let header = |h: &str| json!({ "host": "api.openai.com", "paths": ["/v1/"], "header": h });
    assert!(matches!(
        err(json!({ "K": { "host": "evil.example", "paths": ["/"], "header": "authorization" } })),
        SecretsError::HostNotDeclared { .. }
    ));
    assert!(matches!(
        err(json!({ "lower": header("authorization") })),
        SecretsError::BadName(_)
    ));
    // Exactly one place: neither, both, or a format with no header are refused.
    for no_place in [
        json!({ "host": "api.openai.com", "paths": ["/v1/"] }),
        json!({ "host": "api.openai.com", "paths": ["/v1/"], "header": "x-key", "bodyField": "key" }),
        json!({ "host": "api.openai.com", "paths": ["/v1/"], "bodyField": "key", "format": "{}" }),
    ] {
        assert!(matches!(
            err(json!({ "K": no_place })),
            SecretsError::NoPlacement(_)
        ));
    }
    for bad in [
        "Authorization",
        "cookie",
        "host",
        "proxy-x",
        "content-type",
        "",
    ] {
        assert!(
            matches!(
                err(json!({ "K": header(bad) })),
                SecretsError::BadHeader { .. }
            ),
            "{bad:?}"
        );
    }
    assert!(matches!(
        err(
            json!({ "K": { "host": "api.openai.com", "paths": ["/v1/"], "header": "authorization",
            "format": "Bearer {}{}" } })
        ),
        SecretsError::BadFormat(_)
    ));
    assert!(matches!(
        err(json!({ "K": { "host": "api.openai.com", "paths": ["/v1/"], "bodyField": "a b" } })),
        SecretsError::BadBodyField { .. }
    ));
    assert!(matches!(
        err(json!({ "A": header("x-key"), "B": header("x-key") })),
        SecretsError::SamePlace { .. }
    ));
    // The same place on one host twice only on paths neither shares.
    let on = |paths: Value| json!({ "host": "api.openai.com", "header": "x-key", "paths": paths });
    assert_eq!(
        with_secrets(
            &out,
            json!({ "A": on(json!(["/v1/a"])), "B": on(json!(["/v1/b"])) })
        )
        .check_secrets(),
        Ok(())
    );
    assert!(matches!(
        err(json!({ "A": on(json!(["/v1/"])), "B": on(json!(["/v1/b"])) })),
        SecretsError::SamePlace { .. }
    ));
    // Paths: required, bounded, well formed, and each under an `outbound` prefix.
    for bad in [
        json!([]),
        json!(["v1"]),
        json!(["/v1/../admin"]),
        json!(["/v1?x"]),
        json!((0..=MAX_SECRET_PATHS)
            .map(|i| format!("/v1/{i}"))
            .collect::<Vec<_>>()),
    ] {
        assert!(
            matches!(
                err(json!({ "K": on(bad.clone()) })),
                SecretsError::BadPaths(_)
            ),
            "{bad}"
        );
    }
    for outside in ["/", "/v2/", "/v1"] {
        assert!(
            matches!(
                err(json!({ "K": on(json!([outside])) })),
                SecretsError::PathNotDeclared { .. }
            ),
            "{outside}"
        );
    }
    assert!(
        unreadable(json!({ "K": { "host": "api.openai.com", "header": "x-key" } })),
        "paths is required"
    );
    let many: serde_json::Map<String, Value> = (0..=MAX_SECRETS)
        .map(|i| (format!("K{i}"), header(&format!("x-key-{i}"))))
        .collect();
    assert_eq!(err(Value::Object(many)), SecretsError::TooMany);
    let long = "x".repeat(MAX_SECRET_DESCRIPTION_BYTES + 1);
    assert!(matches!(
        err(
            json!({ "K": { "host": "api.openai.com", "paths": ["/v1/"], "header": "x-key",
            "description": long } })
        ),
        SecretsError::LongDescription(_)
    ));
    // The earlier shape (`hosts`, filled wherever the app wrote `{{secret:NAME}}`), or
    // an unknown key, is refused when the manifest is read.
    for refused in [
        json!({ "K": { "hosts": ["api.openai.com"] } }),
        json!({ "K": { "host": "api.openai.com", "paths": ["/v1/"], "header": "x-key", "value": "leaked" } }),
    ] {
        assert!(unreadable(refused));
    }
    // No secrets: nothing to check, and nothing written.
    let none = with_secrets(&out, Value::Null);
    assert_eq!(none.check_secrets(), Ok(()));
    assert!(serde_json::to_value(&none)
        .unwrap()
        .get("secrets")
        .is_none());
}
