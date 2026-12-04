//! Tests of a public view's path, query, value cap and refusals.

use super::*;

#[test]
fn only_a_public_views_path_is_taken_in_the_clear() {
    assert_eq!(
        public_path("/apps/a1/public/stream"),
        Some(("a1".to_owned(), "stream".to_owned()))
    );
    for other in [
        "/apps/a1/public",
        "/apps/a1/public/",
        "/apps/a1/public/x/y",
        "/apps/a1/views/x",
        "/apps/a1/files/ab/public",
        "/auth/me",
    ] {
        assert_eq!(public_path(other), None, "{other}");
    }
}

#[test]
fn an_escaped_path_is_this_routes_and_the_layer_refuses_it() {
    for escaped in ["/apps/my%20app/public/x", "/apps/a1/public/public%50arts"] {
        assert!(public_path(escaped).is_some(), "{escaped}");
    }
}

#[test]
fn the_harnesss_public_value_cap_is_this_routes() {
    assert_eq!(
        calimero_app_host::MAX_PUBLIC_VALUE_BYTES,
        MAX_PUSHED_ANSWER_BYTES
    );
}

#[test]
fn a_value_at_the_cap_is_served_and_one_byte_over_is_refused() {
    let fits = Value::String("a".repeat(MAX_PUSHED_ANSWER_BYTES - 2));
    assert_eq!(json_value(&fits).unwrap().status(), 200);
    let over = Value::String("a".repeat(MAX_PUSHED_ANSWER_BYTES - 1));
    let e = json_value(&over).unwrap_err();
    assert_eq!((e.status, e.code.as_str()), (413, "TOO_LARGE"));
    assert_eq!(refusal(e).status(), 413);
}

fn parsed(q: &str) -> Result<(Value, u64), String> {
    let uri: Uri = format!("/apps/a/public/m{q}").parse().unwrap();
    PublicViewQuery::of(&uri)
        .and_then(PublicViewQuery::parts)
        .map_err(|e| e.code)
}

#[test]
fn the_query_is_json_args_and_a_min_index_and_nothing_else() {
    let got = parsed("?args=%7B%22id%22%3A%22ab%22%7D&minIndex=7").unwrap();
    assert_eq!(got, (serde_json::json!({ "id": "ab" }), 7));
    assert_eq!(parsed("").unwrap(), (Value::Null, 0));
    for bad in [
        "?args=not-json",
        "?args=1&args=2",
        "?minIndex=x",
        "?minIndex=-1",
        "?other=1",
    ] {
        assert_eq!(parsed(bad).unwrap_err(), BAD_QUERY, "{bad}");
    }
    let long = format!("?args=%22{}%22", "a".repeat(MAX_QUERY_BYTES));
    assert_eq!(parsed(&long).unwrap_err(), BAD_QUERY);
}

#[test]
fn every_refusal_carries_the_sandbox_headers() {
    let over = Value::String("a".repeat(MAX_PUSHED_ANSWER_BYTES));
    let too_large = json_value(&over).unwrap_err();
    let too_many = ApiError::new(429, TOO_MANY_READS, "x");
    for e in [too_large, too_many, not_found(), ApiError::unavailable("x")] {
        let mut response = refusal(e);
        mark(&mut response);
        let h = response.headers();
        assert_eq!(
            h[header::CONTENT_SECURITY_POLICY],
            "sandbox; default-src 'none'"
        );
        assert_eq!(h[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    }
}

#[test]
fn a_refusal_keeps_its_status_only_where_it_says_nothing_about_the_app() {
    for (status, kept) in [
        (400, true),
        (429, true),
        (503, true),
        (404, true),
        (401, false),
    ] {
        let got = refusal(ApiError::new(status, "X", "x")).status().as_u16();
        assert_eq!(got == status, kept, "{status}");
    }
}
