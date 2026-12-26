//! Port of apps/daemon/src/boxes/service/connection-check.test.ts
use super::*;
use crate::boxes::service::settings::tailscale_policy_snippet;
use serde_json::json;

/// fetch's own shape: `TypeError("fetch failed")` with the socket error as `cause`.
fn fetch_failed(cause: Error) -> Error {
    Error::type_error("fetch failed").with_cause(cause)
}
fn sys_error_with(code: &str, message: &str) -> Error {
    Error::new(message).with_code(code)
}
fn sys_error(code: &str) -> Error {
    sys_error_with(code, code)
}
/// rt's `AggregateError`: its members are objects.
fn aggregate_error(codes: &[&str]) -> Error {
    let errors: Vec<Value> = codes.iter().map(|code| json!({ "message": code, "code": code })).collect();
    Error::named("AggregateError", "").with_prop("errors", errors)
}

fn local() -> BoxLocalTailscale {
    BoxLocalTailscale {
        installed: true,
        running: true,
        dns_name: Some("my-pc.tail1234.ts.net".into()),
        tailnet_ip: Some("100.64.0.7".into()),
        serve_port: 10000,
        serving: false,
        operator_ok: None,
        suggested_url: Some("https://my-pc.tail1234.ts.net:10000".into()),
        serve_command: Some("tailscale serve --bg --https=10000 http://127.0.0.1:47831".into()),
    }
}
fn tailscale(serving: bool) -> CheckContext {
    CheckContext { mode: BoxConnectionMode::Tailscale, local: Some(BoxLocalTailscale { serving, ..local() }), daemon_port: Some(47831) }
}
fn public() -> CheckContext {
    CheckContext { mode: BoxConnectionMode::PublicUrl, local: None, daemon_port: Some(47831) }
}

/// classifyFetchError: unwraps nested causes and AggregateErrors
#[test]
fn classify_fetch_error_unwraps_nested_causes() {
    use CheckFailureKind::*;
    let cases = [
        (fetch_failed(sys_error_with("ENOTFOUND", "getaddrinfo ENOTFOUND my-pc.tail1234.ts.net")), Dns),
        (fetch_failed(sys_error("EAI_AGAIN")), Dns),
        (fetch_failed(aggregate_error(&["ECONNREFUSED", "ECONNREFUSED"]).with_code("ECONNREFUSED")), Refused),
        (fetch_failed(aggregate_error(&["ECONNREFUSED"])), Refused),
        (Error::named("TimeoutError", "The operation was aborted due to timeout"), Timeout),
        (fetch_failed(sys_error_with("UND_ERR_CONNECT_TIMEOUT", "Connect Timeout Error")), Timeout),
        (fetch_failed(sys_error("ETIMEDOUT")), Timeout),
        (fetch_failed(sys_error("EHOSTUNREACH")), Timeout),
        (fetch_failed(sys_error_with("ERR_TLS_CERT_ALTNAME_INVALID", "Hostname/IP does not match certificate's altnames")), Certificate),
        (fetch_failed(sys_error("CERT_HAS_EXPIRED")), Certificate),
        (fetch_failed(sys_error("UNABLE_TO_VERIFY_LEAF_SIGNATURE")), Certificate),
        (fetch_failed(sys_error("DEPTH_ZERO_SELF_SIGNED_CERT")), Certificate),
        (fetch_failed(sys_error("SELF_SIGNED_CERT_IN_CHAIN")), Certificate),
        (fetch_failed(sys_error("ERR_SSL_WRONG_VERSION_NUMBER")), Certificate),
        (fetch_failed(Error::new("unable to get local issuer certificate")), Certificate),
        (fetch_failed(sys_error_with("ECONNRESET", "read ECONNRESET")), Reset),
        (fetch_failed(Error::new("socket hang up")), Reset),
        (fetch_failed(Error::new("something odd")), Other),
        // Deeper nesting still classifies.
        (fetch_failed(Error::new("wrapper").with_cause(sys_error("ENOTFOUND"))), Dns),
    ];
    for (error, kind) in cases {
        assert_eq!(classify_fetch_error(&error).kind, kind, "{error:?}");
    }
}

/// Tailscale failures name the failed endpoint and the working setup command or URL
#[test]
fn tailscale_failures_name_the_endpoint_and_the_way_out() {
    let url = "https://my-pc.tail1234.ts.net";
    let failed = fetch_failure_message(url, &fetch_failed(sys_error("ERR_TLS_CERT_ALTNAME_INVALID")), &tailscale(false));
    assert!(failed.contains("my-pc.tail1234.ts.net:443"), "{failed}");
    assert!(failed.contains("tailscale serve --bg --https=10000 http://127.0.0.1:47831"), "{failed}");
    let refused = fetch_failure_message(url, &fetch_failed(sys_error("ECONNREFUSED")), &tailscale(true));
    assert!(refused.contains("https://my-pc.tail1234.ts.net:10000"), "{refused}");
    let reset = fetch_failure_message("https://my-pc.tail1234.ts.net:10000", &fetch_failed(sys_error("ECONNRESET")), &tailscale(true));
    assert!(!reset.contains("tailscale serve"), "{reset}");
}

/// public URL failures identify the daemon's reverse-proxy target and HTTP status
#[test]
fn public_url_failures_identify_the_proxy_target_and_status() {
    let url = "https://orq.example.com";
    assert!(fetch_failure_message(url, &fetch_failed(sys_error("ECONNREFUSED")), &public()).contains("127.0.0.1:47831"));
    let status = status_failure_message(url, 502, &public());
    assert!(status.contains("502") && status.contains("127.0.0.1:47831"), "{status}");
}

/// tailscalePolicySnippet: the real Tailscale IP and the configured or serve port
#[test]
fn the_policy_snippet_names_the_ip_and_the_port() {
    let (at_10000, at_10001) = (local(), BoxLocalTailscale { serve_port: 10001, ..local() });
    let known = tailscale_policy_snippet(Some("https://my-pc.tail1234.ts.net:8443"), Some((&at_10000).into()));
    assert!(known.contains(r#""dst": ["100.64.0.7"], "ip": ["tcp:8443"]"#), "{known}");
    assert!(!known.contains("<daemon-tailscale-ip>"));
    assert!(tailscale_policy_snippet(None, Some((&at_10000).into())).contains(r#""tcp:10000""#));
    assert!(tailscale_policy_snippet(None, Some((&at_10001).into())).contains(r#""tcp:10001""#));
    assert!(tailscale_policy_snippet(Some("https://my-pc.tail1234.ts.net"), None).contains(r#""tcp:443""#));
    let unknown = tailscale_policy_snippet(None, None);
    assert!(unknown.contains(r#""dst": ["<daemon-tailscale-ip>"], "ip": ["tcp:10000"]"#), "{unknown}");
    assert!(unknown.contains("Replace <daemon-tailscale-ip>"));
}
