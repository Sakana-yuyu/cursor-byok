//! Which hosts skip the proxy.

use std::net::IpAddr;

/// Splits on `,` and `;`, dropping blanks and Windows' `<local>` marker.
pub(super) fn join(parts: &[&str]) -> String {
    parts
        .iter()
        .flat_map(|p| p.split([',', ';']))
        .map(str::trim)
        .filter(|v| !v.is_empty() && !v.eq_ignore_ascii_case("<local>"))
        .collect::<Vec<_>>()
        .join(",")
}

pub(super) fn clean(rules: &[String]) -> Vec<String> {
    rules
        .iter()
        .flat_map(|r| r.split([',', ';']))
        .map(|v| v.trim().to_lowercase())
        .filter(|v| !v.is_empty())
        .collect()
}

/// The `NO_PROXY` semantics of Go's `httpproxy`: loopback is always direct;
/// entries are IPs, CIDR blocks or domains, optionally with a port.
pub fn bypasses_no_proxy(host: &str, port: Option<u16>, no_proxy: &str) -> bool {
    let host = host.to_lowercase();
    let ip = host.parse::<IpAddr>().ok();
    if host == "localhost" || ip.is_some_and(|ip| ip.is_loopback()) {
        return true;
    }
    no_proxy.split(',').any(|entry| {
        let entry = entry.trim().to_lowercase();
        if entry.is_empty() {
            return false;
        }
        if entry == "*" {
            return true;
        }
        if let Some((network, bits)) = entry.split_once('/') {
            return match (ip, network.parse::<IpAddr>(), bits.parse::<u32>()) {
                (Some(ip), Ok(network), Ok(bits)) => in_network(ip, network, bits),
                _ => false,
            };
        }
        let (name, wanted_port) = split_port(&entry);
        if wanted_port.is_some() && wanted_port != port {
            return false;
        }
        if let Ok(wanted) = name.parse::<IpAddr>() {
            return ip == Some(wanted);
        }
        let name = name.strip_prefix('*').unwrap_or(name);
        match name.strip_prefix('.') {
            Some(_) => host.ends_with(name),
            None => host == name || host.ends_with(&format!(".{name}")),
        }
    })
}

/// The operating system's bypass list, which also allows wildcards.
pub fn bypasses_system_rules(host: &str, rules: &[String], exclude_simple: bool) -> bool {
    let host = host.trim().trim_end_matches('.').to_lowercase();
    if host.is_empty() {
        return false;
    }
    (exclude_simple && is_simple(&host)) || rules.iter().any(|r| rule_matches(r, &host))
}

/// A bare machine name without dots that is not an IP address.
fn is_simple(host: &str) -> bool {
    !host.contains(['.', ':'])
}

fn rule_matches(rule: &str, host: &str) -> bool {
    let rule = rule.trim().trim_end_matches('.').to_lowercase();
    if rule.is_empty() {
        return false;
    }
    if rule == "*" {
        return true;
    }
    if rule == "<local>" {
        return is_simple(host);
    }
    let without_scheme = rule.split_once("://").map_or(rule.as_str(), |(_, rest)| {
        rest.split('/').next().unwrap_or(rest)
    });
    let (rule, _) = split_port(without_scheme);
    if rule.contains(['*', '?']) {
        return glob(rule.as_bytes(), host.as_bytes());
    }
    if rule.starts_with('.') {
        return host.ends_with(rule);
    }
    host == rule || host.ends_with(&format!(".{rule}"))
}

fn split_port(value: &str) -> (&str, Option<u16>) {
    if let Some(rest) = value.strip_prefix('[')
        && let Some((host, tail)) = rest.split_once(']')
    {
        return (host, tail.strip_prefix(':').and_then(|p| p.parse().ok()));
    }
    match value.split_once(':') {
        Some((host, port)) if !port.contains(':') => (host, port.parse().ok()),
        _ => (value, None),
    }
}

fn glob(pattern: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t, mut star) = (0, 0, None);
    while t < text.len() {
        if p < pattern.len() && pattern[p] == b'*' {
            star = Some((p, t));
            p += 1;
        } else if p < pattern.len() && (pattern[p] == b'?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if let Some((sp, st)) = star {
            p = sp + 1;
            t = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&c| c == b'*')
}

fn in_network(ip: IpAddr, network: IpAddr, bits: u32) -> bool {
    match (ip, network) {
        (IpAddr::V4(a), IpAddr::V4(b)) if bits <= 32 => {
            let mask = u32::MAX.checked_shl(32 - bits).unwrap_or(0);
            u32::from(a) & mask == u32::from(b) & mask
        }
        (IpAddr::V6(a), IpAddr::V6(b)) if bits <= 128 => {
            let mask = u128::MAX.checked_shl(128 - bits).unwrap_or(0);
            u128::from(a) & mask == u128::from(b) & mask
        }
        _ => false,
    }
}
