//! Port of apps/daemon/src/mcp/errors.test.ts
use super::{ToolError, daemon_error};
use orq_contracts_1::mcp::daemon_api_contract::DaemonResponse;
use rt::re;
use serde_json::{Value, json};

fn error_of(status: i64, body: Value) -> ToolError {
    daemon_error(&DaemonResponse { status, body }, None)
}

/// daemonError reads the chat envelope, the flat shape and a bare string
#[test]
fn reads_the_chat_envelope_the_flat_shape_and_a_bare_string() {
    let a = error_of(409, json!({ "error": { "code": "COMMAND_REJECTED", "message": "busy", "detail": { "x": 1 } } }));
    assert_eq!(a.code, "COMMAND_REJECTED");
    assert_eq!(a.message, "busy");
    assert_eq!(a.detail, Some(json!({ "x": 1 })));
    let b = error_of(400, json!({ "code": "RESUME_UNAVAILABLE", "message": "bad id" }));
    assert_eq!(b.code, "RESUME_UNAVAILABLE");
    assert_eq!(b.message, "bad id");
    let c = error_of(400, json!({ "error": "model is not valid for this agent", "entryId": "codex" }));
    assert_eq!(c.code, "INVALID_ARGUMENT");
    assert_eq!(c.message, "model is not valid for this agent");
    let d = error_of(404, json!("not json"));
    assert_eq!(d.code, "NOT_FOUND");
    assert!(re!("404").test(&d.message));
    let e = error_of(503, Value::Null);
    assert_eq!(e.code, "HOST_UNAVAILABLE");
}

/// a 5xx without a deliberate code never echoes the body (spec §4.5)
#[test]
fn a_5xx_without_a_deliberate_code_never_echoes_the_body() {
    let crash = error_of(500, json!({ "statusCode": 500, "error": "Internal Server Error", "message": "ENOENT: /home/x/secret" }));
    assert_eq!(crash.code, "INTERNAL");
    assert!(!crash.message.contains("/home"));
    // Fastify also serialises an errno's own `code`: that is not a daemon code.
    let errno = error_of(
        500,
        json!({ "statusCode": 500, "code": "ENOENT", "error": "Internal Server Error", "message": "ENOENT: no such file or directory, open '/home/x/secret'" }),
    );
    assert_eq!(errno.code, "INTERNAL");
    assert!(!errno.message.contains("/home"));
    let gateway = error_of(502, json!({ "error": "upstream said /home/x/secret" }));
    assert_eq!(gateway.code, "HOST_UNAVAILABLE");
    assert!(!gateway.message.contains("/home"));
    assert_eq!(error_of(503, json!("Service Unavailable")).code, "HOST_UNAVAILABLE");
    // A caller's fallback still replaces the status-derived error, and still never echoes the body.
    let res = DaemonResponse { status: 500, body: json!({ "message": "EACCES /home/x/secret" }) };
    let upload = daemon_error(&res, Some(("HOST_UNAVAILABLE", "Attachment upload failed.")));
    assert_eq!(upload.code, "HOST_UNAVAILABLE");
    assert_eq!(upload.message, "Attachment upload failed.");
    // A route's own 5xx code is deliberate and passes through.
    let own = error_of(500, json!({ "code": "CONFIG_UNREADABLE", "message": "daemon.json is unreadable; refusing to overwrite it." }));
    assert_eq!(own.code, "CONFIG_UNREADABLE");
    assert!(re!(r"daemon\.json").test(&own.message));
}

/// a 4xx whose body names nothing falls back to the status table and never echoes the body
#[test]
fn a_4xx_whose_body_names_nothing_falls_back_to_the_status_table() {
    let unknown = error_of(405, json!("<html>/home/x/secret</html>"));
    assert_eq!(unknown.code, "INVALID_ARGUMENT");
    assert!(!unknown.message.contains("/home"));
    assert_eq!(error_of(429, Value::Null).code, "TOO_MANY_ATTEMPTS");
}

/// a code-less 4xx with an empty message falls back to the status text, never to an empty message
#[test]
fn a_codeless_4xx_with_an_empty_message_falls_back_to_the_status_text() {
    let fastify = error_of(400, json!({ "statusCode": 400, "error": "Bad Request", "message": "" }));
    assert_eq!(fastify.code, "INVALID_ARGUMENT");
    assert_eq!(fastify.message, "Bad Request");
    let blank = error_of(404, json!({ "statusCode": 404, "error": "Not Found", "message": "   " }));
    assert_eq!(blank.code, "NOT_FOUND");
    assert_eq!(blank.message, "Not Found");
    // No status text to fall back on either: the status-derived message.
    for body in [json!({ "message": "" }), json!({ "error": "" }), json!({ "statusCode": 409, "error": "", "message": "" })] {
        let e = error_of(409, body.clone());
        assert_eq!(e.code, "COMMAND_REJECTED", "{body}");
        assert!(!e.message.trim().is_empty(), "{body}");
    }
    // A non-empty reason is still preferred to the status text.
    let reason = error_of(400, json!({ "statusCode": 400, "error": "Bad Request", "message": "body/title must be string" }));
    assert_eq!(reason.message, "body/title must be string");
}
