//! `url.parse(endpoint)`, the parser from before `URL`, as far as a request needs it. From Node's lib/url.js (MIT,
//! Copyright Joyent, Inc. and other Node contributors).
use rt::uri::decode_uri_component;
use rt::{Error, Result};

/// `null` is `None`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LegacyUrl {
    /// With its colon, in lower case.
    pub protocol: Option<String>,
    /// The name and the port.
    pub host: Option<String>,
    /// Without the brackets of an IPv6 address.
    pub hostname: Option<String>,
    /// The digits as they were written.
    pub port: Option<String>,
    pub path: Option<String>,
}

fn invalid(url: &str) -> Error {
    Error::node("TypeError", "ERR_INVALID_URL", "Invalid URL").with_prop("input", url)
}
/// The protocols that go with `//`.
fn is_slashed(protocol: &str) -> bool {
    matches!(protocol, "http:" | "https:" | "ftp:" | "gopher:" | "file:" | "ws:" | "wss:")
}
/// `\s` of a JavaScript expression.
fn is_space(c: char) -> bool {
    matches!(c, '\t'..='\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}')
}

pub fn parse(url: &str) -> Result<LegacyUrl> {
    let mut u = LegacyUrl::default();
    // Backslashes count as slashes up to the query.
    let trimmed = url.trim_matches(|c| c < '\u{21}' || c == '\u{a0}' || c == '\u{feff}');
    let head = trimmed.find(['?', '#']).unwrap_or(trimmed.len());
    let mut rest = format!("{}{}", trimmed[..head].replace('\\', "/"), &trimmed[head..]);

    if !rest.contains('#') && !trimmed[..head].contains('@') && is_simple_path(&rest) {
        u.path = Some(rest);
        return Ok(u);
    }
    let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '+' | '-'))).unwrap_or(0);
    // `slashedProtocol` is asked for the protocol as written, so `HTTPS:x` has a host where `https:x` has none.
    let mut written = String::new();
    if end > 0 && rest[end..].starts_with(':') {
        written = rest[..=end].to_string();
        rest.drain(..=end);
        u.protocol = Some(written.to_ascii_lowercase());
    }
    let protocol = u.protocol.clone().unwrap_or_default();
    let hostless = protocol == "javascript:";
    let slashes = rest.starts_with("//") && (u.protocol.is_some() || has_user_and_host(&rest));
    if slashes && !hostless {
        rest.drain(..2);
    }
    if !hostless && (slashes || (u.protocol.is_some() && !is_slashed(&written))) {
        rest = u.take_host(rest, url)?;
    }
    if !hostless {
        rest = escape(&rest);
    }
    rest.truncate(rest.find('#').unwrap_or(rest.len()));
    // A path of `/` where a host has none, before its query.
    if (rest.is_empty() || rest.starts_with('?')) && is_slashed(&protocol) && u.hostname.as_ref().is_some_and(|h| !h.is_empty()) {
        rest.insert(0, '/');
    }
    u.path = Some(rest).filter(|p| !p.is_empty());
    Ok(u)
}

impl LegacyUrl {
    /// Takes the host off the start of `rest`; gives what is after it.
    fn take_host(&mut self, rest: String, url: &str) -> Result<String> {
        let mut rest = rest;
        let (mut at, mut end) = (None, None);
        // Up to the first character that ends a host; tabs and line ends in it are dropped.
        let mut i = 0;
        while let Some(c) = rest[i..].chars().next() {
            match c {
                '\t' | '\n' | '\r' => {
                    rest.remove(i);
                    continue;
                }
                ' ' | '"' | '%' | '\'' | ';' | '<' | '>' | '\\' | '^' | '`' | '{' | '|' | '}' => end = end.or(Some(i)),
                '#' | '/' | '?' => {
                    end = end.or(Some(i));
                    break;
                }
                '@' => (at, end) = (Some(i), None),
                _ => {}
            }
            i += c.len_utf8();
        }
        if let Some(at) = at {
            decode_uri_component(&rest[..at])?;
        }
        let end = end.unwrap_or(rest.len());
        let mut host = rest[at.map_or(0, |a| a + 1)..end].to_string();
        let mut rest = rest.split_off(end);

        let digits = host.len() - host.trim_end_matches(|c: char| c.is_ascii_digit()).len();
        let colon = host.len() - digits;
        if host[..colon].ends_with(':') {
            self.port = Some(host.split_off(colon)).filter(|p| !p.is_empty());
            host.pop();
        }
        let bracketed = host.starts_with('[') && host.ends_with(']');
        if !bracketed && let Some(bad) = host.find(['/', '\\', '#', '?', ':']) {
            rest = format!("/{}{rest}", host.split_off(bad));
        }
        host = if host.encode_utf16().count() > 255 { String::new() } else { host.to_lowercase() };
        if !host.is_empty() {
            if bracketed {
                if host.contains(['\0', '\t', '\n', '\r', ' ', '#', '%', '/', '<', '>', '?', '@', '\\', '^', '|']) {
                    return Err(invalid(url));
                }
            } else {
                if !host.is_ascii() {
                    host = idna::domain_to_ascii(&host).unwrap_or_default();
                }
                if host.is_empty() || host.contains(['\0', '\t', '\n', '\r', ' ', '#', '%', '/', ':', '<', '>', '?', '@', '[', '\\', ']', '^', '|']) {
                    return Err(invalid(url));
                }
            }
        }
        self.host = Some(format!("{host}{}", self.port.as_ref().map(|p| format!(":{p}")).unwrap_or_default()));
        self.hostname = Some(if bracketed && host.len() > 1 { host[1..host.len() - 1].to_string() } else { host });
        if bracketed && !rest.starts_with('/') {
            rest.insert(0, '/');
        }
        Ok(rest)
    }
}

/// `/^(\/\/?(?!\/)[^?\s]*)(\?[^\s]*)?$/`.
fn is_simple_path(s: &str) -> bool {
    s.starts_with('/') && !s.starts_with("///") && !s.contains(is_space)
}
/// `/^\/\/[^@/]+@[^@/]+/`, of what starts with `//`.
fn has_user_and_host(s: &str) -> bool {
    let mut parts = s[2..].splitn(2, ['@', '/']);
    let user = parts.next().unwrap_or("");
    !user.is_empty() && s[2 + user.len()..].starts_with('@') && parts.next().is_some_and(|h| !h.is_empty() && !h.starts_with(['@', '/']))
}
/// What RFC 2396 wants escaped, and the single quote.
fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\t' | '\n' | '\r' | ' ' | '"' | '\'' | '<' | '>' | '\\' | '^' | '`' | '{' | '|' | '}' => out.push_str(&format!("%{:02X}", u32::from(c))),
            _ => out.push(c),
        }
    }
    out
}
