//! The build-time HTML lint (`check_frontend_html`): a bundling tool's early warning that a
//! page would break under the CSP a node serves it with. Not a security boundary; the node
//! never calls it.
//!
//! It runs `html5ever`'s tokenizer only, reading decoded attributes, so an entity-encoded
//! scheme is caught; a tree build is quadratic on deep nesting.

use std::cell::{Cell, RefCell};

use html5ever::tendril::StrTendril;
use html5ever::tokenizer::states::RawKind;
use html5ever::tokenizer::{
    BufferQueue, Tag, TagKind, Token, TokenSink, TokenSinkResult, Tokenizer, TokenizerOpts,
};

use crate::frontend::FRONTEND_ROOT;
use crate::FrontendError;

/// `<script type>` essences a browser executes besides an empty one (`module` and
/// `importmap` included); any other type makes the element an inert data block.
const SCRIPT_TYPES: &[&str] = &[
    "module",
    "importmap",
    "application/ecmascript",
    "application/javascript",
    "application/x-ecmascript",
    "application/x-javascript",
    "text/ecmascript",
    "text/javascript",
    "text/javascript1.0",
    "text/javascript1.1",
    "text/javascript1.2",
    "text/javascript1.3",
    "text/javascript1.4",
    "text/javascript1.5",
    "text/jscript",
    "text/livescript",
    "text/x-ecmascript",
    "text/x-javascript",
];

/// Elements whose content a browser reads as text, not markup, and how.
const RAW_TEXT: &[(&str, RawKind)] = &[
    ("script", RawKind::ScriptData),
    ("style", RawKind::Rawtext),
    ("xmp", RawKind::Rawtext),
    ("iframe", RawKind::Rawtext),
    ("noembed", RawKind::Rawtext),
    ("noframes", RawKind::Rawtext),
    ("noscript", RawKind::Rawtext), // the served page runs scripts
    ("textarea", RawKind::Rcdata),
    ("title", RawKind::Rcdata),
];

/// After one of these, markup is never skipped as text: foreign content and
/// `<select>` change how the tree builder treats the elements in RAW_TEXT.
const MARKUP_ONLY_AFTER: &[&str] = &["svg", "math", "select"];

/// Build-time lint for a bundling tool on trusted build output; the node never calls it.
/// Not a security boundary (the origin and CSP are), and quadratic in one tag's attributes.
pub fn check_frontend_html(path: &str, bytes: &[u8]) -> Result<(), FrontendError> {
    let html =
        std::str::from_utf8(bytes).map_err(|_| FrontendError::InvalidHtml(path.to_owned()))?;
    let depth = path
        .strip_prefix(FRONTEND_ROOT)
        .unwrap_or(path)
        .matches('/')
        .count();
    let input = BufferQueue::default();
    input.push_back(StrTendril::from(html));
    // Only the tokenizer runs, since a tree build is quadratic on deep nesting.
    let sink = HtmlCheck {
        path,
        depth,
        ..HtmlCheck::default()
    };
    let tokenizer = Tokenizer::new(sink, TokenizerOpts::default());
    let _ = tokenizer.feed(&input);
    tokenizer.end();
    tokenizer.sink.error.take().map_or(Ok(()), Err)
}

#[derive(Default)]
struct HtmlCheck<'a> {
    path: &'a str,
    depth: usize,
    markup_only: Cell<bool>,
    raw_open: Cell<Option<&'static str>>, // raw-text element a browser may still be inside
    running: Cell<bool>,                  // inside a `<script>` whose text runs as code
    error: RefCell<Option<FrontendError>>,
}

impl<'a> HtmlCheck<'a> {
    fn fail(&self, err: FrontendError) {
        self.error.borrow_mut().get_or_insert(err);
    }

    fn inline_script(&self, what: &str) {
        self.fail(FrontendError::InlineScript {
            path: self.path.to_owned(),
            what: what.to_owned(),
        });
    }

    fn start_tag(&self, tag: &Tag) -> TokenSinkResult<()> {
        let name: &str = &tag.name;
        let attrs: Vec<(&str, &str)> = tag
            .attrs
            .iter()
            .map(|a| {
                let attr: &str = &a.name.local;
                (attr.strip_prefix("xlink:").unwrap_or(attr), &*a.value)
            })
            .collect();
        if let Some(what) = inline_code(&attrs) {
            self.inline_script(&what);
        } else if let Err(err) = check_resources(self.path, name, &attrs, self.depth) {
            self.fail(err);
        }
        if self.raw_open.get().is_some() {
            self.inline_script("markup inside a raw-text element");
        }
        if name == "script" {
            self.running
                .set(attr(&attrs, "src").is_none() && is_executable(attr(&attrs, "type")));
        }
        if MARKUP_ONLY_AFTER.contains(&name) {
            self.markup_only.set(true);
        }
        let raw = RAW_TEXT.iter().find(|(raw, _)| *raw == name);
        if self.markup_only.get() {
            self.raw_open.set(
                raw.map(|(raw, _)| *raw)
                    .or((name == "plaintext").then_some("plaintext")),
            );
            return TokenSinkResult::Continue;
        }
        match raw {
            Some((_, kind)) => TokenSinkResult::RawData(*kind),
            None if name == "plaintext" => TokenSinkResult::Plaintext,
            None => TokenSinkResult::Continue,
        }
    }
}

impl TokenSink for HtmlCheck<'_> {
    type Handle = ();

    fn process_token(&self, token: Token, _line: u64) -> TokenSinkResult<()> {
        match token {
            Token::TagToken(tag) if tag.kind == TagKind::StartTag => return self.start_tag(&tag),
            Token::TagToken(tag) => {
                match self.raw_open.get() {
                    Some(open) if open == &*tag.name && open != "plaintext" => {
                        self.raw_open.set(None);
                    }
                    Some(_) => self.inline_script("markup inside a raw-text element"),
                    None => {}
                }
                if &*tag.name == "script" {
                    self.running.set(false);
                }
            }
            Token::CommentToken(text)
                if self.raw_open.get().is_some() || text.starts_with("[CDATA[") =>
            {
                self.inline_script("a comment or CDATA section a browser may read as text");
            }
            Token::CharacterTokens(text) if self.running.get() && !text.trim().is_empty() => {
                self.inline_script("inline script");
            }
            Token::NullCharacterToken if self.running.get() => {
                self.inline_script("inline script");
            }
            _ => {}
        }
        TokenSinkResult::Continue
    }
}

fn attr<'a>(attrs: &[(&str, &'a str)], name: &str) -> Option<&'a str> {
    attrs.iter().find(|(n, _)| *n == name).map(|(_, v)| *v)
}

/// Refuses a URL the element loads that the CSP or the path layout would break.
/// Navigation (`<a>`, `<area>`) is left alone; `data:` and `blob:` load only as non-code.
fn check_resources(
    path: &str,
    name: &str,
    attrs: &[(&str, &str)],
    depth: usize,
) -> Result<(), FrontendError> {
    if name == "base" {
        return Err(FrontendError::Base(path.to_owned()));
    }
    if matches!(name, "a" | "area") {
        return Ok(());
    }
    let is_code = name == "script"
        || (name == "link"
            && attr(attrs, "rel").is_some_and(|rel| {
                rel.split_ascii_whitespace().any(|token| {
                    token.eq_ignore_ascii_case("modulepreload")
                        || token.eq_ignore_ascii_case("preload")
                })
            }));
    for (attr, value) in attrs {
        let urls: Vec<&str> = match *attr {
            "src" | "href" | "poster" => vec![value],
            "srcset" => value
                .split(',')
                .filter_map(|c| c.split_whitespace().next())
                .collect(),
            _ => continue,
        };
        for raw in urls {
            let url = normalize_url(raw);
            if !is_code && (has_scheme(&url, "data") || has_scheme(&url, "blob")) {
                continue;
            }
            let err = if is_remote_url(&url) {
                FrontendError::RemoteResource {
                    path: path.to_owned(),
                    url: raw.to_owned(),
                }
            } else if escapes_bundle(&url, depth) {
                FrontendError::EscapingUrl {
                    path: path.to_owned(),
                    url: raw.to_owned(),
                }
            } else {
                continue;
            };
            return Err(err);
        }
    }
    Ok(())
}

/// What makes an element with these attributes run code the CSP forbids, if anything.
fn inline_code(attrs: &[(&str, &str)]) -> Option<String> {
    attrs.iter().find_map(|(name, value)| {
        let is_url = matches!(*name, "href" | "src" | "action" | "formaction");
        if name.starts_with("on") {
            Some(format!("event handler '{name}'"))
        } else if *name == "srcdoc" {
            Some("srcdoc".to_owned())
        } else if is_url && has_scheme(&normalize_url(value), "javascript") {
            Some(format!("{name}=\"{value}\""))
        } else {
            None
        }
    })
}

/// Whether a `<script>` with this `type` is run by a browser rather than an inert data block.
fn is_executable(script_type: Option<&str>) -> bool {
    script_type.is_none_or(|t| {
        let essence = t
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        essence.is_empty() || SCRIPT_TYPES.contains(&essence.as_str())
    })
}

/// The URL spec's preprocessing: trims spaces and drops tabs and newlines.
fn normalize_url(url: &str) -> String {
    url.trim_matches(|c: char| c <= ' ')
        .chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .collect()
}

/// Whether a browser would resolve a normalized `url` against something other
/// than the document's own origin: any scheme, or a scheme-relative `//host`.
fn is_remote_url(url: &str) -> bool {
    let mut chars = url.chars();
    let first_two = (chars.next(), chars.next());
    matches!(first_two, (Some('/' | '\\'), Some('/' | '\\'))) || scheme(url).is_some()
}

/// The scheme of a normalized `url`, if it has one.
fn scheme(url: &str) -> Option<&str> {
    let len = url
        .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')))
        .unwrap_or(url.len());
    (len > 0 && url.starts_with(|c: char| c.is_ascii_alphabetic()) && url[len..].starts_with(':'))
        .then(|| &url[..len])
}

fn has_scheme(url: &str, expected: &str) -> bool {
    scheme(url).is_some_and(|s| s.eq_ignore_ascii_case(expected))
}

/// Whether a normalized, same-origin `url` is root-absolute or climbs above the
/// frontend root from a file `depth` folders below it.
fn escapes_bundle(url: &str, depth: usize) -> bool {
    if url.starts_with(['/', '\\']) {
        return true;
    }
    let path = url.split(['?', '#']).next().unwrap_or("");
    let mut depth = depth as isize;
    for segment in path.split(['/', '\\']) {
        match segment.to_ascii_lowercase().replace("%2e", ".").as_str() {
            "" | "." => {}
            ".." => depth -= 1,
            _ => depth += 1,
        }
        if depth < 0 {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests;
