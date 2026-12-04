//! The URL shapes a manifest may declare: web links (`links.*`, `frontendAliases`) and
//! `outbound` prefixes.

/// The longest `outbound` prefix, in bytes: the outbound wire's own URL cap.
pub const MAX_OUTBOUND_URL_BYTES: usize = 2048;

/// Whether `url` is an absolute `http(s)://` URL with a host and no control characters: what
/// every `links.*` value and `frontendAliases` entry must be before a node shows it.
#[must_use]
pub fn is_web_url(url: &str) -> bool {
    let rest = strip_prefix_ignore_case(url, "https://")
        .or_else(|| strip_prefix_ignore_case(url, "http://"));
    rest.is_some_and(|host| !host.is_empty()) && !url.chars().any(char::is_control)
}

/// Whether `url` may be declared under `outbound`: `https://` and a host, with no
/// credentials, query, fragment, whitespace or control characters, at most
/// [`MAX_OUTBOUND_URL_BYTES`]. A prefix covers every URL below it at a `/`
/// ([`crate::update::covers`]).
#[must_use]
pub fn is_outbound_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    url.len() <= MAX_OUTBOUND_URL_BYTES
        && !authority.is_empty()
        && !authority.contains('@')
        && !url.contains(['?', '#'])
        && !url.chars().any(|c| c.is_control() || c.is_whitespace())
}

/// The host of an `outbound` prefix, lowercase (`https://API.example.com/v1/` ->
/// `api.example.com`); `None` for a prefix [`is_outbound_url`] refuses or one with a port.
#[must_use]
pub fn outbound_host(prefix: &str) -> Option<String> {
    if !is_outbound_url(prefix) {
        return None;
    }
    let authority = prefix.strip_prefix("https://")?.split('/').next()?;
    (!authority.contains(':')).then(|| authority.to_ascii_lowercase())
}

/// `s` without `prefix`, compared ASCII-case-insensitively.
fn strip_prefix_ignore_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &s[prefix.len()..])
}

#[cfg(test)]
mod tests;
