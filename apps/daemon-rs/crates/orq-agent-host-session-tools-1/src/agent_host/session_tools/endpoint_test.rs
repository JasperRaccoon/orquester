//! No TS counterpart: the endpoint over real loopback requests.
use super::*;
use mcp_sdk::types::Tool;
use rt::Deferred;
use rt::fetch::{RequestInit, Response, fetch};

struct OneTool;
impl SessionToolsListSource for OneTool {
    fn list(&self) -> Rc<[Tool]> {
        Rc::new([Tool { name: "greet".into(), input_schema: json!({ "type": "object" }), ..Tool::default() }])
    }
    fn accepts(&self, name: &str) -> bool {
        name == "greet"
    }
}

/// Answers a call with its thread, name, arguments and call id; `{ wait: true }` waits for its abort.
async fn started(credentials: &Rc<SessionToolCredentials>, waiting: Deferred<()>) -> Rc<SessionToolsEndpoint> {
    start_session_tools_endpoint(SessionToolsEndpointOptions {
        credentials: credentials.clone(),
        list_for: Rc::new(|_| Rc::new(OneTool)),
        invoke: Rc::new(move |scope, call| {
            let waiting = waiting.clone();
            Box::pin(async move {
                if call.arguments["wait"] == true {
                    waiting.resolve(());
                    call.signal.wait().await;
                    return Ok(CallToolResult::error("aborted"));
                }
                Ok(CallToolResult::text(format!("{} {} {} {:?}", scope.thread_id, call.name, call.arguments, call.call_id)))
            })
        }),
        logger: None,
    })
    .await
    .unwrap()
}

async fn post(url: &str, token: Option<&str>, body: &str) -> Response {
    let mut headers = vec![("content-type".to_owned(), "application/json".to_owned()), ("accept".to_owned(), "application/json, text/event-stream".to_owned())];
    headers.extend(token.map(|token| ("authorization".to_owned(), format!("Bearer {token}"))));
    fetch(url, RequestInit { method: Some("POST".into()), headers: HttpHeaders::from(headers).into(), body: body.to_owned().into(), ..Default::default() })
        .await
        .unwrap()
}

fn call(id: i64, name: &str, arguments: Value) -> String {
    let params = json!({ "name": name, "arguments": arguments, "_meta": { "claudecode/toolUseId": "toolu_1" } });
    json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": params }).to_string()
}

const LIST: &str = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#;

#[rt::test]
async fn serves_the_thread_of_the_credential_and_no_one_else() {
    let credentials = Rc::new(SessionToolCredentials::new());
    let endpoint = started(&credentials, Deferred::new()).await;
    let issued = credentials.issue("thread-a");
    let token = Some(issued.token.as_str());

    let listed = post(&endpoint.url, token, LIST).await;
    assert_eq!(listed.status(), 200);
    assert_eq!(listed.text().await.unwrap(), r#"{"result":{"tools":[{"name":"greet","inputSchema":{"type":"object"}}]},"jsonrpc":"2.0","id":1}"#);
    let called: Value = post(&endpoint.url, token, &call(2, "greet", json!({ "a": 1 }))).await.json().await.unwrap();
    assert_eq!(called["result"]["content"][0]["text"], r#"thread-a greet {"a":1} Some("toolu_1")"#);
    let unknown: Value = post(&endpoint.url, token, &call(3, "nope", json!({}))).await.json().await.unwrap();
    assert_eq!(unknown["error"], json!({ "code": -32602, "message": "MCP error -32602: Tool nope not found" }));

    let refused = |status, code, message: &str| (status, json!({ "jsonrpc": "2.0", "error": { "code": code, "message": message }, "id": null }));
    let answer = async |url: &str, token, body: &str| {
        let response = post(url, token, body).await;
        (response.status(), response.json().await.unwrap())
    };
    assert_eq!(answer(&endpoint.url, None, LIST).await, refused(401, -32001, "Unauthorized"));
    assert_eq!(answer(&endpoint.url, token, "{").await, refused(400, -32700, "Parse error"));
    assert_eq!(answer(&format!("{}x", endpoint.url), token, LIST).await, refused(404, -32601, "Not found"));
    let got = fetch(&endpoint.denied_url, RequestInit::default()).await.unwrap();
    assert_eq!((got.status(), got.headers().get("allow")), (405, Some("POST")));
    let denied: Value = post(&endpoint.denied_url, None, LIST).await.json().await.unwrap();
    assert_eq!(denied["result"], json!({ "tools": [] }));
    credentials.revoke_grant(&issued.grant_id);
    assert_eq!(answer(&endpoint.url, token, LIST).await, refused(401, -32001, "Unauthorized"));
    endpoint.close().await;
}

#[rt::test]
async fn a_cancelled_notification_aborts_only_its_own_grants_call() {
    let credentials = Rc::new(SessionToolCredentials::new());
    let waiting = Deferred::new();
    let endpoint = started(&credentials, waiting.clone()).await;
    let (a, b) = (credentials.issue("thread-a"), credentials.issue("thread-b"));
    let (url, token) = (endpoint.url.clone(), a.token.clone());
    let answer = rt::spawn(async move { post(&url, Some(&token), &call(7, "greet", json!({ "wait": true }))).await.json().await.unwrap() });
    waiting.promise().await;
    let cancel = r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":7}}"#;
    assert_eq!(post(&endpoint.url, Some(&b.token), cancel).await.status(), 202);
    assert!(!answer.is_settled());
    assert_eq!(endpoint.in_flight.borrow().len(), 1);
    assert_eq!(post(&endpoint.url, Some(&a.token), cancel).await.status(), 202);
    let answer: Value = answer.await;
    assert_eq!(answer["result"]["content"][0]["text"], "aborted");
    assert!(endpoint.in_flight.borrow().is_empty());
    endpoint.close().await;
}

struct Warnings(Deferred<String>);
impl SessionToolsLogger for Warnings {
    fn warn(&self, message: &str, detail: Option<&Value>) {
        self.0.resolve(format!("{message} {}", json::stringify(&detail)));
    }
}

/// a client that leaves aborts its call
///
/// It leaves during a call, which is aborted and unfiled; within its body, which is logged. And a body too large.
#[rt::test]
async fn a_client_that_leaves_aborts_its_call() {
    let credentials = Rc::new(SessionToolCredentials::new());
    let token = credentials.issue("thread-a").token;
    let (waiting, aborted, warned) = (Deferred::new(), Deferred::new(), Deferred::new());
    let (running, ended) = (waiting.clone(), aborted.clone());
    let endpoint = start_session_tools_endpoint(SessionToolsEndpointOptions {
        credentials,
        list_for: Rc::new(|_| Rc::new(OneTool)),
        invoke: Rc::new(move |_, call| {
            let (running, ended) = (running.clone(), ended.clone());
            Box::pin(async move {
                running.resolve(());
                ended.resolve(call.signal.wait().await.to_string());
                Ok(CallToolResult::text("unheard"))
            })
        }),
        logger: Some(Rc::new(Warnings(warned.clone()))),
    })
    .await
    .unwrap();
    let send = |body: &str, length: usize| {
        let port = endpoint.server.port();
        let client = rt::net::connect((port, "127.0.0.1"));
        let head = "Content-Type: application/json\r\nAccept: application/json, text/event-stream";
        client.write(format!("POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\n{head}\r\nContent-Length: {length}\r\n\r\n{body}"));
        client
    };

    let body = call(1, "greet", json!({}));
    let client = send(&body, body.len());
    waiting.promise().await;
    assert_eq!(endpoint.in_flight.borrow().len(), 1);
    client.destroy();
    assert_eq!(aborted.promise().await, "AbortError: This operation was aborted");

    let client = send("{", 50);
    client.end();
    assert_eq!(warned.promise().await, r#"session-tools endpoint: request failed {"error":"Error: aborted"}"#);
    assert!(endpoint.in_flight.borrow().is_empty());

    let large = post(&endpoint.url, Some(&token), &"a".repeat(MAX_BODY_BYTES + 1)).await;
    assert_eq!(large.status(), 413);
    endpoint.close().await;
}
