//! Port of apps/daemon/src/devtools.ts: pure helpers of the embedded-DevTools proxy, which reverse-proxies the Chromium debug
//! endpoint so the version-matched DevTools frontend can attach to a browser tab. The routes live with the server, the port
//! ownership in `browsers`.

/// The loopback debug port of `browser.ws_endpoint()` (`ws://127.0.0.1:<port>/devtools/browser/<id>`), or `None`.
pub fn parse_debug_port(ws_endpoint: &str) -> Option<i64> {
    todo!()
}

/// Validate the wildcard tail of /devtools-frontend/:browserId/* before it is appended to the upstream /devtools/ path. `None` for
/// traversal (raw or percent-encoded), backslashes, empty segments and absurd lengths: the upstream also serves /json/*, which
/// must stay unreachable through the proxy.
pub fn sanitize_devtools_path(rest: &str) -> Option<String> {
    todo!()
}

/// Redact credentials from a request URL before it reaches the logs: `?token=` and its percent-encoded form (inside the DevTools
/// iframe's nested `?wss=`), a signed page's `sig=`, and a machine's one-time pairing code.
pub fn redact_url_tokens(url: &str) -> String {
    todo!()
}
