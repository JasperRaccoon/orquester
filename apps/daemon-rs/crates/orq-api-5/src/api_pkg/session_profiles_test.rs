//! Port of packages/api/src/session-profiles.test.ts
use super::super::{DeleteSessionProfileOptions, HttpApiClientOptions, HttpOrquesterApiClient};
use super::*;
use rt::fetch::{BodyInit, Headers, RequestInit, Response, ResponseInit, fetch_fn};
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

struct Seen {
    /// `METHOD path`, without the origin.
    call: String,
    content_type: Option<String>,
    auth: Option<String>,
    body: BodyInit,
}

fn client(base_url: &str) -> (HttpOrquesterApiClient, Rc<RefCell<Vec<Seen>>>) {
    let seen = Rc::new(RefCell::new(Vec::new()));
    let log = seen.clone();
    let fetch = fetch_fn(move |url: String, init: RequestInit| {
        let headers = Headers::new(init.headers).unwrap();
        let header = |name: &str| headers.get(name).map(str::to_owned);
        log.borrow_mut().push(Seen {
            call: format!("{} {}", init.method.as_deref().unwrap_or("GET"), url.replacen("http://d", "", 1)),
            content_type: header("Content-Type"),
            auth: header("Authorization"),
            body: init.body,
        });
        // `{ok: true}` in TS. The two answers that must be whole to be read here, an item's detail and the workflows that use a
        // profile, find their fields in it too.
        let answer = json!({ "ok": true, "kind": "plugin", "item": {}, "plugin": {}, "version": 1, "profileId": "", "workflows": [] });
        async move { Response::from_json(&answer, ()) }
    });
    (HttpOrquesterApiClient::new(HttpApiClientOptions { base_url: base_url.into(), password: Some("tok".into()), fetch: Some(fetch) }), seen)
}
fn calls(seen: &RefCell<Vec<Seen>>) -> Vec<String> {
    seen.borrow().iter().map(|call| call.call.clone()).collect()
}
fn request<T: serde::de::DeserializeOwned>(value: Value) -> T {
    rt::json::from_value(value).unwrap()
}

/// encodes ids into their paths
#[test]
fn encodes_ids_into_their_paths() {
    assert_eq!(session_profile_routes::LIST, "/api/session-profiles");
    assert_eq!(session_profile_routes::item("p 1", "a/b"), "/api/session-profiles/p%201/items/a%2Fb");
    assert_eq!(session_profile_routes::item_enabled("p", "i"), "/api/session-profiles/p/items/i/enabled");
    assert_eq!(session_profile_routes::prepare_status("p"), "/api/session-profiles/p/prepare-status");
}

/// validates scopes: non-empty, known agents, one agent for plugins and hooks, no OpenCode hooks
#[test]
fn validates_scopes() {
    use SessionProfileItemKind::{Hook, Mcp, Plugin, Skill};
    let valid = |kind, scope: Value| assert_eq!(session_profile_scope_problem(kind, &scope), None, "{scope}");
    let refused = |kind, scope: Value, why: &str| {
        let problem = session_profile_scope_problem(kind, &scope).unwrap();
        assert!(problem.contains(why), "{scope}: {problem}");
    };
    valid(Skill, json!("all"));
    valid(Mcp, json!(["claude", "grok"]));
    refused(Skill, json!([]), "non-empty");
    refused(Skill, json!(["cursor"]), "unknown agent");
    refused(Skill, json!(["claude", "claude"]), "twice");
    refused(Plugin, json!("all"), "exactly one agent");
    refused(Hook, json!(["claude", "codex"]), "exactly one agent");
    valid(Plugin, json!(["opencode"]));
    refused(Hook, json!(["opencode"]), "no hooks");
}

/// sends every call to its route with its method, body and bearer
#[rt::test]
async fn sends_every_call_to_its_route_with_its_method_body_and_bearer() {
    let (api, seen) = client("http://d/");
    api.list_session_profiles().await.unwrap();
    api.get_session_profile("p1").await.unwrap();
    api.create_session_profile(&request(json!({ "name": "Dev" }))).await.unwrap();
    api.update_session_profile("p1", &request(json!({ "revision": "2", "name": "D" }))).await.unwrap();
    api.delete_session_profile("p1", "3", &Default::default()).await.unwrap();
    api.duplicate_session_profile("p1", &Default::default()).await.unwrap();
    api.get_session_profile_item("p1", "i1").await.unwrap();
    let command = json!({ "revision": "1", "draft": { "kind": "command", "document": { "name": "x", "frontmatter": {}, "body": "" } } });
    api.create_session_profile_item("p1", &request(command)).await.unwrap();
    let hook = json!({ "revision": "1", "draft": { "kind": "hook", "agents": ["claude"], "hook": { "event": "Stop", "command": "n" } } });
    api.update_session_profile_item("p1", "i1", &request(hook)).await.unwrap();
    api.delete_session_profile_item("p1", "i1", "4").await.unwrap();
    api.set_session_profile_item_enabled("p1", "i1", "5", false).await.unwrap();
    api.read_session_profile_instructions("p1").await.unwrap();
    api.write_session_profile_instructions("p1", "6", "hi").await.unwrap();
    api.get_session_profile_prepare_status("p1").await.unwrap();

    assert_eq!(
        calls(&seen),
        [
            "GET /api/session-profiles",
            "GET /api/session-profiles/p1",
            "POST /api/session-profiles",
            "PUT /api/session-profiles/p1",
            "DELETE /api/session-profiles/p1?revision=3",
            "POST /api/session-profiles/p1/duplicate",
            "GET /api/session-profiles/p1/items/i1",
            "POST /api/session-profiles/p1/items",
            "PUT /api/session-profiles/p1/items/i1",
            "DELETE /api/session-profiles/p1/items/i1?revision=4",
            "POST /api/session-profiles/p1/items/i1/enabled",
            "GET /api/session-profiles/p1/instructions",
            "PUT /api/session-profiles/p1/instructions",
            "GET /api/session-profiles/p1/prepare-status",
        ]
    );
    let seen = seen.borrow();
    assert!(seen.iter().all(|call| call.auth.as_deref() == Some("Bearer tok")));
    let body = |index: usize| seen[index].body.json().unwrap();
    assert_eq!(body(3), json!({ "revision": "2", "name": "D" }));
    assert_eq!(body(5), json!({}));
    assert_eq!(body(10), json!({ "revision": "5", "enabled": false }));
    assert_eq!(body(12), json!({ "revision": "6", "text": "hi" }));
}

/// the delete guard: expectWorkflowUses rides the delete (empty: none); the workflow uses are read from the reference index
#[rt::test]
async fn the_delete_guard_rides_the_delete() {
    let (api, seen) = client("http://d/");
    let expecting = |ids: &[&str]| DeleteSessionProfileOptions { expect_workflow_uses: Some(ids.iter().map(|&id| id.into()).collect()) };
    api.delete_session_profile("p1", "3", &expecting(&[])).await.unwrap();
    api.delete_session_profile("p1", "3", &expecting(&["wf_1", "wf 2"])).await.unwrap();
    api.get_profile_workflow_references("p 1").await.unwrap();
    assert_eq!(
        calls(&seen),
        [
            "DELETE /api/session-profiles/p1?revision=3&expectWorkflowUses=",
            "DELETE /api/session-profiles/p1?revision=3&expectWorkflowUses=wf_1%2Cwf%202",
            "GET /api/workflow-references/profiles/p%201",
        ]
    );
}

/// sends the import, copy, plugin and export calls to their routes; uploads as raw octet-stream bodies
#[rt::test]
async fn sends_the_import_copy_plugin_and_export_calls_uploads_as_raw_bodies() {
    let (api, seen) = client("http://d");
    let bytes = BodyInit::from(vec![80, 75, 3, 4]);
    api.get_session_profile_global_source("p1", SessionProfileAgentId::Codex).await.unwrap();
    let from_global = json!({ "revision": "1", "agent": "claude", "itemIds": ["skill:a"], "instructions": "append" });
    api.import_session_profile_from_global("p1", &request(from_global.clone())).await.unwrap();
    api.scan_session_profile_git_import("p1", &request(json!({ "url": "https://github.com/o/r" }))).await.unwrap();
    api.scan_session_profile_upload("p1", "skills.zip", bytes.clone()).await.unwrap();
    api.take_session_profile_import("p1", "imp 1", &request(json!({ "revision": "2", "picks": ["."] }))).await.unwrap();
    let copied = json!({ "revision": "3", "fromProfileId": "p2", "itemIds": ["i"] });
    api.copy_session_profile_items("p1", &request(copied)).await.unwrap();
    let plugin = json!({ "revision": "4", "agent": "claude", "source": { "type": "marketplace", "marketplace": "m", "plugin": "x" } });
    api.add_session_profile_plugin("p1", &request(plugin)).await.unwrap();
    api.export_session_profile("p1").await.unwrap();
    api.import_session_profile("dev.zip", bytes.clone()).await.unwrap();
    assert_eq!(
        calls(&seen),
        [
            "GET /api/session-profiles/p1/imports/global?agent=codex",
            "POST /api/session-profiles/p1/imports/global",
            "POST /api/session-profiles/p1/imports/git",
            "POST /api/session-profiles/p1/imports/upload?name=skills.zip",
            "POST /api/session-profiles/p1/imports/imp%201",
            "POST /api/session-profiles/p1/copy-from",
            "POST /api/session-profiles/p1/plugins",
            "GET /api/session-profiles/p1/export",
            "POST /api/session-profiles/import?name=dev.zip",
        ]
    );
    let seen = seen.borrow();
    assert!(seen.iter().all(|call| call.auth.as_deref() == Some("Bearer tok")));
    for upload in [3, 8] {
        assert_eq!(seen[upload].content_type.as_deref(), Some("application/octet-stream"));
    }
    // The very bytes that were given, not a copy.
    let (BodyInit::Bytes(sent), BodyInit::Bytes(given)) = (&seen[3].body, &bytes) else { panic!("{:?}", seen[3].body) };
    assert_eq!((sent.as_ptr(), sent), (given.as_ptr(), given));
    assert_eq!(seen[1].body.json().unwrap(), from_global);
}

/// throws on a refusal (a 409 conflict included)
#[rt::test]
async fn throws_on_a_refusal() {
    let fetch = fetch_fn(|_, _| async {
        let init = ResponseInit { status: 409, status_text: "Conflict".into(), ..Default::default() };
        Response::from_json(&json!({ "error": { "code": "PROFILE_CONFLICT", "message": "m" } }), init)
    });
    let api = HttpOrquesterApiClient::new(HttpApiClientOptions { base_url: "http://d".into(), password: None, fetch: Some(fetch) });
    let error = api.update_session_profile("p1", &request(json!({ "revision": "1" }))).await.unwrap_err();
    assert_eq!(error.message(), "Orquester API request failed: 409 Conflict");
}
