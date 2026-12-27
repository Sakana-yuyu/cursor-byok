//! Go's `net/url`, as far as the MCP code needs it: the parser, its errors
//! and the text it writes back. The WHATWG parser of the `url` crate accepts
//! and rewrites other inputs, so it cannot stand in for it.

const PATH: u8 = 1;
const HOST: u8 = 4;
const ZONE: u8 = 8;
const USER_PASSWORD: u8 = 16;
const FRAGMENT: u8 = 64;
const HEX: u8 = 128;

const TABLE: [u8; 256] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 76, 12, 0, 95, 0, 95, 12, 76, 76, 76, 95, 93, 127, 127, 65, 255, 255, 255, 255, 255, 255,
    255, 255, 255, 255, 79, 93, 12, 95, 12, 64, 67, 255, 255, 255, 255, 255, 255, 127, 127, 127,
    127, 127, 127, 127, 127, 127, 127, 127, 127, 127, 127, 127, 127, 127, 127, 127, 127, 12, 0, 12,
    0, 127, 0, 255, 255, 255, 255, 255, 255, 127, 127, 127, 127, 127, 127, 127, 127, 127, 127, 127,
    127, 127, 127, 127, 127, 127, 127, 127, 127, 0, 0, 0, 127, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
];

fn should_escape(c: u8, mode: u8) -> bool {
    TABLE[c as usize] & mode == 0
}

fn is_hex(c: u8) -> bool {
    TABLE[c as usize] & HEX != 0
}

fn unhex(c: u8) -> u8 {
    9 * (c >> 6) + (c & 15)
}

fn escape(input: &[u8], mode: u8) -> Vec<u8> {
    const UPPER: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = Vec::with_capacity(input.len());
    for &c in input {
        if should_escape(c, mode) {
            out.extend_from_slice(&[b'%', UPPER[(c >> 4) as usize], UPPER[(c & 15) as usize]]);
        } else {
            out.push(c);
        }
    }
    out
}

fn unescape(input: &[u8], mode: u8) -> Result<Vec<u8>, String> {
    let mut i = 0;
    while i < input.len() {
        match input[i] {
            b'%' => {
                if i + 2 >= input.len() || !is_hex(input[i + 1]) || !is_hex(input[i + 2]) {
                    let end = (i + 3).min(input.len());
                    return Err(format!(
                        "invalid URL escape {:?}",
                        String::from_utf8_lossy(&input[i..end])
                    ));
                }
                let triple = &input[i..i + 3];
                if mode == HOST && unhex(input[i + 1]) < 8 && triple != b"%25" {
                    return Err(format!(
                        "invalid URL escape {:?}",
                        String::from_utf8_lossy(triple)
                    ));
                }
                if mode == ZONE {
                    let value = unhex(input[i + 1]) << 4 | unhex(input[i + 2]);
                    if triple != b"%25" && value != b' ' && should_escape(value, HOST) {
                        return Err(format!(
                            "invalid URL escape {:?}",
                            String::from_utf8_lossy(triple)
                        ));
                    }
                }
                i += 3;
            }
            c => {
                if (mode == HOST || mode == ZONE) && c < 0x80 && should_escape(c, mode) {
                    return Err(format!(
                        "invalid character {:?} in host name",
                        char::from(c).to_string()
                    ));
                }
                i += 1;
            }
        }
    }
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if input[i] == b'%' {
            out.push(unhex(input[i + 1]) << 4 | unhex(input[i + 2]));
            i += 3;
        } else {
            out.push(input[i]);
            i += 1;
        }
    }
    Ok(out)
}

/// A parsed URL.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GoUrl {
    pub scheme: String,
    pub opaque: Vec<u8>,
    pub has_user: bool,
    /// The user name and the password, unescaped.
    pub username: Vec<u8>,
    pub password: Option<Vec<u8>>,
    pub host: Vec<u8>,
    pub path: Vec<u8>,
    pub raw_path: Vec<u8>,
    pub raw_query: Vec<u8>,
    pub force_query: bool,
    pub fragment: Vec<u8>,
    pub raw_fragment: Vec<u8>,
    pub omit_host: bool,
}

fn index_of(haystack: &[u8], needle: u8) -> Option<usize> {
    haystack.iter().position(|&c| c == needle)
}

fn last_index_of(haystack: &[u8], needle: u8) -> Option<usize> {
    haystack.iter().rposition(|&c| c == needle)
}

fn get_scheme(raw: &[u8]) -> Result<(Vec<u8>, &[u8]), String> {
    for (i, &c) in raw.iter().enumerate() {
        match c {
            b'a'..=b'z' | b'A'..=b'Z' => {}
            b'0'..=b'9' | b'+' | b'-' | b'.' => {
                if i == 0 {
                    return Ok((Vec::new(), raw));
                }
            }
            b':' => {
                if i == 0 {
                    return Err("missing protocol scheme".into());
                }
                return Ok((raw[..i].to_vec(), &raw[i + 1..]));
            }
            _ => return Ok((Vec::new(), raw)),
        }
    }
    Ok((Vec::new(), raw))
}

fn valid_optional_port(port: &[u8]) -> bool {
    if port.is_empty() {
        return true;
    }
    port[0] == b':' && port[1..].iter().all(u8::is_ascii_digit)
}

fn valid_userinfo(text: &str) -> bool {
    text.chars().all(|c| {
        c.is_ascii_alphanumeric()
            || matches!(
                c,
                '-' | '.'
                    | '_'
                    | ':'
                    | '~'
                    | '!'
                    | '$'
                    | '&'
                    | '\''
                    | '('
                    | ')'
                    | '*'
                    | '+'
                    | ','
                    | ';'
                    | '='
                    | '%'
                    | '@'
            )
    })
}

fn parse_ipv6(text: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(text) else {
        return false;
    };
    let (address, zone) = match text.split_once('%') {
        Some((address, zone)) => (address, Some(zone)),
        None => (text, None),
    };
    if zone == Some("") {
        return false;
    }
    address.parse::<std::net::Ipv6Addr>().is_ok()
}

fn parse_host(scheme: &str, host: &[u8]) -> Result<Vec<u8>, String> {
    match last_index_of(host, b'[') {
        Some(open) if open > 0 => return Err("invalid IP-literal".into()),
        Some(_) => {
            let close = last_index_of(host, b']').ok_or("missing ']' in host")?;
            let colon_port = &host[close + 1..];
            if !valid_optional_port(colon_port) {
                return Err(format!(
                    "invalid port {:?} after host",
                    String::from_utf8_lossy(colon_port)
                ));
            }
            let colon_port = unescape(colon_port, HOST)?;
            let hostname = &host[1..close];
            let unescaped = match hostname.windows(3).position(|w| w == b"%25") {
                Some(zone) => {
                    let mut out = unescape(&hostname[..zone], HOST)?;
                    out.extend(unescape(&hostname[zone..], ZONE)?);
                    out
                }
                None => unescape(hostname, HOST)?,
            };
            if !parse_ipv6(&unescaped) {
                return Err("invalid host".into());
            }
            let mut out = vec![b'['];
            out.extend(unescaped);
            out.push(b']');
            out.extend(colon_port);
            return Ok(out);
        }
        None => {}
    }
    if let Some(first) = index_of(host, b':') {
        let last = last_index_of(host, b':').unwrap_or(first);
        let colon = if last != first && scheme != "http" && scheme != "https" {
            last
        } else {
            first
        };
        let colon_port = &host[colon..];
        if !valid_optional_port(colon_port) {
            return Err(format!(
                "invalid port {:?} after host",
                String::from_utf8_lossy(colon_port)
            ));
        }
    }
    unescape(host, HOST)
}

type Authority = (bool, Vec<u8>, Vec<u8>, Option<Vec<u8>>);

fn parse_authority(scheme: &str, authority: &[u8]) -> Result<Authority, String> {
    let at = last_index_of(authority, b'@');
    let host = parse_host(scheme, &authority[at.map_or(0, |i| i + 1)..])?;
    let Some(at) = at else {
        return Ok((false, host, Vec::new(), None));
    };
    let userinfo = &authority[..at];
    let Ok(text) = std::str::from_utf8(userinfo) else {
        return Err("net/url: invalid userinfo".into());
    };
    if !valid_userinfo(text) {
        return Err("net/url: invalid userinfo".into());
    }
    let (username, password) = match index_of(userinfo, b':') {
        None => (unescape(userinfo, USER_PASSWORD)?, None),
        Some(colon) => (
            unescape(&userinfo[..colon], USER_PASSWORD)?,
            Some(unescape(&userinfo[colon + 1..], USER_PASSWORD)?),
        ),
    };
    Ok((true, host, username, password))
}

/// Go's `url.Parse`.
pub fn parse(raw: &str) -> Result<GoUrl, String> {
    let bytes = raw.as_bytes();
    let (without_fragment, fragment) = match index_of(bytes, b'#') {
        Some(i) => (&bytes[..i], &bytes[i + 1..]),
        None => (bytes, &bytes[..0]),
    };
    let mut url = parse_without_fragment(without_fragment)
        .map_err(|e| format!("parse {:?}: {e}", String::from_utf8_lossy(without_fragment)))?;
    if fragment.is_empty() {
        return Ok(url);
    }
    let unescaped = unescape(fragment, FRAGMENT).map_err(|e| format!("parse {raw:?}: {e}"))?;
    url.raw_fragment = if escape(&unescaped, FRAGMENT) == fragment {
        Vec::new()
    } else {
        fragment.to_vec()
    };
    url.fragment = unescaped;
    Ok(url)
}

fn parse_without_fragment(raw: &[u8]) -> Result<GoUrl, String> {
    if raw.iter().any(|&b| b < b' ' || b == 0x7f) {
        return Err("net/url: invalid control character in URL".into());
    }
    let mut url = GoUrl::default();
    if raw == b"*" {
        url.path = b"*".to_vec();
        return Ok(url);
    }
    let (scheme, mut rest) = get_scheme(raw)?;
    url.scheme = String::from_utf8_lossy(&scheme).to_ascii_lowercase();
    if rest.ends_with(b"?") && rest.iter().filter(|&&c| c == b'?').count() == 1 {
        url.force_query = true;
        rest = &rest[..rest.len() - 1];
    } else if let Some(i) = index_of(rest, b'?') {
        url.raw_query = rest[i + 1..].to_vec();
        rest = &rest[..i];
    }
    if !rest.starts_with(b"/") {
        if !url.scheme.is_empty() {
            url.opaque = rest.to_vec();
            return Ok(url);
        }
        let segment = rest.split(|&c| c == b'/').next().unwrap_or_default();
        if segment.contains(&b':') {
            return Err("first path segment in URL cannot contain colon".into());
        }
    }
    if rest.starts_with(b"//") && (!url.scheme.is_empty() || !rest.starts_with(b"///")) {
        let mut authority = &rest[2..];
        rest = &rest[..0];
        if let Some(i) = index_of(authority, b'/') {
            rest = &authority[i..];
            authority = &authority[..i];
        }
        let (has_user, host, username, password) = parse_authority(&url.scheme, authority)?;
        url.has_user = has_user;
        url.username = username;
        url.password = password;
        url.host = host;
    } else if !url.scheme.is_empty() && rest.starts_with(b"/") {
        url.omit_host = true;
    }
    let path = unescape(rest, PATH)?;
    url.raw_path = if escape(&path, PATH) == rest {
        Vec::new()
    } else {
        rest.to_vec()
    };
    url.path = path;
    Ok(url)
}

fn valid_encoded(text: &[u8], mode: u8) -> bool {
    text.iter().all(|&c| match c {
        b'!' | b'$' | b'&' | b'\'' | b'(' | b')' | b'*' | b'+' | b',' | b';' | b'=' | b':'
        | b'@' | b'[' | b']' | b'%' => true,
        _ => !should_escape(c, mode),
    })
}

impl GoUrl {
    /// Go's `URL.EscapedPath`.
    pub fn escaped_path(&self) -> Vec<u8> {
        if !self.raw_path.is_empty()
            && valid_encoded(&self.raw_path, PATH)
            && unescape(&self.raw_path, PATH).is_ok_and(|p| p == self.path)
        {
            return self.raw_path.clone();
        }
        if self.path == b"*" {
            return self.path.clone();
        }
        escape(&self.path, PATH)
    }

    fn escaped_fragment(&self) -> Vec<u8> {
        if !self.raw_fragment.is_empty()
            && valid_encoded(&self.raw_fragment, FRAGMENT)
            && unescape(&self.raw_fragment, FRAGMENT).is_ok_and(|f| f == self.fragment)
        {
            return self.raw_fragment.clone();
        }
        escape(&self.fragment, FRAGMENT)
    }

    /// Go's `Userinfo.String`.
    pub fn userinfo_string(&self) -> String {
        let mut out = escape(&self.username, USER_PASSWORD);
        if let Some(password) = &self.password {
            out.push(b':');
            out.extend(escape(password, USER_PASSWORD));
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    /// The host without brackets and port.
    pub fn hostname(&self) -> Vec<u8> {
        split_host_port(&self.host).0
    }

    pub fn port(&self) -> Vec<u8> {
        split_host_port(&self.host).1
    }

    /// Go's `URL.String` for a URL without a user.
    pub fn render(&self) -> String {
        let mut out: Vec<u8> = Vec::new();
        if !self.scheme.is_empty() {
            out.extend(self.scheme.as_bytes());
            out.push(b':');
        }
        if !self.opaque.is_empty() {
            out.extend(&self.opaque);
        } else {
            if (!self.scheme.is_empty() || !self.host.is_empty() || self.has_user)
                && !(self.omit_host && self.host.is_empty() && !self.has_user)
            {
                if !self.host.is_empty() || !self.path.is_empty() || self.has_user {
                    out.extend(b"//");
                }
                if !self.host.is_empty() {
                    out.extend(escape(&self.host, HOST));
                }
            }
            let path = self.escaped_path();
            if !path.is_empty() && path[0] != b'/' && !self.host.is_empty() {
                out.push(b'/');
            }
            if out.is_empty() {
                let segment = path.split(|&c| c == b'/').next().unwrap_or_default();
                if segment.contains(&b':') {
                    out.extend(b"./");
                }
            }
            out.extend(path);
        }
        if self.force_query || !self.raw_query.is_empty() {
            out.push(b'?');
            out.extend(&self.raw_query);
        }
        if !self.fragment.is_empty() {
            out.push(b'#');
            out.extend(self.escaped_fragment());
        }
        String::from_utf8_lossy(&out).into_owned()
    }
}

fn split_host_port(host_port: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let mut host = host_port;
    let mut port: &[u8] = &[];
    if let Some(colon) = last_index_of(host, b':')
        && valid_optional_port(&host[colon..])
    {
        port = &host[colon + 1..];
        host = &host[..colon];
    }
    if host.starts_with(b"[") && host.ends_with(b"]") && host.len() >= 2 {
        host = &host[1..host.len() - 1];
    }
    (host.to_vec(), port.to_vec())
}
