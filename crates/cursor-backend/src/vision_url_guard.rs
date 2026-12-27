//! Which image URLs may be fetched (Go `vision_url_guard.go`): http or
//! https, a public host, and a name that resolves only to public addresses.
//! The download itself is not here.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use crate::go_fmt::quoted;
use crate::go_url::{self, GoUrl};
use crate::skill_store::go_lower;

/// What a resolver returns for a host: each entry is an address, or none
/// when the resolver gave an entry without one.
pub type Lookup<'a> = &'a dyn Fn(&str) -> Result<Vec<Option<IpAddr>>, String>;

/// A mapped IPv6 address read as the IPv4 address in it, as Go's `To4` does.
fn unmap(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        other => other,
    }
}

fn v4_link_local_unicast(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 169 && o[1] == 254
}

fn v6_link_local_unicast(ip: Ipv6Addr) -> bool {
    let o = ip.octets();
    o[0] == 0xfe && o[1] & 0xc0 == 0x80
}

fn is_link_local_multicast(ip: IpAddr) -> bool {
    match unmap(ip) {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            o[0] == 224 && o[1] == 0 && o[2] == 0
        }
        IpAddr::V6(v6) => {
            let o = v6.octets();
            o[0] == 0xff && o[1] & 0x0f == 2
        }
    }
}

fn is_multicast(ip: IpAddr) -> bool {
    match unmap(ip) {
        IpAddr::V4(v4) => v4.octets()[0] >= 224 && v4.octets()[0] <= 239,
        IpAddr::V6(v6) => v6.octets()[0] == 0xff,
    }
}

fn is_link_local_unicast(ip: IpAddr) -> bool {
    match unmap(ip) {
        IpAddr::V4(v4) => v4_link_local_unicast(v4),
        IpAddr::V6(v6) => v6_link_local_unicast(v6),
    }
}

/// Whether an address is one an image may be fetched from.
pub fn is_public_image_ip(ip: IpAddr) -> bool {
    match unmap(ip) {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            let broadcast = o == [255, 255, 255, 255];
            !(broadcast
                || v4.is_unspecified()
                || v4.is_loopback()
                || v4_link_local_unicast(v4)
                || v4.is_multicast()
                || v4.is_private())
        }
        IpAddr::V6(v6) => {
            let o = v6.octets();
            !(o[0] & 0xfe == 0xfc
                || v6.is_unspecified()
                || v6.is_loopback()
                || v6_link_local_unicast(v6)
                || o[0] == 0xff)
        }
    }
}

/// Checks one URL's target. `resolve_literal` makes a bare IP go through the
/// resolver too, as tests do.
pub fn validate_target(
    target: Option<&GoUrl>,
    lookup: Lookup<'_>,
    resolve_literal: bool,
) -> Result<(), String> {
    let target = target.ok_or("fetch image url failed: nil target")?;
    let scheme = go_lower(&target.scheme);
    if scheme != "http" && scheme != "https" {
        return Err(format!(
            "fetch image url failed: unsupported scheme {}",
            quoted(&target.scheme)
        ));
    }
    let host = String::from_utf8_lossy(&target.hostname())
        .trim()
        .to_string();
    if host.is_empty() {
        return Err("fetch image url failed: missing host".into());
    }
    let lower = go_lower(&host);
    if lower == "localhost"
        || lower.ends_with(".localhost")
        || lower == "metadata.google.internal"
        || lower.ends_with(".internal")
    {
        return Err(format!(
            "fetch image url failed: host {} is not allowed",
            quoted(&host)
        ));
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        // A link-local address can reach cloud metadata, so a test's
        // resolver never vouches for it.
        if (!resolve_literal
            || is_link_local_unicast(ip)
            || is_link_local_multicast(ip)
            || unmap(ip).is_unspecified()
            || is_multicast(ip))
            && !is_public_image_ip(ip)
        {
            return Err(format!(
                "fetch image url failed: address {} is not public",
                quoted(&host)
            ));
        }
        if !resolve_literal {
            return Ok(());
        }
    }
    let addresses = lookup(&host)
        .map_err(|error| format!("fetch image url failed: resolve {}: {error}", quoted(&host)))?;
    if addresses.is_empty() {
        return Err(format!(
            "fetch image url failed: no addresses for {}",
            quoted(&host)
        ));
    }
    for address in addresses {
        let Some(ip) = address else {
            return Err(format!(
                "fetch image url failed: no usable address for {}",
                quoted(&host)
            ));
        };
        if !is_public_image_ip(ip) {
            return Err(format!(
                "fetch image url failed: address {} is not public",
                quoted(&unmap(ip).to_string())
            ));
        }
    }
    Ok(())
}

/// Parses and checks a raw URL as a fetch would.
pub fn validate_raw_url(
    raw: &str,
    lookup: Lookup<'_>,
    resolve_literal: bool,
) -> Result<(), String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("fetch image url failed: empty url".into());
    }
    let parsed = go_url::parse(raw).map_err(|e| format!("fetch image url failed: {e}"))?;
    validate_target(Some(&parsed), lookup, resolve_literal)
}
