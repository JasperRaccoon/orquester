//! Port of apps/daemon/src/agent-host/adapters/grok/acp/connection.test.ts
//!
//! The ACP handshake's auth-method choice. The rule is a security one: on a home with no `auth.json` the agent advertises ONLY `grok.com`
//! ("Sign in with Grok") and names no default, so "the first advertised method" was a rule for starting an interactive browser login on a
//! headless stdio session nobody can see.
use super::*;

fn initialize(auth_methods: Option<Value>, default_auth_method_id: Option<&str>) -> Value {
    let mut response = json!({ "protocolVersion": 1, "_meta": { "defaultAuthMethodId": default_auth_method_id } });
    if let Some(auth_methods) = auth_methods {
        response["authMethods"] = auth_methods;
    }
    response
}

const AGENT: &str = r#"
  import { createInterface } from "node:readline";
  const response = JSON.parse(process.env.GROK_TEST_INITIALIZE);
  for await (const line of createInterface({ input: process.stdin })) {
    const request = JSON.parse(line);
    process.stdout.write(JSON.stringify({
      jsonrpc: "2.0", id: request.id,
      result: request.method === "initialize" ? response : {}
    }) + "\n");
  }
"#;

/// A real stdio peer supplies the advertised methods, without selecting one.
async fn sent_auth_method(response: Value) -> Option<String> {
    let sent: Rc<RefCell<Vec<Value>>> = Rc::default();
    let frames = sent.clone();
    let connection = AcpConnection::spawn(AcpConnectionOptions {
        on_raw_frame: Some(Rc::new(move |direction, frame| {
            if direction == AcpFrameDirection::Send {
                frames.borrow_mut().push(frame.clone());
            }
        })),
        ..AcpConnectionOptions::new(
            rt::process::node_path(),
            vec!["--input-type=module".into(), "--eval".into(), AGENT.into()],
            Env::from([("GROK_TEST_INITIALIZE".into(), json::stringify(&response))]),
            rt::process::cwd().unwrap(),
            AcpClientInfo { name: "auth-regression".into(), version: "1".into() },
        )
    })
    .unwrap();
    let answer = connection.handshake(AcpHandshakeInput::default()).await;
    connection.stop().await;
    answer.unwrap();
    let sent = sent.borrow();
    let authenticate = sent.iter().find(|frame| frame["method"] == "authenticate")?;
    json::get_str(authenticate, &["params", "methodId"]).map(str::to_owned)
}

/// a bound logged-in home uses the advertised default
#[rt::test]
async fn a_logged_in_home_uses_the_advertised_default() {
    // Verbatim from `01-initialize.ndjson`.
    let methods = json!([
        { "id": "cached_token", "name": "cached_token", "description": "Cached token from ~/.grok/auth.json" },
        { "id": "grok.com", "name": "Grok", "description": "Sign in with Grok" }
    ]);
    assert_eq!(sent_auth_method(initialize(Some(methods), Some("cached_token"))).await.as_deref(), Some("cached_token"));
}

/// an UNAUTHENTICATED home never auto-selects the interactive sign-in
#[rt::test]
async fn an_unauthenticated_home_never_auto_selects_the_sign_in() {
    // README observation 2: the list collapses to grok.com and the default is null. The old fallback picked exactly this.
    let methods = json!([{ "id": "grok.com", "name": "Grok", "description": "Sign in with Grok" }]);
    let sent = sent_auth_method(initialize(Some(methods), None)).await;
    assert_eq!(sent, None, "no `authenticate` is sent; the first model call surfaces the login failure");
}

/// a non-interactive method is preferred when the agent names no default
#[rt::test]
async fn a_non_interactive_method_is_preferred_without_a_default() {
    let methods = json!([
        { "id": "grok.com", "name": "Grok", "description": "Sign in with Grok" },
        { "id": "cached_token", "name": "cached_token" }
    ]);
    assert_eq!(sent_auth_method(initialize(Some(methods), None)).await.as_deref(), Some("cached_token"));
}

/// a default that IS the sign-in is refused, not obeyed
#[rt::test]
async fn a_default_that_is_the_sign_in_is_refused() {
    let methods = json!([{ "id": "grok.com", "name": "Grok" }]);
    assert_eq!(sent_auth_method(initialize(Some(methods), Some("grok.com"))).await, None);
}

/// no advertised methods at all means no authenticate
#[rt::test]
async fn no_advertised_methods_means_no_authenticate() {
    assert_eq!(sent_auth_method(initialize(None, None)).await, None);
}

/// Not in the TS suite: TS only casts the result, so an answer that is no object names no methods and is no failed handshake.
#[rt::test]
async fn an_answer_that_is_no_object_is_a_handshake_without_authenticate() {
    assert_eq!(sent_auth_method(json!("ready")).await, None);
}

/// a warning's detail is redacted like a raw frame
#[rt::test]
async fn a_warnings_detail_is_redacted_like_a_raw_frame() {
    let frame = json!({ "jsonrpc": "2.0", "params": { "env": [{ "name": "API_KEY", "value": "a-secret" }], "path": "/home/me/repo" } });
    let warned: rt::Deferred<Value> = rt::Deferred::new();
    let detail = warned.promise();
    let connection = AcpConnection::spawn(AcpConnectionOptions {
        home_dirs: vec!["/home/me".into()],
        on_warning: Some(Rc::new(move |_, detail| {
            warned.resolve(detail.unwrap().clone());
        })),
        ..AcpConnectionOptions::new(
            rt::process::node_path(),
            vec!["--eval".into(), "console.log(process.env.FRAME); process.stdin.resume();".into()],
            Env::from([("FRAME".into(), json::stringify(&frame))]),
            rt::process::cwd().unwrap(),
            AcpClientInfo { name: "redaction".into(), version: "1".into() },
        )
    })
    .unwrap();
    let detail = detail.await;
    connection.stop().await;
    let params = json!({ "env": [{ "name": "API_KEY", "value": "<redacted>" }], "path": "~/repo" });
    assert_eq!(detail, json!({ "jsonrpc": "2.0", "params": params }));
}
