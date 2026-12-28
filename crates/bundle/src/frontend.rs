//! A release's static web build (`frontend`): the manifest-level rules a node enforces at
//! install ([`BundleFrontend::validate`]), the per-file size and hash check
//! ([`verify_frontend_file`]), and the MIME allowlist it is served with ([`mime_type`]).
//!
//! The HTML lint for build tools is `html.rs`, behind the `html` feature.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::BundleArtifact;

/// Every frontend file's archive path starts here.
pub const FRONTEND_ROOT: &str = "frontend/";
/// The most the frontend files' declared sizes may add up to.
pub const MAX_FRONTEND_BYTES: u64 = 32 * 1024 * 1024;
/// The one type an entry may have.
const HTML_MIME: &str = "text/html; charset=utf-8";
/// The only non-alphanumerics a path component may hold.
const PATH_PUNCTUATION: &str = "._~@+-";
/// The most origins a release's page may name under `connect`.
pub const MAX_FRONTEND_CONNECT: usize = 16;
/// The longest `connect` origin, in bytes: `https://`, an optional `*.` and a DNS name.
pub const MAX_CONNECT_ORIGIN_BYTES: usize = 8 + 2 + 253;
/// The most path patterns a release may list under `embed`.
pub const MAX_FRONTEND_EMBED: usize = 8;
/// The longest `embed` pattern, in bytes.
pub const MAX_EMBED_PATTERN_BYTES: usize = 256;

/// The only file types a node serves, by lowercase extension. Anything else is
/// refused at bundling and install, so nothing is ever served by sniffing.
const MIME_TYPES: &[(&str, &str)] = &[
    ("html", HTML_MIME),
    ("js", "text/javascript; charset=utf-8"),
    ("mjs", "text/javascript; charset=utf-8"),
    ("css", "text/css; charset=utf-8"),
    ("json", "application/json"),
    ("webmanifest", "application/manifest+json"),
    ("txt", "text/plain; charset=utf-8"),
    ("svg", "image/svg+xml"),
    ("png", "image/png"),
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("gif", "image/gif"),
    ("webp", "image/webp"),
    ("ico", "image/x-icon"),
    ("woff", "font/woff"),
    ("woff2", "font/woff2"),
    ("ttf", "font/ttf"),
    ("wasm", "application/wasm"),
    ("webm", "video/webm"),
    ("xml", "application/xml"),
];

/// A static web build shipped inside the bundle and covered by its signature.
/// Every path is an archive path under `frontend/`; `entry` names one of `files`.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BundleFrontend {
    pub entry: String,
    pub files: Vec<BundleArtifact>,
    /// Origins the served page may also connect to (`fetch`, `XMLHttpRequest`,
    /// WebSockets), added to its `connect-src` for this release only: `https://`
    /// and a DNS name, its leftmost label optionally `*`, no port or path
    /// ([`is_connect_origin`]). Signed with the rest and shown before install, as
    /// `outbound` is; an older node ignores it and serves the page without them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub connect: Vec<String>,
    /// The pages other websites may frame, as path patterns relative to the frontend
    /// root ([`is_embed_pattern`], matched by [`embed_matches`]): `book.html` names one
    /// file, `widget/*` every file under `widget/`. The publisher's half of framing:
    /// a page is framed only on the instance route, by the sites the instance's owner
    /// names
    /// ([Pages other websites may frame](https://calimero-network.github.io/core/build/guides/frontends/#pages-other-websites-may-frame)).
    /// Signed with the rest and shown before install, and an update that adds one is
    /// red; an older node ignores it and frames nothing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub embed: Vec<String>,
}

/// Why a bundled frontend is refused. `code()` is stable: a bundling tool and the
/// node report the same one, so tooling matches on it rather than the message.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum FrontendError {
    #[error("[FRONTEND_UNSAFE_PATH] frontend file '{0}' is not a canonical path under '{FRONTEND_ROOT}'")]
    UnsafePath(String),
    #[error("[FRONTEND_DUPLICATE_PATH] frontend file '{0}' is listed more than once")]
    DuplicatePath(String),
    #[error("[FRONTEND_NO_ENTRY] frontend entry '{0}' is not one of the listed files")]
    NoEntry(String),
    #[error(
        "[FRONTEND_UNSUPPORTED_TYPE] frontend file '{0}' has a file type the node does not serve"
    )]
    UnsupportedType(String),
    #[error(
        "[FRONTEND_TOO_LARGE] frontend files declare more than the {MAX_FRONTEND_BYTES} byte cap"
    )]
    TooLarge,
    #[error("[FRONTEND_SIZE_MISMATCH] frontend file '{path}' is {actual} bytes, the manifest says {declared}")]
    SizeMismatch {
        path: String,
        declared: u64,
        actual: u64,
    },
    #[error("[FRONTEND_HASH_MISMATCH] frontend file '{0}' does not match its manifest hash")]
    HashMismatch(String),
    #[error("[FRONTEND_REMOTE_RESOURCE] frontend file '{path}' loads '{url}' from another origin; the served page only allows its own files, ship it in the bundle")]
    RemoteResource { path: String, url: String },
    #[error("[FRONTEND_INVALID_HTML] frontend file '{0}' is not UTF-8")]
    InvalidHtml(String),
    #[error("[FRONTEND_ESCAPING_URL] frontend file '{0}' has a <base>; <base> changes how every relative URL resolves; remove it")]
    Base(String),
    #[error("[FRONTEND_ESCAPING_URL] frontend file '{path}' loads '{url}', outside the bundle's own folder; build with a relative base (Vite `base: './'`)")]
    EscapingUrl { path: String, url: String },
    #[error("[FRONTEND_INLINE_SCRIPT] frontend file '{path}' runs inline code ({what}); the served page forbids it, move it to a script file")]
    InlineScript { path: String, what: String },
    #[error("[FRONTEND_ENTRY_NOT_HTML] frontend entry '{0}' is not an HTML file")]
    EntryNotHtml(String),
    #[error("[FRONTEND_MISSING_FILE] frontend file '{0}' is listed in the manifest but is not in the archive or build output")]
    MissingFile(String),
    #[error("[FRONTEND_BAD_CONNECT] frontend connect origin '{0}' is not https:// and a DNS name (its leftmost label may be *), without a port, path or uppercase, or it is listed twice")]
    BadConnect(String),
    #[error("[FRONTEND_TOO_MANY_CONNECT] frontend connect lists more than {MAX_FRONTEND_CONNECT} origins")]
    TooManyConnect,
    #[error("[FRONTEND_BAD_EMBED] frontend embed pattern '{0}' is not a path relative to the frontend root (no leading '/', '.' or '..' segment, at most {MAX_EMBED_PATTERN_BYTES} bytes of A-Za-z0-9._~@+-), with '*' only as its whole last segment, or it is listed twice")]
    BadEmbed(String),
    #[error(
        "[FRONTEND_TOO_MANY_EMBED] frontend embed lists more than {MAX_FRONTEND_EMBED} patterns"
    )]
    TooManyEmbed,
    #[error("[FRONTEND_EMBED_MATCHES_NOTHING] frontend embed pattern '{0}' matches none of the frontend's files")]
    EmbedMatchesNothing(String),
}

impl FrontendError {
    /// The stable code, also printed in brackets at the start of the message.
    pub fn code(&self) -> &'static str {
        match self {
            Self::UnsafePath(_) => "FRONTEND_UNSAFE_PATH",
            Self::DuplicatePath(_) => "FRONTEND_DUPLICATE_PATH",
            Self::NoEntry(_) => "FRONTEND_NO_ENTRY",
            Self::UnsupportedType(_) => "FRONTEND_UNSUPPORTED_TYPE",
            Self::TooLarge => "FRONTEND_TOO_LARGE",
            Self::SizeMismatch { .. } => "FRONTEND_SIZE_MISMATCH",
            Self::HashMismatch(_) => "FRONTEND_HASH_MISMATCH",
            Self::RemoteResource { .. } => "FRONTEND_REMOTE_RESOURCE",
            Self::InvalidHtml(_) => "FRONTEND_INVALID_HTML",
            Self::EscapingUrl { .. } | Self::Base(_) => "FRONTEND_ESCAPING_URL",
            Self::InlineScript { .. } => "FRONTEND_INLINE_SCRIPT",
            Self::EntryNotHtml(_) => "FRONTEND_ENTRY_NOT_HTML",
            Self::MissingFile(_) => "FRONTEND_MISSING_FILE",
            Self::BadConnect(_) => "FRONTEND_BAD_CONNECT",
            Self::TooManyConnect => "FRONTEND_TOO_MANY_CONNECT",
            Self::BadEmbed(_) => "FRONTEND_BAD_EMBED",
            Self::TooManyEmbed => "FRONTEND_TOO_MANY_EMBED",
            Self::EmbedMatchesNothing(_) => "FRONTEND_EMBED_MATCHES_NOTHING",
        }
    }
}

impl BundleFrontend {
    /// The manifest-level rules, checked before any file bytes are read.
    pub fn validate(&self) -> Result<(), FrontendError> {
        let mut seen = BTreeSet::new();
        let mut total: u64 = 0;
        for file in &self.files {
            if !is_canonical_frontend_path(&file.path) {
                return Err(FrontendError::UnsafePath(file.path.clone()));
            }
            if !seen.insert(file.path.to_ascii_lowercase()) {
                return Err(FrontendError::DuplicatePath(file.path.clone()));
            }
            if mime_type(&file.path).is_none() {
                return Err(FrontendError::UnsupportedType(file.path.clone()));
            }
            total = total.saturating_add(file.size);
        }
        if total > MAX_FRONTEND_BYTES {
            return Err(FrontendError::TooLarge);
        }
        if !self.files.iter().any(|f| f.path == self.entry) {
            return Err(FrontendError::NoEntry(self.entry.clone()));
        }
        if mime_type(&self.entry) != Some(HTML_MIME) {
            return Err(FrontendError::EntryNotHtml(self.entry.clone()));
        }
        if self.connect.len() > MAX_FRONTEND_CONNECT {
            return Err(FrontendError::TooManyConnect);
        }
        let mut origins = BTreeSet::new();
        for origin in &self.connect {
            if !is_connect_origin(origin) || !origins.insert(origin.as_str()) {
                return Err(FrontendError::BadConnect(origin.clone()));
            }
        }
        if self.embed.len() > MAX_FRONTEND_EMBED {
            return Err(FrontendError::TooManyEmbed);
        }
        let mut patterns = BTreeSet::new();
        for pattern in &self.embed {
            if !is_embed_pattern(pattern) || !patterns.insert(pattern.as_str()) {
                return Err(FrontendError::BadEmbed(pattern.clone()));
            }
            let served = |f: &BundleArtifact| f.path.strip_prefix(FRONTEND_ROOT).map(str::to_owned);
            if !self
                .files
                .iter()
                .filter_map(served)
                .any(|path| embed_matches(pattern, &path))
            {
                return Err(FrontendError::EmbedMatchesNothing(pattern.clone()));
            }
        }
        Ok(())
    }
}

/// Whether `pattern` may be listed under a frontend's `embed`: a path relative to the
/// frontend root of at most [`MAX_EMBED_PATTERN_BYTES`], its segments non-empty, never
/// `.` or `..`, of the characters a frontend path may hold (`A-Za-z0-9._~@+-`, so no
/// `/` at the start, no `\`, space or quote), except its last, which may be `*` alone
/// (every file under the segments before it, at any depth; `*` alone is every file).
#[must_use]
pub fn is_embed_pattern(pattern: &str) -> bool {
    if pattern.is_empty() || pattern.len() > MAX_EMBED_PATTERN_BYTES {
        return false;
    }
    let dir = pattern
        .strip_suffix('*')
        .filter(|d| d.is_empty() || d.ends_with('/'));
    let named = match dir {
        Some("") => return true,
        Some(dir) => &dir[..dir.len() - 1],
        None => pattern,
    };
    named.split('/').all(|part| {
        !matches!(part, "" | "." | "..")
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || PATH_PUNCTUATION.contains(c))
    })
}

/// Whether the frontend file at `path` (relative to the frontend root, as it is served)
/// is one `pattern` names: the same path, or, for `dir/*`, any path under `dir/`; `*`
/// names every file. Case counts, as it does when a file is served.
#[must_use]
pub fn embed_matches(pattern: &str, path: &str) -> bool {
    match pattern.strip_suffix('*') {
        Some(dir) if dir.is_empty() || dir.ends_with('/') => {
            path.len() > dir.len() && path.starts_with(dir)
        }
        _ => pattern == path,
    }
}

/// Whether `origin` may be listed under a frontend's `connect`: `https://` and a
/// lowercase DNS name of at least two labels, each of letters, digits and inner
/// hyphens, the leftmost optionally `*` (every subdomain, as CSP reads it), the last
/// not all digits (so no IP address), and nothing else: no port, path, query,
/// credentials or space. The node writes each
/// one into the page's `Content-Security-Policy` as is, so nothing that could end
/// the directive (`;`, `,`, a quote, whitespace) ever reaches the header.
#[must_use]
pub fn is_connect_origin(origin: &str) -> bool {
    let Some(host) = origin.strip_prefix("https://") else {
        return false;
    };
    if origin.len() > MAX_CONNECT_ORIGIN_BYTES {
        return false;
    }
    let host = host.strip_prefix("*.").unwrap_or(host);
    let labels: Vec<&str> = host.split('.').collect();
    let top_level = labels.last().copied().unwrap_or_default();
    labels.len() >= 2
        && !top_level.bytes().all(|b| b.is_ascii_digit())
        && labels.iter().all(|l| {
            !l.is_empty()
                && l.len() <= 63
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

/// Check one file's bytes against its signed manifest entry, size first; the node calls this at install.
/// The caller must bound its read to `size + 1` bytes, as `bytes` is hashed whole.
pub fn verify_frontend_file(file: &BundleArtifact, bytes: &[u8]) -> Result<(), FrontendError> {
    let actual = bytes.len() as u64;
    if actual != file.size {
        return Err(FrontendError::SizeMismatch {
            path: file.path.clone(),
            declared: file.size,
            actual,
        });
    }
    if !hex::encode(Sha256::digest(bytes)).eq_ignore_ascii_case(&file.hash) {
        return Err(FrontendError::HashMismatch(file.path.clone()));
    }
    Ok(())
}

/// The `Content-Type` a frontend file is served with, `None` outside the allowlist.
pub fn mime_type(path: &str) -> Option<&'static str> {
    let (_, ext) = path
        .rsplit_once('/')
        .unwrap_or(("", path))
        .1
        .rsplit_once('.')?;
    MIME_TYPES
        .iter()
        .find(|(known, _)| ext.eq_ignore_ascii_case(known))
        .map(|(_, mime)| *mime)
}

/// One spelling per file, so the archive entry, the manifest and the served URL
/// can never name two different files.
fn is_canonical_frontend_path(path: &str) -> bool {
    path.strip_prefix(FRONTEND_ROOT).is_some_and(|rest| {
        rest.split('/').all(|part| {
            !matches!(part, "" | "." | "..")
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || PATH_PUNCTUATION.contains(c))
        })
    })
}

#[cfg(test)]
mod tests;
