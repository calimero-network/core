use super::*;

#[test]
fn a_web_url_needs_a_scheme_and_a_host() {
    for ok in [
        "https://a",
        "http://localhost:5173/",
        "HTTPS://docs.example",
    ] {
        assert!(is_web_url(ok), "{ok}");
    }
    for bad in [
        "https://",
        "//evil.example",
        "/relative",
        "",
        "https://a\n.example",
        "vbscript:x",
        "javascript:alert(1)//",
        " https://x.example",
        "data:text/html,x",
    ] {
        assert!(!is_web_url(bad), "{bad:?}");
    }
}

#[test]
fn an_outbound_url_is_https_with_a_host_and_nothing_after_the_path() {
    for ok in [
        "https://challenges.cloudflare.com/turnstile/v0/siteverify",
        "https://api.example.com",
    ] {
        assert!(is_outbound_url(ok), "{ok}");
    }
    let long = format!("https://a.example/{}", "x".repeat(MAX_OUTBOUND_URL_BYTES));
    for bad in [
        "http://challenges.cloudflare.com/x",
        "https://",
        "https://user:pw@host.example/x",
        "https://host.example/a b",
        "https://api.example.com/v1/?key=1",
        "https://api.example.com/v1/#top",
        long.as_str(),
    ] {
        assert!(!is_outbound_url(bad), "{bad:?}");
    }
}

#[test]
fn an_outbound_prefixs_host_is_its_lowercase_authority() {
    assert_eq!(
        outbound_host("https://API.Example.com/v1/").as_deref(),
        Some("api.example.com")
    );
    assert_eq!(
        outbound_host("https://api.example.com").as_deref(),
        Some("api.example.com")
    );
    assert_eq!(outbound_host("https://api.example.com:8443/"), None);
    assert_eq!(outbound_host("http://api.example.com/"), None);
}
