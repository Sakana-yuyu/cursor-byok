//! The operating system's proxy settings.

/// Raw values as the operating system reports them; empty strings are unset.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SystemProxy {
    pub http: String,
    pub https: String,
    pub socks: String,
    pub bypass: Vec<String>,
    pub exclude_simple: bool,
    pub pac_enabled: bool,
    pub load_error: String,
}

/// Windows' `ProxyServer` value: either one address or `scheme=address;...`.
/// Returns `(http, https, socks)`.
pub fn parse_windows_server(raw: &str) -> (String, String, String) {
    let with_scheme = |scheme: &str, value: &str| {
        let value = value.trim();
        if value.is_empty() || value.contains("://") {
            value.to_string()
        } else {
            format!("{scheme}://{value}")
        }
    };
    let raw = raw.trim();
    if !raw.contains('=') {
        let proxy = with_scheme("http", raw);
        return (proxy.clone(), proxy, String::new());
    }
    let (mut http, mut https, mut socks) = (String::new(), String::new(), String::new());
    for (key, value) in raw.split(';').filter_map(|part| part.split_once('=')) {
        match key.trim().to_lowercase().as_str() {
            "http" => http = with_scheme("http", value),
            "https" => https = with_scheme("http", value),
            "socks" | "socks5" => socks = with_scheme("socks5", value),
            _ => {}
        }
    }
    (http, https, socks)
}

/// Windows' `ProxyOverride` value. Returns the rules and whether `<local>` is set.
pub fn parse_windows_override(raw: &str) -> (Vec<String>, bool) {
    let parts = raw.split(';').map(str::trim).filter(|p| !p.is_empty());
    let (local, rules): (Vec<&str>, Vec<&str>) =
        parts.partition(|p| p.eq_ignore_ascii_case("<local>"));
    (
        rules.into_iter().map(String::from).collect(),
        !local.is_empty(),
    )
}

#[cfg(windows)]
pub(super) fn load() -> SystemProxy {
    let mut proxy = SystemProxy::default();
    let key = match windows_registry::CURRENT_USER
        .open(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings")
    {
        Ok(key) => key,
        Err(e) => {
            proxy.load_error = e.to_string();
            return proxy;
        }
    };
    proxy.pac_enabled = key
        .get_string("AutoConfigURL")
        .is_ok_and(|v| !v.trim().is_empty())
        || key.get_u32("AutoDetect").is_ok_and(|v| v != 0);
    if let Ok(value) = key.get_string("ProxyOverride") {
        (proxy.bypass, proxy.exclude_simple) = parse_windows_override(&value);
    }
    if key.get_u32("ProxyEnable").is_ok_and(|v| v != 0) {
        match key.get_string("ProxyServer") {
            Ok(value) => (proxy.http, proxy.https, proxy.socks) = parse_windows_server(&value),
            Err(e) => proxy.load_error = e.to_string(),
        }
    }
    proxy
}

/// Reads `scutil --proxy`.
#[cfg(target_os = "macos")]
pub(super) fn load() -> SystemProxy {
    let output = match std::process::Command::new("scutil").arg("--proxy").output() {
        Ok(output) => String::from_utf8_lossy(&output.stdout).into_owned(),
        Err(e) => {
            return SystemProxy {
                load_error: e.to_string(),
                ..SystemProxy::default()
            };
        }
    };
    let mut values = std::collections::HashMap::new();
    let mut proxy = SystemProxy::default();
    let mut in_exceptions = false;
    for line in output.lines().map(str::trim) {
        if line == "}" {
            in_exceptions = false;
            continue;
        }
        let Some((key, value)) = line.split_once(" : ").or_else(|| line.split_once(':')) else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        if in_exceptions {
            proxy.bypass.push(value.to_string());
        } else if key == "ExceptionsList" {
            in_exceptions = value.contains("<array>");
        } else {
            values.insert(key.to_string(), value.to_string());
        }
    }
    let get = |k: &str| values.get(k).map_or("", String::as_str);
    let on = |k: &str| matches!(get(k).to_lowercase().as_str(), "1" | "true" | "yes");
    let address = |enable: &str, scheme: &str, host: &str, port: &str| {
        if !on(enable) || get(host).is_empty() {
            return String::new();
        }
        match get(port).parse::<u16>() {
            Ok(port) => format!("{scheme}://{}:{port}", get(host)),
            Err(_) => format!("{scheme}://{}", get(host)),
        }
    };
    proxy.http = address("HTTPEnable", "http", "HTTPProxy", "HTTPPort");
    proxy.https = address("HTTPSEnable", "http", "HTTPSProxy", "HTTPSPort");
    proxy.socks = address("SOCKSEnable", "socks5", "SOCKSProxy", "SOCKSPort");
    proxy.exclude_simple = on("ExcludeSimpleHostnames");
    proxy.pac_enabled = on("ProxyAutoConfigEnable") || on("ProxyAutoDiscoveryEnable");
    proxy
}

#[cfg(not(any(windows, target_os = "macos")))]
pub(super) fn load() -> SystemProxy {
    SystemProxy::default()
}
