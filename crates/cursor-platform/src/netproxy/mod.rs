//! Outbound proxy resolution: environment variables first, then the operating
//! system's settings (Go `internal/netproxy`).

mod rules;
mod system;

use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

use serde::Serialize;
use url::Url;

pub use rules::{bypasses_no_proxy, bypasses_system_rules};
pub use system::{SystemProxy, parse_windows_override, parse_windows_server};

const CACHE_TTL: Duration = Duration::from_secs(1);
const ALWAYS_NO_PROXY: &str = "localhost,127.0.0.1,::1";

/// One resolved view of the proxy settings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    source: &'static str,
    http: Option<Url>,
    https: Option<Url>,
    no_proxy: String,
    system_bypass: Vec<String>,
    exclude_simple: bool,
    pac_ignored: bool,
    load_error: String,
}

/// A summary safe to show in the UI: it never contains proxy credentials.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub source: &'static str,
    pub active: bool,
    pub using_system_proxy: bool,
    pub using_env_proxy: bool,
    pub http_proxy: String,
    pub https_proxy: String,
    pub description: String,
    pub pac_ignored: bool,
    pub load_error: String,
}

impl Snapshot {
    /// `env` looks a variable up; `system` is only consulted without env proxies.
    pub fn resolve(
        env: impl Fn(&str) -> Option<String>,
        system: impl FnOnce() -> SystemProxy,
    ) -> Self {
        let first = |names: [&str; 2]| {
            names
                .iter()
                .filter_map(|n| env(n))
                .map(|v| v.trim().to_string())
                .find(|v| !v.is_empty())
                .unwrap_or_default()
        };
        let all = first(["ALL_PROXY", "all_proxy"]);
        let or_all = |v: String| if v.is_empty() { all.clone() } else { v };
        let http = or_all(first(["HTTP_PROXY", "http_proxy"]));
        let https = or_all(first(["HTTPS_PROXY", "https_proxy"]));
        let env_no_proxy = first(["NO_PROXY", "no_proxy"]);

        if !http.is_empty() || !https.is_empty() {
            return Self {
                source: "env",
                http: parse_proxy(&http),
                https: parse_proxy(&https),
                no_proxy: rules::join(&[ALWAYS_NO_PROXY, &env_no_proxy]),
                ..Self::default()
            };
        }

        let system = system();
        let pick = |v: &str| parse_proxy(if v.is_empty() { &system.socks } else { v });
        let (http, https) = (pick(&system.http), pick(&system.https));
        if http.is_none() && https.is_none() {
            let source = if system.pac_enabled {
                "system-pac-ignored"
            } else if !system.load_error.is_empty() {
                "direct"
            } else {
                "none"
            };
            return Self {
                source,
                pac_ignored: system.pac_enabled,
                load_error: system.load_error,
                ..Self::default()
            };
        }
        Self {
            source: "system",
            http,
            https,
            no_proxy: rules::join(&[ALWAYS_NO_PROXY, &env_no_proxy, &system.bypass.join(",")]),
            system_bypass: rules::clean(&system.bypass),
            exclude_simple: system.exclude_simple,
            pac_ignored: system.pac_enabled,
            load_error: system.load_error,
        }
    }

    /// The proxy to use for `target`, or `None` to connect directly.
    pub fn proxy_for(&self, target: &Url) -> Option<&Url> {
        let proxy = match target.scheme() {
            "https" | "wss" => self.https.as_ref(),
            "http" | "ws" => self.http.as_ref(),
            _ => None,
        }?;
        let host = target.host_str()?;
        let host = host.trim_start_matches('[').trim_end_matches(']');
        let port = target.port_or_known_default();
        let bypass = bypasses_system_rules(host, &self.system_bypass, self.exclude_simple)
            || bypasses_no_proxy(host, port, &self.no_proxy);
        (!bypass).then_some(proxy)
    }

    pub fn status(&self) -> Status {
        let describe = |proxy: &Option<Url>| {
            proxy.as_ref().map_or_else(String::new, |u| {
                let host = u.host_str().unwrap_or_default();
                match u.port() {
                    Some(port) => format!("{}://{host}:{port}", u.scheme()),
                    None => format!("{}://{host}", u.scheme()),
                }
            })
        };
        let (http, https) = (describe(&self.http), describe(&self.https));
        let active = !http.is_empty() || !https.is_empty();
        let source = match self.source {
            "" | "none" | "system-pac-ignored" => "direct",
            other => other,
        };
        let shown = |v: &str| {
            if v.is_empty() {
                "none".into()
            } else {
                v.to_string()
            }
        };
        Status {
            source,
            active,
            using_system_proxy: active && self.source == "system",
            using_env_proxy: active && self.source == "env",
            description: format!(
                "source={source} http={} https={}",
                shown(&http),
                shown(&https)
            ),
            http_proxy: http,
            https_proxy: https,
            pac_ignored: self.pac_ignored,
            load_error: self.load_error.clone(),
        }
    }
}

fn parse_proxy(raw: &str) -> Option<Url> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let full = if raw.contains("://") {
        raw.to_string()
    } else {
        format!("http://{raw}")
    };
    Url::parse(&full).ok().filter(|u| u.host_str().is_some())
}

/// Caches the resolved settings for a second, so per-request lookups stay cheap
/// while changes to the system proxy are still picked up.
#[derive(Debug, Default)]
pub struct Resolver {
    cached: Mutex<Option<(Instant, Snapshot)>>,
}

impl Resolver {
    pub fn snapshot(&self) -> Snapshot {
        let mut cached = self.cached.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, snapshot)) = cached.as_ref()
            && at.elapsed() < CACHE_TTL
        {
            return snapshot.clone();
        }
        let next = Snapshot::resolve(|name| std::env::var(name).ok(), system::load);
        if cached.as_ref().map(|(_, s)| s) != Some(&next) {
            tracing::info!("net proxy: {}", next.status().description);
        }
        *cached = Some((Instant::now(), next.clone()));
        next
    }

    pub fn proxy_for(&self, target: &Url) -> Option<Url> {
        self.snapshot().proxy_for(target).cloned()
    }
}
