use super::*;

fn file(path: &str) -> BundleArtifact {
    BundleArtifact {
        path: path.to_owned(),
        hash: "00".to_owned(),
        size: 1,
    }
}

fn frontend(paths: &[&str]) -> BundleFrontend {
    BundleFrontend {
        connect: Vec::new(),
        embed: Vec::new(),
        entry: "frontend/index.html".to_owned(),
        files: std::iter::once("frontend/index.html")
            .chain(paths.iter().copied())
            .map(file)
            .collect(),
    }
}

#[test]
fn refuses_a_path_outside_the_frontend_root_or_not_canonical() {
    for path in [
        "app.js",
        "frontend",
        "frontend/",
        "frontend/../manifest.json",
        "frontend/./app.js",
        "frontend//app.js",
        "frontend/a\\b.js",
        "/frontend/app.js",
        "./frontend/app.js",
        "frontend/a\nb.js",
        "frontend/a%2e%2e/x.js",
        "frontend/a.html#.js",
        "frontend/a?b.js",
        "frontend/a:b.js",
        "frontend/a b.js",
        "frontend/caf\u{e9}.js",
        "frontend/cafe\u{301}.js",
    ] {
        let err = frontend(&[path]).validate().unwrap_err();
        assert_eq!(err.code(), "FRONTEND_UNSAFE_PATH", "{path}");
    }
}

#[test]
fn refuses_a_path_listed_twice_in_any_ascii_case() {
    for pair in [
        ["frontend/app.js", "frontend/app.js"],
        ["frontend/App.js", "frontend/app.js"],
    ] {
        let err = frontend(&pair).validate().unwrap_err();
        assert_eq!(err.code(), "FRONTEND_DUPLICATE_PATH", "{pair:?}");
    }
}

#[test]
fn refuses_an_entry_that_is_not_html() {
    let mut fe = frontend(&["frontend/app.js"]);
    fe.entry = "frontend/app.js".to_owned();
    assert_eq!(fe.validate().unwrap_err().code(), "FRONTEND_ENTRY_NOT_HTML");
}

#[test]
fn every_error_displays_its_own_code() {
    let s = || "x".to_owned();
    for err in [
        FrontendError::UnsafePath(s()),
        FrontendError::DuplicatePath(s()),
        FrontendError::NoEntry(s()),
        FrontendError::UnsupportedType(s()),
        FrontendError::TooLarge,
        FrontendError::SizeMismatch {
            path: s(),
            declared: 1,
            actual: 2,
        },
        FrontendError::HashMismatch(s()),
        FrontendError::RemoteResource {
            path: s(),
            url: s(),
        },
        FrontendError::Base(s()),
        FrontendError::InvalidHtml(s()),
        FrontendError::EscapingUrl {
            path: s(),
            url: s(),
        },
        FrontendError::InlineScript {
            path: s(),
            what: s(),
        },
        FrontendError::EntryNotHtml(s()),
        FrontendError::MissingFile(s()),
        FrontendError::BadConnect(s()),
        FrontendError::TooManyConnect,
        FrontendError::BadEmbed(s()),
        FrontendError::TooManyEmbed,
        FrontendError::EmbedMatchesNothing(s()),
    ] {
        assert!(
            err.to_string().starts_with(&format!("[{}]", err.code())),
            "{err}"
        );
    }
}

#[test]
fn refuses_an_entry_that_is_not_a_listed_file() {
    let mut fe = frontend(&[]);
    fe.entry = "frontend/missing.html".to_owned();
    assert_eq!(fe.validate().unwrap_err().code(), "FRONTEND_NO_ENTRY");
}

#[test]
fn refuses_a_file_type_the_node_will_not_serve() {
    for path in ["frontend/app.js.map", "frontend/run.sh", "frontend/LICENSE"] {
        let err = frontend(&[path]).validate().unwrap_err();
        assert_eq!(err.code(), "FRONTEND_UNSUPPORTED_TYPE", "{path}");
    }
}

#[test]
fn refuses_files_whose_declared_sizes_exceed_the_cap() {
    let mut fe = frontend(&["frontend/a.js", "frontend/b.js"]);
    fe.files[1].size = 16 * 1024 * 1024;
    fe.files[2].size = 16 * 1024 * 1024;
    assert_eq!(fe.validate().unwrap_err().code(), "FRONTEND_TOO_LARGE");

    fe.files[2].size = u64::MAX;
    assert_eq!(fe.validate().unwrap_err().code(), "FRONTEND_TOO_LARGE");
}

#[test]
fn mime_types_are_looked_up_case_insensitively() {
    assert_eq!(
        mime_type("frontend/INDEX.HTML"),
        Some("text/html; charset=utf-8")
    );
    assert_eq!(
        mime_type("frontend/a.mjs"),
        Some("text/javascript; charset=utf-8")
    );
    assert_eq!(mime_type("frontend/a.map"), None);
    assert_eq!(mime_type("frontend/a.webm"), Some("video/webm"));
    assert_eq!(mime_type("frontend/a.XML"), Some("application/xml"));
}

fn declared(path: &str, bytes: &[u8]) -> BundleArtifact {
    BundleArtifact {
        path: path.to_owned(),
        hash: hex::encode(Sha256::digest(bytes)),
        size: bytes.len() as u64,
    }
}

#[test]
fn verify_refuses_bytes_that_differ_from_the_manifest() {
    let mut art = declared("frontend/app.js", b"console.log(1)");
    verify_frontend_file(&art, b"console.log(1)").unwrap();

    let err = verify_frontend_file(&art, b"console.log(2)").unwrap_err();
    assert_eq!(err.code(), "FRONTEND_HASH_MISMATCH");

    art.size = 3;
    let err = verify_frontend_file(&art, b"console.log(1)").unwrap_err();
    assert_eq!(err.code(), "FRONTEND_SIZE_MISMATCH");
}

#[test]
fn accepts_a_well_formed_frontend() {
    frontend(&[
        "frontend/assets/app.js",
        "frontend/style.css",
        "frontend/clip.webm",
        "frontend/feed.xml",
    ])
    .validate()
    .unwrap();
}

#[cfg(feature = "html")]
#[test]
fn install_verification_does_not_read_the_html() {
    let html = br#"<script src="https://cdn.example/x.js"></script><body onload="x()">"#;
    verify_frontend_file(&declared("frontend/index.html", html), html).unwrap();
    let err = crate::check_frontend_html("frontend/index.html", html).unwrap_err();
    assert_eq!(err.code(), "FRONTEND_REMOTE_RESOURCE");
}

#[test]
fn connect_takes_https_dns_names_and_a_leading_wildcard_only() {
    for ok in [
        "https://models.example.com",
        "https://*.cdn.example.net",
        "https://cdn.us-1.example.net",
        "https://a1.example.com",
    ] {
        assert!(is_connect_origin(ok), "{ok}");
    }
    for bad in [
        "http://models.example.com",
        "https://models.example.com/",
        "https://models.example.com/api",
        "https://models.example.com:443",
        "https://Models.Example.com",
        "https://co",
        "https://*",
        "https://*.co",
        "https://a.*.co",
        "https://user@host.co",
        "https://-a.co",
        "https://a.co; script-src *",
        "https://a.co 'unsafe-eval'",
        "https://a.co,b.co",
        "https://10.0.0.1",
        "https://*.168.1.1",
        "'self'",
        "*",
        "",
    ] {
        assert!(!is_connect_origin(bad), "{bad}");
    }
}

#[test]
fn connect_is_bounded_and_refuses_a_bad_or_repeated_origin() {
    let mut fe = frontend(&[]);
    fe.connect = vec![
        "https://models.example.com".into(),
        "https://*.cdn.example.net".into(),
    ];
    fe.validate().unwrap();

    fe.connect = vec!["https://a.co; script-src *".into()];
    assert_eq!(fe.validate().unwrap_err().code(), "FRONTEND_BAD_CONNECT");

    fe.connect = vec!["https://a.co".into(), "https://a.co".into()];
    assert_eq!(fe.validate().unwrap_err().code(), "FRONTEND_BAD_CONNECT");

    fe.connect = (0..=MAX_FRONTEND_CONNECT)
        .map(|i| format!("https://h{i}.example.com"))
        .collect();
    assert_eq!(
        fe.validate().unwrap_err().code(),
        "FRONTEND_TOO_MANY_CONNECT"
    );
}

#[test]
fn a_manifest_without_connect_or_embed_reads_and_writes_as_before() {
    let fe: BundleFrontend = serde_json::from_str(
        r#"{"entry":"frontend/index.html","files":[{"path":"frontend/index.html","hash":"00","size":1}]}"#,
    )
    .unwrap();
    assert!(fe.connect.is_empty() && fe.embed.is_empty());
    let written = serde_json::to_string(&fe).unwrap();
    assert!(
        !written.contains("connect") && !written.contains("embed"),
        "{written}"
    );
}

#[test]
fn embed_patterns_are_relative_paths_with_a_trailing_star_only() {
    for ok in [
        "book.html",
        "widget/*",
        "a/b/c.html",
        "*",
        "w-1/v_2.0/*",
        "@x/~y+z.js",
    ] {
        assert!(is_embed_pattern(ok), "{ok}");
    }
    let long = format!("{}.html", "a".repeat(MAX_EMBED_PATTERN_BYTES));
    for bad in [
        "",
        "/book.html",
        "widget/",
        "widget//a.html",
        "../index.html",
        "widget/../index.html",
        "./book.html",
        "widget\\a.html",
        "widget/*.html",
        "wid*",
        "*/a.html",
        "widget/**",
        "a b.html",
        "a'b.html",
        "a;b.html",
        "caf\u{e9}.html",
        long.as_str(),
    ] {
        assert!(!is_embed_pattern(bad), "{bad}");
    }
}

#[test]
fn a_star_names_every_file_under_its_folder_at_any_depth() {
    assert!(embed_matches("book.html", "book.html"));
    assert!(!embed_matches("book.html", "Book.html"));
    assert!(!embed_matches("book.html", "x/book.html"));
    assert!(embed_matches("widget/*", "widget/index.html"));
    assert!(embed_matches("widget/*", "widget/deep/er.html"));
    assert!(!embed_matches("widget/*", "widget"));
    assert!(!embed_matches("widget/*", "widgets/index.html"));
    assert!(!embed_matches("widget/*", "index.html"));
    assert!(embed_matches("*", "index.html"));
    assert!(embed_matches("*", "a/b.html"));
}

#[test]
fn embed_is_bounded_and_refuses_a_bad_repeated_or_unmatched_pattern() {
    let mut fe = frontend(&["frontend/book.html", "frontend/widget/index.html"]);
    fe.embed = vec!["book.html".into(), "widget/*".into()];
    fe.validate().unwrap();

    fe.embed = vec!["/book.html".into()];
    assert_eq!(fe.validate().unwrap_err().code(), "FRONTEND_BAD_EMBED");

    fe.embed = vec!["book.html".into(), "book.html".into()];
    assert_eq!(fe.validate().unwrap_err().code(), "FRONTEND_BAD_EMBED");

    for unmatched in ["missing.html", "other/*", "frontend/book.html"] {
        fe.embed = vec![unmatched.into()];
        assert_eq!(
            fe.validate().unwrap_err().code(),
            "FRONTEND_EMBED_MATCHES_NOTHING",
            "{unmatched}"
        );
    }

    fe.embed = (0..=MAX_FRONTEND_EMBED).map(|_| "*".to_owned()).collect();
    assert_eq!(fe.validate().unwrap_err().code(), "FRONTEND_TOO_MANY_EMBED");
}
