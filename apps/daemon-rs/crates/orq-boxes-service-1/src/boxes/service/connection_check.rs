//! Port of apps/daemon/src/boxes/service/connection-check.ts
//!
//! The connection Check's words: why a box could not reach `<url>` (fetch's "fetch failed" says nothing; its `cause` chain carries the
//! socket, DNS or TLS error), and what to do about it.
use orq_api_5::api_pkg::{BoxConnectionMode, BoxLocalTailscale};
use orq_root_4::boxes::service::errors::error_line;
use rt::url::Url;
use rt::{Error, Regex, re};
use serde_json::Value;
use std::collections::VecDeque;

rt::string_enum! {
    pub enum CheckFailureKind { Dns = "dns", Refused = "refused", Timeout = "timeout", Certificate = "certificate", Reset = "reset", Other = "other" }
}

const CERTIFICATE_CODES: &[&str] = &[
    "ERR_TLS_CERT_ALTNAME_INVALID",
    "CERT_HAS_EXPIRED",
    "UNABLE_TO_VERIFY_LEAF_SIGNATURE",
    "DEPTH_ZERO_SELF_SIGNED_CERT",
    "SELF_SIGNED_CERT_IN_CHAIN",
    "UNABLE_TO_GET_ISSUER_CERT_LOCALLY",
    "CERT_NOT_YET_VALID",
];
const TIMEOUT_CODES: &[&str] = &["ETIMEDOUT", "EHOSTUNREACH", "ENETUNREACH", "UND_ERR_CONNECT_TIMEOUT", "UND_ERR_HEADERS_TIMEOUT", "ABORT_ERR"];

/// A link of an error's cause chain. The members of rt's `AggregateError` are plain objects with the error's fields.
enum Link {
    Error(Error),
    Value(Value),
}
impl Link {
    /// TS `===`: two objects are the same only when they are one.
    fn same(&self, other: &Link) -> bool {
        match (self, other) {
            (Link::Error(a), Link::Error(b)) => a.same(b),
            (Link::Value(a), Link::Value(b)) => !a.is_object() && !a.is_array() && a == b,
            _ => false,
        }
    }
    fn code(&self) -> Option<&str> {
        match self {
            Link::Error(error) => error.code(),
            Link::Value(value) => value.get("code").and_then(Value::as_str),
        }
    }
    fn name(&self) -> Option<&str> {
        match self {
            Link::Error(error) => Some(error.name()),
            Link::Value(value) => value.get("name").and_then(Value::as_str),
        }
    }
    fn message(&self) -> &str {
        match self {
            Link::Error(error) => error.message(),
            Link::Value(value) => value.as_str().or_else(|| value.get("message").and_then(Value::as_str)).unwrap_or_default(),
        }
    }
    fn line(&self) -> String {
        match self {
            Link::Error(error) => error_line(error),
            Link::Value(_) => error_line(&Error::new(self.message())),
        }
    }
}

/// Every error in `error`'s cause chain (and an AggregateError's members), outermost first.
fn chain(error: &Error) -> Vec<Link> {
    let mut seen: Vec<Link> = Vec::new();
    let mut queue = VecDeque::from([Link::Error(error.clone())]);
    while seen.len() < 16
        && let Some(next) = queue.pop_front()
    {
        if matches!(next, Link::Value(Value::Null)) || seen.iter().any(|link| link.same(&next)) {
            continue;
        }
        let (cause, errors) = match &next {
            Link::Error(error) => (error.cause().cloned().map(Link::Error), error.prop("errors")),
            Link::Value(value) => (value.get("cause").cloned().map(Link::Value), value.get("errors")),
        };
        queue.extend(cause);
        queue.extend(errors.and_then(Value::as_array).into_iter().flatten().cloned().map(Link::Value));
        seen.push(next);
    }
    seen
}

/// What [`classify_fetch_error`] makes of a failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClassifiedFetchError {
    pub kind: CheckFailureKind,
    pub detail: String,
}

/// What went wrong under a failed fetch, from the codes, names and messages of its causes (and of an `AggregateError`'s `errors` prop).
pub fn classify_fetch_error(error: &Error) -> ClassifiedFetchError {
    let errors = chain(error);
    let detail = errors.last().map_or_else(|| error_line(error), Link::line);
    let has = |test: &dyn Fn(&str) -> bool| errors.iter().filter_map(Link::code).any(test);
    let said = |pattern: &Regex| errors.iter().map(Link::message).any(|message| !message.is_empty() && pattern.test(message));
    let named = |name: &str| errors.iter().filter_map(Link::name).any(|known| known == name);
    let kind = if has(&|code| matches!(code, "ENOTFOUND" | "EAI_AGAIN" | "EAI_NONAME")) {
        CheckFailureKind::Dns
    } else if has(&|code| CERTIFICATE_CODES.contains(&code) || code.starts_with("ERR_SSL_") || code.starts_with("ERR_TLS_CERT")) || said(re!(r"certificate", "i")) {
        CheckFailureKind::Certificate
    } else if has(&|code| code == "ECONNREFUSED") {
        CheckFailureKind::Refused
    } else if has(&|code| TIMEOUT_CODES.contains(&code)) || named("TimeoutError") || named("AbortError") || said(re!(r"timed? ?out", "i")) {
        CheckFailureKind::Timeout
    } else if has(&|code| matches!(code, "ECONNRESET" | "UND_ERR_SOCKET" | "EPIPE")) || said(re!(r"socket hang up|other side closed", "i")) {
        CheckFailureKind::Reset
    } else {
        CheckFailureKind::Other
    };
    ClassifiedFetchError { kind, detail }
}

/// What a remedy depends on.
#[derive(Clone, Debug, PartialEq)]
pub struct CheckContext {
    pub mode: BoxConnectionMode,
    /// Tailscale on this machine, when known.
    pub local: Option<BoxLocalTailscale>,
    /// The daemon's local HTTP port, when known (the reverse proxy remedy names it).
    pub daemon_port: Option<u16>,
}

/// The host and port of a URL; an unreadable one is all host.
fn host_port(url: &str) -> (String, String) {
    let Ok(parsed) = Url::parse(url) else { return (url.to_owned(), "443".into()) };
    let port = match parsed.port() {
        "" if parsed.protocol() == "http:" => "80",
        "" => "443",
        port => port,
    };
    (parsed.hostname().to_owned(), port.to_owned())
}

fn same_origin(a: &str, b: &str) -> bool {
    matches!((Url::parse(a), Url::parse(b)), (Ok(a), Ok(b)) if a.origin() == b.origin())
}

/// What to do next, or `None` when there is nothing specific to say. `kind` `None` is TS's `"status"`: something answered, but not
/// Orquester.
pub fn check_remedy(url: &str, kind: Option<CheckFailureKind>, context: &CheckContext) -> Option<String> {
    let (host, _) = host_port(url);
    if context.mode == BoxConnectionMode::Tailscale {
        let local = context.local.as_ref()?;
        if !local.installed {
            return Some("Tailscale isn't installed on this machine.".into());
        }
        if !local.running {
            return Some("Tailscale isn't running on this machine.".into());
        }
        if !local.serving {
            let command = local.serve_command.as_deref().filter(|command| !command.is_empty())?;
            return Some(format!("Click \"Set up for me\" or run: {command}"));
        }
        let suggested = local.suggested_url.as_deref().filter(|suggested| !suggested.is_empty())?;
        return (!same_origin(url, suggested)).then(|| format!("Tailscale serves Orquester at {suggested} — use that URL."));
    }
    if kind == Some(CheckFailureKind::Dns) {
        return Some(format!("Point the DNS record for {host} at this server."));
    }
    let target = match context.daemon_port {
        Some(port) if port != 0 => format!("this daemon on 127.0.0.1:{port}"),
        _ => "this daemon's port".into(),
    };
    Some(format!("Make sure the reverse proxy (e.g. Caddy) for {host} forwards to {target}."))
}

fn with_remedy(message: String, remedy: Option<String>) -> String {
    match remedy {
        Some(remedy) => format!("{message} {remedy}"),
        None => message,
    }
}

/// The Check's message for a fetch that threw.
pub fn fetch_failure_message(url: &str, error: &Error, context: &CheckContext) -> String {
    let ClassifiedFetchError { kind, detail } = classify_fetch_error(error);
    let (host, port) = host_port(url);
    let message = match kind {
        CheckFailureKind::Dns => format!("{host} is not reachable: the name doesn't resolve from this machine."),
        CheckFailureKind::Refused => format!("{url} is not reachable: nothing listens on {host}:{port}."),
        CheckFailureKind::Timeout => format!("{url} is not reachable: no answer within 15 s."),
        CheckFailureKind::Certificate => {
            format!("The server at {host}:{port} presented a certificate that isn't for {host} — something other than Orquester answers on that port.")
        }
        CheckFailureKind::Reset => format!("{url} is not reachable: the connection was closed during the handshake."),
        CheckFailureKind::Other => format!("{url} is not reachable: {detail}"),
    };
    with_remedy(message, check_remedy(url, Some(kind), context))
}

/// The Check's message for an answer other than Orquester's 401.
pub fn status_failure_message(url: &str, status: u16, context: &CheckContext) -> String {
    let message = format!("{url} answered {status} — that's not Orquester (expected its 401).");
    with_remedy(message, check_remedy(url, None, context))
}

#[cfg(test)]
#[path = "connection_check_test.rs"]
mod connection_check_test;
