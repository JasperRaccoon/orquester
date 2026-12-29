//! The to-do, Web Push and daemon-pointing MCP server routes of `src/index.ts`, which its own tests leave out: what each refuses, and with
//! which status.
use crate::support::{LOCAL, body, call, send, server};
use fastify::InjectResponse;
use orq_root_5::push::{PushService, PushServiceOptions};
use orq_root_5::todos::TodoListManager;
use orq_root_7::daemon_index::Services;
use rt::fs::sync;
use rt::json::{Value, parse};
use rt::testing::temp_dir;
use serde_json::json;

const TODOS: &str = "/api/todos";
const SUBSCRIPTIONS: &str = "/api/push/subscriptions";

#[track_caller]
fn assert_refused(response: &InjectResponse, status: i64, code: &str, message: &str) {
    assert_eq!(response.status_code, status, "{}", response.body());
    assert_eq!(body(response), json!({ "code": code, "message": message }));
}

#[rt::test]
async fn the_to_do_routes_answer_the_services_status_under_one_code() {
    let root = temp_dir("orquester-todo-routes-");
    let todos = TodoListManager::new(root.join("todos.json"), None);
    let app = server(&root, Services { todos: Some(todos), ..Services::default() }, LOCAL);

    for query in ["", "?scope=project", "?scope=machine&refKey=w"] {
        assert_refused(&call(&app, "GET", &format!("{TODOS}{query}")).await, 400, "BAD_REQUEST", "scope and refKey required");
    }
    assert_refused(&call(&app, "POST", TODOS).await, 400, "TODO_ERROR", "invalid scope");
    assert_refused(&send(&app, "POST", TODOS, json!({ "scope": "project" })).await, 400, "TODO_ERROR", "refKey required");
    assert_refused(&send(&app, "PUT", "/api/todos/nope", json!({ "name": "x" })).await, 404, "TODO_ERROR", "todo not found");
    assert_refused(&call(&app, "DELETE", "/api/todos/nope").await, 404, "TODO_ERROR", "todo not found");

    // todos.test.ts: "a list whose project or name is no text is refused and not created". The scope and the project are read first.
    let no_project = json!({ "scope": "project", "refKey": 5 });
    assert_refused(&send(&app, "POST", TODOS, no_project).await, 400, "TODO_ERROR", "refKey required");
    let odd = |scope: &str| json!({ "scope": scope, "refKey": "w", "name": 5 });
    assert_refused(&send(&app, "POST", TODOS, odd("x")).await, 400, "TODO_ERROR", "invalid scope");
    assert_refused(&send(&app, "POST", TODOS, odd("project")).await, 400, "TODO_ERROR", "name must be a string");
    assert_refused(&send(&app, "PUT", "/api/todos/nope", json!({ "name": 5 })).await, 404, "TODO_ERROR", "todo not found");

    let made = send(&app, "POST", TODOS, json!({ "scope": "workspace", "refKey": "w", "name": null })).await;
    assert_eq!(made.status_code, 201, "{}", made.body());
    let made = body(&made);
    assert_eq!(made["name"], "Untitled");
    // An absent name keeps the one there is; a blank body is a body.
    let url = format!("{TODOS}/{}", made["id"].as_str().unwrap());
    // todos.test.ts: "a change whose name or body is no text is refused and changes nothing".
    assert_refused(&send(&app, "PUT", &url, json!({ "body": 5 })).await, 400, "TODO_ERROR", "body must be a string");
    let kept = send(&app, "PUT", &url, json!({ "body": "" })).await;
    assert_eq!((kept.status_code, &body(&kept)["name"]), (200, &json!("Untitled")));
    assert_eq!(call(&app, "DELETE", &url).await.status_code, 204);
    assert_eq!(body(&call(&app, "GET", "/api/todos?scope=workspace&refKey=w").await), json!([]));
    app.close().await.unwrap();
}

/// an index that cannot be read refuses every change until the next start
#[rt::test]
async fn a_read_only_to_do_index_refuses_a_create_before_its_name_is_read() {
    let root = temp_dir("orquester-todo-routes-");
    // A directory in the file's place: every read fails, for root too.
    sync::mkdir(&root.join("todos.json"), Default::default()).unwrap();
    let todos = TodoListManager::new(root.join("todos.json"), Some(rt::console::silent()));
    todos.load().await;
    let app = server(&root, Services { todos: Some(todos), ..Services::default() }, LOCAL);
    let refused = send(&app, "POST", TODOS, json!({ "scope": "project", "refKey": "w", "name": 5 })).await;
    let message = "The to-do lists file could not be read, so nothing can be changed until the daemon restarts.";
    assert_refused(&refused, 503, "TODO_ERROR", message);
    app.close().await.unwrap();
}

/// a push subscription needs keys that are text and a public endpoint
#[rt::test]
async fn a_push_subscription_needs_its_keys_and_a_public_endpoint_and_goes_by_that_endpoint() {
    let root = temp_dir("orquester-push-routes-");
    let file = root.join("push.json");
    let push = PushService::new(file.as_str(), None, PushServiceOptions::default());
    let app = server(&root, Services { push: Some(push), ..Services::default() }, LOCAL);

    let endpoint = "https://push.example.com/one";
    let with_endpoint = |endpoint: &str| json!({ "endpoint": endpoint, "keys": { "p256dh": "p", "auth": "a" }, "userAgent": "UA" });
    let with_keys = |keys: Value| json!({ "endpoint": endpoint, "keys": keys });
    let no_text = with_keys(json!({ "p256dh": 7, "auth": "a" }));
    for incomplete in [json!({}), json!({ "endpoint": endpoint }), with_keys(json!({ "p256dh": "p", "auth": "" })), no_text] {
        let refused = send(&app, "POST", SUBSCRIPTIONS, incomplete).await;
        assert_refused(&refused, 400, "INVALID_REQUEST", "endpoint and keys required.");
    }
    for inside in ["http://push.example.com/one", "https://127.0.0.1/one", "https://169.254.169.254/latest"] {
        let refused = send(&app, "POST", SUBSCRIPTIONS, with_endpoint(inside)).await;
        assert_refused(&refused, 400, "INVALID_REQUEST", "endpoint must be a public https URL.");
    }

    let stored = || {
        let config = parse(&sync::read_file_to_string(&file).unwrap()).unwrap();
        config["subscriptions"].as_array().unwrap().iter().map(|row| (row["endpoint"].clone(), row["userAgent"].clone())).collect::<Vec<_>>()
    };
    // The same endpoint twice is one subscription.
    for _ in 0..2 {
        assert_eq!(send(&app, "POST", SUBSCRIPTIONS, with_endpoint(endpoint)).await.status_code, 204);
    }
    assert_eq!(stored(), [(json!(endpoint), json!("UA"))]);
    // The private key stays on the daemon.
    let info = call(&app, "GET", "/api/push/info").await;
    let private = parse(&sync::read_file_to_string(&file).unwrap()).unwrap()["vapid"]["privateKey"].as_str().unwrap().to_owned();
    assert!(!private.is_empty() && !info.body().contains(&private));

    assert_refused(&call(&app, "DELETE", SUBSCRIPTIONS).await, 400, "INVALID_REQUEST", "endpoint required.");
    assert_eq!(send(&app, "DELETE", SUBSCRIPTIONS, json!({ "endpoint": 5 })).await.status_code, 204);
    assert_eq!(stored().len(), 1);
    assert_eq!(send(&app, "DELETE", SUBSCRIPTIONS, json!({ "endpoint": endpoint })).await.status_code, 204);
    assert_eq!(stored(), []);
    app.close().await.unwrap();
}

/// "a server on this daemon's ORQUESTER_PUBLIC_URL is the daemon's own" (daemon-mcp.test.ts)
#[rt::test]
async fn a_server_on_this_daemons_public_url_is_its_own() {
    let root = temp_dir("orquester-daemon-mcp-");
    rt::env::set("ORQUESTER_PUBLIC_URL", " https://orq.example.com ");
    let app = server(&root, Services::default(), LOCAL);
    let check = async |url: &str| {
        let asked = json!({ "agent": "claude", "name": "x", "url": url });
        body(&send(&app, "POST", "/api/agent-profile/daemon-mcp-servers/check", asked).await)
    };
    assert_eq!(check("https://orq.example.com/mcp").await, json!({ "reason": "url" }));
    assert_eq!(check("https://other.example.com/mcp").await, json!({ "reason": null }));
    app.close().await.unwrap();
}
