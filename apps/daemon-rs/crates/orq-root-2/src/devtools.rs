//! Port of apps/daemon/src/devtools.ts: pure helpers of the embedded-DevTools proxy, which reverse-proxies the Chromium debug
//! endpoint so the version-matched DevTools frontend can attach to a browser tab. The routes live with the server, the port
//! ownership in `browsers`.
use rt::uri::decode_uri_component;
use rt::url::Url;
use rt::{num, str16};

/// The loopback debug port of `browser.ws_endpoint()` (`ws://127.0.0.1:<port>/devtools/browser/<id>`), or `None`.
pub fn parse_debug_port(ws_endpoint: &str) -> Option<i64> {
    let port = num::number(Url::parse(ws_endpoint).ok()?.port());
    (num::is_integer(port) && port > 0.0 && port < 65536.0).then_some(port as i64)
}

/// Validate the wildcard tail of /devtools-frontend/:browserId/* before it is appended to the upstream /devtools/ path. `None` for
/// traversal (raw or percent-encoded), backslashes, empty segments and absurd lengths: the upstream also serves /json/*, which
/// must stay unreachable through the proxy.
pub fn sanitize_devtools_path(rest: &str) -> Option<String> {
    if rest.is_empty() || str16::len(rest) > 2048 {
        return None;
    }
    let decoded = decode_uri_component(rest).ok()?;
    for candidate in [rest, decoded.as_str()] {
        if candidate.contains(['\\', '\0']) || candidate.split('/').any(|s| matches!(s, "" | "." | "..")) {
            return None;
        }
    }
    Some(rest.to_owned())
}

/// Redact credentials from a request URL before it reaches the logs: `?token=` and its percent-encoded form (inside the DevTools
/// iframe's nested `?wss=`), a signed page's `sig=`, and a machine's one-time pairing code.
pub fn redact_url_tokens(url: &str) -> String {
    let url = rt::re!(r"([?&]token=)[^&]*", "gi").replace(url, "$1[redacted]");
    let url = rt::re!(r"(token%3D)[^&]*", "gi").replace(&url, "$1[redacted]");
    // An agent page's signed URL (`agent_chat/visual_urls`): a capability for its lifetime.
    let url = rt::re!(r"([?&]sig=)[^&]*", "gi").replace(&url, "$1[redacted]");
    // A bring-your-own machine's one-time pairing code (`box_routes.pair`).
    rt::re!(r"(\/api\/boxes\/pair\/)[^/?#]*", "gi").replace(&url, "$1[redacted]")
}

#[cfg(test)]
#[path = "devtools_test.rs"]
mod devtools_test;
