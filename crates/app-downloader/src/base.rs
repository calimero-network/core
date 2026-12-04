//! Which registry base URLs a node accepts.
//!
//! The base is the operator's own and is routinely private or air-gapped, so
//! there is no host allow-list. The one rule is transport: a bundle is never
//! fetched in the clear across the internet.

use std::net::Ipv4Addr;

use eyre::bail;
use url::{Host, Url};

#[cfg(test)]
mod tests;

/// Accepts `https` anywhere and plain `http` only for this machine or a
/// private network; refuses every other scheme.
pub(crate) fn check(base: &Url) -> eyre::Result<()> {
    match base.scheme() {
        "https" => Ok(()),
        "http" if is_local_or_private(base) => Ok(()),
        "http" => bail!(
            "registry URL {base} uses plain http; use https, or an http address on \
             localhost or a private network"
        ),
        other => {
            bail!("unsupported registry URL scheme '{other}'; only http and https are allowed")
        }
    }
}

/// Whether `url` names `localhost` or an IP literal that is loopback, private,
/// unique-local or link-local. Any other hostname would have to be resolved to
/// classify, so it counts as public.
fn is_local_or_private(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(ip)) => is_local_or_private_v4(ip),
        Some(Host::Ipv6(ip)) => match ip.to_ipv4_mapped() {
            Some(mapped) => is_local_or_private_v4(mapped),
            None => ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local(),
        },
        None => false,
    }
}

fn is_local_or_private_v4(ip: Ipv4Addr) -> bool {
    ip.is_loopback() || ip.is_private() || ip.is_link_local()
}
