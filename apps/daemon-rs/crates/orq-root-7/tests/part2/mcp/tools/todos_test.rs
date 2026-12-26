//! Port of apps/daemon/src/mcp/tools/todos.test.ts
//!
//! list_todos / update_todos (unified MCP design 2026-10-15 §4 rows 22 to 23): the ported external behaviour (scopes, results that always fit,
//! whole writes) and the chat rules (own project by default, the gate's matrix, plan mode, no toolset to turn on), through the executor, the
//! in-process client and the daemon's real `/api/todos` routes over a real store.
use crate::assert_matches_re;
use crate::support::{LOCAL, Root, card, cards, chat_of, config, execute, inject_api, list, ok, pluck, refused, server_with, text_of};
use fastify::Fastify;
use orq_api_agent_chat_13::api_pkg::agent_chat::RuntimeMode;
use orq_config_3::config_pkg::{AgentAdapterId, TodoRecord};
use orq_contracts_1::mcp::daemon_api_contract::DaemonApi;
use orq_mcp_catalog_1::mcp::catalog::approval_double::FakeApprovalPort;
use orq_mcp_catalog_1::mcp::catalog::contract::{ApprovalOutcome, ThreadCaller};
use orq_root_5::todos::TodoListManager;
use orq_root_7::daemon_index::{ResolvedPaths, Services};
use rt::console::silent;
use rt::json::{Value, stringify};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const LIST: &str = "list_todos";
const UPDATE: &str = "update_todos";

/// Workspaces `acme` (projects `api`, `web`) and `beta` (project `app`); the daemon's todo routes over a real store.
struct Harness {
    root: Root,
    own: String,
    manager: Rc<TodoListManager>,
    port: Rc<FakeApprovalPort>,
    api: Rc<dyn DaemonApi>,
    app: Fastify,
}
impl Harness {
    fn new() -> Self {
        let root = Root::new("mcp-todos-", &["workspaces/acme/api/src", "workspaces/acme/web", "workspaces/beta/app"]);
        let workspaces_dir = root.join("workspaces");
        let manager = TodoListManager::new(root.join("todos.json"), Some(silent()));
        let resolved = ResolvedPaths {
            daemon_dir: root.join("daemon"),
            workspaces_meta_file: root.join("workspaces.json"),
            workspaces_dir: RefCell::new(workspaces_dir.clone()),
            fs_root: RefCell::new(workspaces_dir.clone()),
            ..Default::default()
        };
        let app = server_with(config(), resolved, Services { todos: Some(manager.clone()), ..Default::default() }, LOCAL);
        let api = inject_api(&app, &workspaces_dir);
        Self { own: format!("{workspaces_dir}/acme/api"), root, manager, port: FakeApprovalPort::new(), api, app }
    }
    /// The chat of `acme/api`, below Full access.
    fn chat(&self) -> ThreadCaller {
        chat_of(&self.own, "Plan", RuntimeMode::ApprovalRequired)
    }
    fn chat_in(&self, runtime_mode: RuntimeMode) -> ThreadCaller {
        ThreadCaller { runtime_mode, ..self.chat() }
    }
    /// An external call that succeeds.
    async fn value(&self, name: &str, args: Value) -> Value {
        self.value_as(None, name, args).await
    }
    async fn value_as(&self, caller: Option<&ThreadCaller>, name: &str, args: Value) -> Value {
        ok(&execute(&self.api, &self.port, caller, name, args).await)
    }
    /// An external call refused with `code`; its message.
    async fn refused(&self, name: &str, args: Value, code: &str) -> String {
        self.refused_as(None, name, args, code).await
    }
    async fn refused_as(&self, caller: Option<&ThreadCaller>, name: &str, args: Value, code: &str) -> String {
        refused(&execute(&self.api, &self.port, caller, name, args).await, code)
    }
    /// A new list in `selector` (`workspace` or `project`); its id.
    async fn create(&self, selector: &str, of: &str, name: &str) -> String {
        text_of(&self.value(UPDATE, json!({ "action": "create", selector: of, "name": name })).await["todo"], "id")
    }
    /// Replaces the body of acme's list `id`.
    async fn write(&self, id: &str, body: &str) -> Value {
        self.value(UPDATE, json!({ "action": "update", "workspace": "acme", "id": id, "body": body })).await
    }
    /// The ids the store lists.
    fn stored(&self, scope: &str, ref_key: &str) -> Vec<String> {
        self.manager.list(scope, ref_key).into_iter().map(|record| record.id).collect()
    }
    fn record(&self, id: &str) -> TodoRecord {
        self.manager.get(id).expect("the list")
    }
    async fn close(self) {
        self.app.close().await.unwrap();
    }
}

fn result_size(value: &Value) -> usize {
    stringify(value).len()
}

/// a project list is keyed by the project path, whichever spelling of the project is given
#[rt::test]
async fn a_project_list_is_keyed_by_the_project_path_whichever_spelling_is_given() {
    let h = Harness::new();
    let by_name = &h.value(UPDATE, json!({ "action": "create", "project": "acme/api", "name": "Bugs" })).await["todo"];
    assert_eq!(by_name["scope"], "project");
    assert_eq!(by_name.get("refKey"), None, "the wire result omits its internal storage key");
    let by_path = h.create("project", &format!("{}/", h.own), "Ideas").await;
    let both = [text_of(by_name, "id"), by_path];
    assert_eq!(h.stored("project", &h.own), both);
    assert_eq!(pluck(&h.value(LIST, json!({ "project": h.own })).await["todos"], "id"), both);
    assert_eq!(h.value(LIST, json!({ "workspace": "acme" })).await["todos"], json!([]), "a workspace list is a different scope");
    h.close().await;
}

/// external callers pass exactly one of workspace or project, and the project must resolve inside the sandbox
#[rt::test]
async fn external_callers_pass_exactly_one_of_workspace_or_project_inside_the_sandbox() {
    let h = Harness::new();
    h.root.mkdir("outside");
    h.refused(LIST, json!({}), "INVALID_ARGUMENT").await;
    let refusals = [
        (json!({ "workspace": "acme", "project": "acme/api" }), "INVALID_ARGUMENT"),
        (json!({ "project": "acme/missing" }), "PROJECT_NOT_FOUND"),
        (json!({ "project": "acme/api/src" }), "PROJECT_NOT_FOUND"),
        (json!({ "project": h.root.join("outside") }), "PATH_NOT_ALLOWED"),
        (json!({ "workspace": "missing" }), "PROJECT_NOT_FOUND"),
        // Empty fields are refused by the schema, never read as omitted.
        (json!({ "workspace": "", "project": "acme/api" }), "INVALID_ARGUMENT"),
    ];
    for (mut args, code) in refusals {
        args["action"] = "create".into();
        args["name"] = "x".into();
        h.refused(UPDATE, args, code).await;
    }
    h.refused(LIST, json!({ "project": "" }), "INVALID_ARGUMENT").await;
    assert_eq!(h.stored("workspace", "acme").len() + h.stored("workspace", "missing").len(), 0, "nothing was created");
    h.close().await;
}

/// each action takes its own fields: a missing one or a stray one is INVALID_ARGUMENT before anything is written
#[rt::test]
async fn each_action_takes_its_own_fields() {
    let h = Harness::new();
    let id = h.create("workspace", "acme", "L").await;
    let cases = [
        (json!({ "action": "create" }), "needs name"),
        (json!({ "action": "create", "name": "x", "body": "- [ ] a" }), "takes no body"),
        (json!({ "action": "update" }), "needs id"),
        (json!({ "action": "update", "id": id }), "name, body or both"),
        (json!({ "action": "update", "id": id, "item": 1 }), "takes no item"),
        (json!({ "action": "toggle", "id": id }), "needs item"),
        (json!({ "action": "toggle", "id": id, "item": 1, "body": "" }), "takes no body"),
        (json!({ "action": "delete", "id": id, "name": "x" }), "takes no name"),
    ];
    for (mut args, text) in cases {
        args["workspace"] = "acme".into();
        let message = h.refused(UPDATE, args, "INVALID_ARGUMENT").await;
        assert!(message.contains(text), "{message}");
    }
    assert_eq!(h.record(&id).name, "L");
    h.close().await;
}

/// update renames and replaces the body; toggle ticks one item; delete removes the list
#[rt::test]
async fn update_renames_and_replaces_the_body_toggle_ticks_one_item_delete_removes_the_list() {
    let h = Harness::new();
    let id = h.create("workspace", "acme", "Old").await;
    let body = "Intro\n- [X] Build\nmiddle\n* [ ]   Ship  ";
    let shipped = "Intro\n- [X] Build\nmiddle\n* [x]   Ship  ";
    let updated = h.value(UPDATE, json!({ "action": "update", "workspace": "acme", "id": id, "name": "New", "body": body })).await;
    assert_eq!((&updated["todo"]["name"], &updated["todo"]["body"]), (&json!("New"), &json!(body)));
    let toggles = [
        (json!({ "item": 2 }), json!({ "id": id, "item": "Ship", "checked": true, "body": shipped })),
        (json!({ "item": "build", "checked": true }), json!({ "id": id, "item": "Build", "checked": true, "body": shipped })),
        (json!({ "item": "ship", "checked": false }), json!({ "id": id, "item": "Ship", "checked": false, "body": body })),
    ];
    for (mut args, expected) in toggles {
        args["action"] = "toggle".into();
        args["workspace"] = "acme".into();
        args["id"] = id.as_str().into();
        assert_eq!(h.value(UPDATE, args).await, expected);
    }
    let delete = json!({ "action": "delete", "workspace": "acme", "id": id });
    assert_eq!(h.value(UPDATE, delete.clone()).await, json!({ "deleted": true, "id": id }));
    assert!(h.manager.get(&id).is_none());
    assert!(h.refused(UPDATE, delete, "NOT_FOUND").await.contains("list_todos shows the ids"));
    h.close().await;
}

/// list_todos keeps one result: the oldest lists are left out first, and the result says so and how many
#[rt::test]
async fn list_todos_keeps_one_result_the_oldest_lists_left_out_first() {
    let h = Harness::new();
    for i in 0..12 {
        let id = h.create("workspace", "acme", &format!("List {i}")).await;
        h.write(&id, &format!("- [ ] {}", "x".repeat(6_000))).await;
    }
    let stored = h.manager.list("workspace", "acme");
    let result = h.value(LIST, json!({ "workspace": "acme" })).await;
    let todos = list(&result["todos"]);
    assert_eq!(result["truncated"], true);
    assert!(!todos.is_empty() && todos.len() < stored.len(), "{} kept", todos.len());
    let left_out = stored.len() - todos.len();
    let newest = &stored[left_out..];
    let ids: Vec<_> = newest.iter().map(|record| record.id.clone()).collect();
    assert_eq!(pluck(&result["todos"], "id"), ids, "the newest lists, still oldest first");
    assert_eq!(result["omittedLists"], left_out, "how many lists were left out");
    for (todo, record) in todos.iter().zip(newest) {
        assert_eq!((&todo["body"], todo.get("bodyTruncated")), (&json!(record.body), None));
    }
    assert!(result_size(&result) <= 60_000, "{} bytes", result_size(&result));
    let small = h.value(LIST, json!({ "project": "acme/api" })).await;
    assert_eq!(small, json!({ "todos": [] }), "a small set is whole and says nothing about truncation");
    h.close().await;
}

/// list_todos: a newest list too big for a result on its own keeps its name and the head of its body, marked bodyTruncated
#[rt::test]
async fn a_newest_list_too_big_for_a_result_keeps_its_name_and_the_head_of_its_body() {
    let h = Harness::new();
    let id = h.create("workspace", "acme", "Huge").await;
    let body = format!("- [ ] {}", "y".repeat(70_000));
    h.write(&id, &body).await;
    let result = h.value(LIST, json!({ "workspace": "acme" })).await;
    let only = &result["todos"][0];
    assert_eq!(result["truncated"], true);
    assert_eq!(only["id"], id);
    let head = text_of(only, "body");
    assert!(body.starts_with(&head) && !head.is_empty());
    assert_eq!(only["bodyTruncated"], true);
    assert_eq!(result.get("omittedLists"), None);
    assert!(result_size(&result) <= 60_000);
    h.close().await;
}

/// toggle on a 3 000-item list: the toggle is whole, its result one result marked bodyTruncated; a same-state retry writes nothing
#[rt::test]
async fn toggle_on_a_long_list_is_whole_and_a_same_state_retry_writes_nothing() {
    let h = Harness::new();
    let id = h.create("workspace", "acme", "Backlog").await;
    let lines: Vec<_> = (1..=3_000).map(|i| format!("- [ ] task {i}: 項目 \"quoted\" \\ {}", "x".repeat(10))).collect();
    let body = lines.join("\n");
    let ticked = body.replacen("- [ ] task 2:", "- [x] task 2:", 1);
    h.write(&id, &body).await;
    let toggle = json!({ "action": "toggle", "workspace": "acme", "id": id, "item": 2 });
    let result = h.value(UPDATE, toggle.clone()).await;
    assert_eq!((&result["id"], &result["checked"], &result["bodyTruncated"]), (&json!(id), &json!(true), &json!(true)));
    assert!(result_size(&result) <= 60_000);
    assert!(text_of(&result, "body").contains("- [x] task 2:"));
    assert_eq!(h.record(&id).body, ticked, "the stored body: item 2 ticked, every other item as it was");
    let updated_at = h.record(&id).updated_at;
    let updates = Rc::new(Cell::new(0));
    let counted = updates.clone();
    let _on_updated = h.manager.lifecycle.updated.on(move |_| counted.set(counted.get() + 1));
    let mut again = toggle;
    again["checked"] = true.into();
    h.value(UPDATE, again).await;
    assert_eq!(updates.get(), 0, "nothing was written");
    assert_eq!(h.record(&id).updated_at, updated_at);
    // A rename keeps the whole body; its result is one result.
    let renamed = h.value(UPDATE, json!({ "action": "update", "workspace": "acme", "id": id, "name": "Renamed" })).await;
    assert_eq!(renamed["todo"]["bodyTruncated"], true);
    assert!(result_size(&renamed) <= 60_000);
    assert_eq!(h.record(&id).body, ticked);
    h.close().await;
}

/// a name too long for any result is the one thing cut, never the id
#[rt::test]
async fn a_name_too_long_for_any_result_is_the_one_thing_cut() {
    let h = Harness::new();
    let name = "N".repeat(70_000);
    let created = h.value(UPDATE, json!({ "action": "create", "workspace": "acme", "name": name })).await;
    assert!(result_size(&created) <= 60_000);
    assert_matches_re!(text_of(&created["todo"], "name"), "^N+…$");
    assert_eq!(h.record(&text_of(&created["todo"], "id")).name, name, "stored whole");
    h.close().await;
}

// Chat callers (§5.2)

/// chat: without workspace or project a call is on this chat's project; its own lists are Act with no card
#[rt::test]
async fn a_chats_call_without_a_target_is_on_its_own_project_with_no_card() {
    let h = Harness::new();
    let chat = h.chat();
    let created = h.value_as(Some(&chat), UPDATE, json!({ "action": "create", "name": "Mine" })).await;
    let id = text_of(&created["todo"], "id");
    assert_eq!(h.stored("project", &h.own), std::slice::from_ref(&id));
    assert_eq!(pluck(&h.value_as(Some(&chat), LIST, json!({})).await["todos"], "id"), std::slice::from_ref(&id));
    h.value_as(Some(&chat), UPDATE, json!({ "action": "update", "id": id, "body": "- [ ] a" })).await;
    // The own workspace's own lists are the chat's too.
    h.value_as(Some(&chat), UPDATE, json!({ "action": "create", "workspace": "acme", "name": "Team" })).await;
    assert_eq!(cards(&h.port), 0, "no card");
    // A chat with no project must say where.
    let homeless = chat_of("", "Plan", RuntimeMode::ApprovalRequired);
    h.refused_as(Some(&homeless), LIST, json!({}), "INVALID_ARGUMENT").await;
    h.close().await;
}

/// chat: another project of the workspace reads freely and acts behind a card below Full access
#[rt::test]
async fn a_chat_reads_another_project_of_its_workspace_freely_and_acts_behind_a_card() {
    let h = Harness::new();
    let id = h.create("project", "acme/web", "Web").await;
    h.value_as(Some(&h.chat()), LIST, json!({ "project": "acme/web" })).await;
    assert_eq!(cards(&h.port), 0, "metadata read: no card");
    let rename = |name: &str| json!({ "action": "update", "project": "acme/web", "id": id, "name": name });
    h.value_as(Some(&h.chat()), UPDATE, rename("Web 2")).await;
    assert_eq!(cards(&h.port), 1);
    assert_eq!(card(&h.port, 0)["family"], "cross-project");
    h.value_as(Some(&h.chat_in(RuntimeMode::FullAccess)), UPDATE, rename("Web 3")).await;
    assert_eq!(cards(&h.port), 1, "Full access acts in its own workspace without a card");
    assert_eq!(h.record(&id).name, "Web 3");
    h.close().await;
}

/// chat: another workspace's own lists (S13 workspace target) — a read below Full access is a card, a write always cards; never grantable
#[rt::test]
async fn a_chats_read_of_another_workspace_below_full_access_is_a_card_and_a_write_always_is() {
    let h = Harness::new();
    let id = h.create("workspace", "beta", "Beta").await;
    h.value(UPDATE, json!({ "action": "update", "workspace": "beta", "id": id, "body": "- [ ] review" })).await;
    let (auto, full) = (h.chat_in(RuntimeMode::Auto), h.chat_in(RuntimeMode::FullAccess));
    // Below Full access: a card, never a refusal (the port double approves it).
    let read = h.value_as(Some(&auto), LIST, json!({ "workspace": "beta" })).await;
    assert_eq!(pluck(&read["todos"], "id"), std::slice::from_ref(&id));
    let read_card = card(&h.port, cards(&h.port) - 1);
    assert_eq!((&read_card["kind"], &read_card["family"]), (&json!("boundary"), &json!("cross-workspace-read")));
    assert_eq!(read_card["grantOptions"], json!([]));
    assert!(text_of(&read_card["scope"], "label").contains("beta"));
    // Full access reads without a card.
    let before = cards(&h.port);
    h.value_as(Some(&full), LIST, json!({ "workspace": "beta" })).await;
    assert_eq!(cards(&h.port), before);
    // A write there always cards, in Full access too, and offers no grant (no project to grant for).
    let toggled = h.value_as(Some(&full), UPDATE, json!({ "action": "toggle", "workspace": "beta", "id": id, "item": 1 })).await;
    assert_eq!(toggled["checked"], true);
    let write_card = card(&h.port, cards(&h.port) - 1);
    assert_eq!(write_card["family"], "cross-project");
    assert_eq!(write_card["grantOptions"], json!([]));
    assert_eq!(write_card.get("targetProjectPath"), None);
    // The chat's own workspace lists: no card.
    let own = cards(&h.port);
    h.value_as(Some(&h.chat()), LIST, json!({ "workspace": "acme" })).await;
    assert_eq!(cards(&h.port), own);
    // A denied card refuses, as for a project target.
    h.port.answer_with(ApprovalOutcome::Denied { approval_id: String::new(), reason: None });
    h.refused_as(Some(&auto), LIST, json!({ "workspace": "beta" }), "APPROVAL_DENIED").await;
    // A workflow-owned chat never acts there.
    let owned = ThreadCaller { workflow_owned: true, ..full };
    let rename = json!({ "action": "update", "workspace": "beta", "id": id, "name": "x" });
    h.refused_as(Some(&owned), UPDATE, rename, "PERMISSION_DENIED").await;
    h.close().await;
}

/// chat: writes are refused while planning; otherwise any chat may use them, nothing to turn on first
#[rt::test]
async fn a_chats_writes_are_refused_while_planning_and_need_nothing_turned_on() {
    let h = Harness::new();
    let planning = ThreadCaller { planning: true, ..h.chat() };
    let message = h.refused_as(Some(&planning), UPDATE, json!({ "action": "create", "name": "x" }), "PERMISSION_DENIED").await;
    assert!(message.contains("planning"), "{message}");
    h.value_as(Some(&planning), LIST, json!({})).await;
    // A chat of any agent, with no settings anywhere: update_todos (once in an off-by-default toolset) just runs.
    for agent_id in [AgentAdapterId::Claude, AgentAdapterId::Codex] {
        let name = format!("from {agent_id}");
        h.value_as(Some(&ThreadCaller { agent_id, ..h.chat() }), UPDATE, json!({ "action": "create", "name": name })).await;
    }
    h.close().await;
}
