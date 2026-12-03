use super::*;

fn html_check(html: &str) -> Result<(), FrontendError> {
    check_frontend_html("frontend/index.html", html.as_bytes())
}

#[test]
fn refuses_html_that_loads_code_from_outside_the_bundle() {
    for tag in [
        r#"<script src="https://cdn.example/x.js"></script>"#,
        r#"<SCRIPT SRC="//cdn.example/x.js"></SCRIPT>"#,
        r#"<script src="\\cdn.example/x.js"></script>"#,
        r#"<script src="  http://cdn.example/x.js"></script>"#,
        "<script src=\"ht\ttps://cdn.example/x.js\"></script>",
        r#"<script src="h&#116;tps://cdn.example/x.js"></script>"#,
        r#"<script src="data:text/javascript,alert(1)"></script>"#,
        r#"<link rel="modulepreload" href="data:text/javascript,1">"#,
        r#"<link rel="preload" as="script" href="data:text/javascript,1">"#,
        r#"<link rel="modulepreload" href="https://cdn.example/x.js">"#,
        r#"<link rel="preload stylesheet" as="script" href="https://cdn.example/x.js">"#,
        r#"<link rel="stylesheet" href="https://fonts.googleapis.com/css">"#,
        r#"<img src="https://cdn.example/a.png">"#,
        r#"<img srcset="a.png 1x, https://cdn.example/b.png 2x">"#,
        r#"<video poster="//cdn.example/p.png"></video>"#,
        r#"<iframe src="http://cdn.example/"></iframe>"#,
        r#"<svg><script href="https://cdn.example/x.js"></script></svg>"#,
        r#"<svg><script xlink:href="https://cdn.example/x.js"></script></svg>"#,
    ] {
        let err = html_check(&format!("<!doctype html><head>{tag}</head>")).unwrap_err();
        assert_eq!(err.code(), "FRONTEND_REMOTE_RESOURCE", "{tag}");
    }
}

#[test]
fn refuses_urls_that_leave_the_bundle_folder() {
    for url in [
        "/assets/app.js",
        " /assets/app.js",
        "\\assets/app.js",
        "../app.js",
        "./../app.js",
        "a/../../app.js",
        "%2e%2e/app.js",
        "a/%2E%2e/../app.js",
        "a\\..\\..\\x.js",
    ] {
        let tag = format!(r#"<script src="{url}"></script>"#);
        let err = html_check(&tag).unwrap_err();
        assert_eq!(err.code(), "FRONTEND_ESCAPING_URL", "{url}");
    }
    for tag in [
        r#"<link rel="modulepreload" href="/c.js">"#,
        r#"<link rel="icon" href="/vite.svg">"#,
        r#"<img src="/a.png">"#,
        r#"<img srcset="a.png 1x, /b.png 2x">"#,
        r#"<video poster="../../p.png"></video>"#,
    ] {
        let err = html_check(tag).unwrap_err();
        assert_eq!(err.code(), "FRONTEND_ESCAPING_URL", "{tag}");
    }
}

#[test]
fn refuses_any_base_element() {
    for tag in [
        r#"<base href="./">"#,
        r#"<base href="https://cdn.example/">"#,
    ] {
        let err = html_check(tag).unwrap_err();
        assert_eq!(err.code(), "FRONTEND_ESCAPING_URL", "{tag}");
        assert!(err.to_string().contains("<base>"), "{err}");
    }
}

#[test]
fn accepts_deeply_nested_html_quickly() {
    let start = std::time::Instant::now();
    html_check(&"<span>".repeat(100_000)).unwrap();
    assert!(start.elapsed().as_secs() < 5, "{:?}", start.elapsed());
}

#[test]
fn raw_text_elements_hide_their_content_from_the_scan() {
    html_check(
        r#"<title><img src="https://x/a.png"></title>
           <style><img src="https://x/a.png"></style>
           <textarea><img src="https://x/a.png"></textarea>
           <script type="text/template"><script src="https://x/a.js"></script>"#,
    )
    .unwrap();
}

#[test]
fn foreign_content_and_select_are_scanned_as_markup() {
    let html = r#"<svg><script href="a.js"><img src="https://x/a.png"></script></svg>"#;
    assert_eq!(
        html_check(html).unwrap_err().code(),
        "FRONTEND_REMOTE_RESOURCE"
    );
    let err = html_check("<svg><script><b></b>x()</script></svg>").unwrap_err();
    assert_eq!(err.code(), "FRONTEND_INLINE_SCRIPT");
    html_check("<svg><style>.a{fill:red}</style><title>t</title></svg><p>text</p>").unwrap();
}

#[test]
fn markup_inside_a_raw_text_element_is_refused_once_readings_can_differ() {
    for html in [
        r#"<svg></svg><style><!--</style><script src="/other-app/x.js"></script>-->"#,
        r#"<select><textarea><!--</textarea><script src="../../x.js"></script>--></textarea>"#,
        r#"<math><mtext><title><x a="</title><script src=../../x.js></script>"></title>"#,
        "<select><xmp></select><img src=https://x/a.png></xmp>",
        "<svg></svg><plaintext><b>",
    ] {
        let err = html_check(html).unwrap_err();
        assert_eq!(err.code(), "FRONTEND_INLINE_SCRIPT", "{html}");
    }
}

#[test]
fn plaintext_hides_the_rest_of_the_file() {
    html_check(r#"<plaintext><script src="https://x/a.js"></script>"#).unwrap();
}

#[test]
fn tokenizer_edge_cases_still_count_as_inline_code() {
    for html in [
        "<svg></svg><plaintext></plaintext>",
        "<select><script>\0</script>",
        r#"<svg><![CDATA[ > <!-- ]]><script href="/elsewhere/x.js"/> --></svg>"#,
        "<select><script/>alert(1)</script>",
        "<svg></svg><script/>x()</script>",
        "<script>alert(1)",
    ] {
        let err = html_check(html).unwrap_err();
        assert_eq!(err.code(), "FRONTEND_INLINE_SCRIPT", "{html}");
    }
}

#[test]
fn climbing_is_measured_from_the_html_files_own_folder() {
    let html = r#"<script src="../app.js"></script>"#;
    check_frontend_html("frontend/sub/index.html", html.as_bytes()).unwrap();
    let html = r#"<script src="../../app.js"></script>"#;
    let err = check_frontend_html("frontend/sub/index.html", html.as_bytes()).unwrap_err();
    assert_eq!(err.code(), "FRONTEND_ESCAPING_URL");
}

#[test]
fn refuses_html_that_runs_inline_code() {
    for html in [
        "<script>alert(1)</script>",
        r#"<script type="module">import 'x'</script>"#,
        r#"<script type="">x()</script>"#,
        r#"<script type=" Text/JavaScript; charset=utf-8">x()</script>"#,
        r#"<script type="importmap">{}</script>"#,
        r#"<body onload="x()">"#,
        r#"<img src="a.png" ONERROR="x()">"#,
        r#"<a href="javascript:x()">a</a>"#,
        "<a href=\" jav\tascript:x()\">a</a>",
        r#"<form action="JavaScript:x()"></form>"#,
        r#"<button formaction="javascript:x()"></button>"#,
        r#"<iframe src="javascript:x()"></iframe>"#,
        r#"<iframe srcdoc="<script>x()</script>"></iframe>"#,
    ] {
        let err = html_check(&format!("<!doctype html>{html}")).unwrap_err();
        assert_eq!(err.code(), "FRONTEND_INLINE_SCRIPT", "{html}");
    }
}

#[test]
fn allows_data_blocks_and_empty_script_elements() {
    html_check(
        r##"<script type="application/json">{"a":1}</script>
           <script type="text/template">x</script>
           <script src="a.js">x</script>
           <script src="a.js">  </script>
           <img src="data:image/png;base64,AAAA" srcset="a.png 1x, b.png 2x">
           <img src="blob:null/1">
           <link rel="stylesheet" href="style.css">
           <style>body { color: red }</style>
           <p style="color: red">x</p>
           <script>   </script>
           <a href="#top" title="onclick">x</a>"##,
    )
    .unwrap();
}

#[test]
fn refuses_html_that_is_not_utf8() {
    let bytes = b"<script src=\"/a.js\"></script>\xff";
    let err = check_frontend_html("frontend/index.html", bytes).unwrap_err();
    assert_eq!(err.code(), "FRONTEND_INVALID_HTML");
}

#[test]
fn accepts_html_that_loads_code_from_the_bundle() {
    html_check(
        r#"<!doctype html><head>
            <script type="module" src="./assets/app.js"></script>
            <script src="./vendor.js"></script>
            <script src="app.js?p=/../../x"></script>
            <script src="app.js#/../../x"></script>
            <link rel="modulepreload" href="assets/chunk.js">
            <a href="https://docs.example/">docs</a>
            <a href="/elsewhere">same-origin link</a>
        </head>"#,
    )
    .unwrap();
}
