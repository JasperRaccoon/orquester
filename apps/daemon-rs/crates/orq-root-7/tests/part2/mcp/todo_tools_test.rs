//! Port of apps/daemon/src/mcp/todo-tools.test.ts
//!
//! The todo tools' `/api/todos` client (unified MCP design 2026-10-15 D-19): the daemon's real todo routes (`create_server`, inject only,
//! nothing listens) over a real `TodoListManager`, reached through the in-process `InjectDaemonApi` exactly as the catalog tools reach them.
use crate::assert_matches_re;
use crate::support::{LOCAL, config, server_with};
use fastify::Fastify;
use orq_api_5::api_pkg::{TodoItemRef, UpdateTodoRequest};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonMethod, DaemonRequestOptions, DaemonResponse};
use orq_mcp_1::mcp::errors::ToolError;
use orq_mcp_1::mcp::result::to_safe_tool_error;
use orq_mcp_1::mcp::todo_tools::{
    TodoDeleteResult, TodoProjection, TodoSelector, TodoToggleResult, create_todo_list, delete_todo_list, toggle_todo_item, update_todo_list,
};
use orq_mcp_3::mcp::testing::{Call, FakeDaemonApi, FakeDaemonApiOverrides};
use orq_mcp_6::mcp::daemon_api::{InjectDaemonApi, InjectDaemonApiOptions};
use orq_root_3::broadcaster::Broadcaster;
use orq_root_5::todos::{TodoListManager, TodoPatch};
use orq_root_7::daemon_index::{ResolvedPaths, Services};
use rt::Result;
use rt::console::silent;
use rt::fs::{MkdirOptions, sync};
use rt::testing::{TempDir, temp_dir};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

fn workspace(workspace: &str) -> TodoSelector {
    TodoSelector { workspace: workspace.into(), project: None }
}
fn project(workspace: &str, project: &str) -> TodoSelector {
    TodoSelector { workspace: workspace.into(), project: Some(project.into()) }
}
fn w() -> TodoSelector {
    workspace("w")
}
fn body(body: &str) -> UpdateTodoRequest {
    UpdateTodoRequest { body: Some(body.into()), name: None }
}
fn name(name: &str) -> UpdateTodoRequest {
    UpdateTodoRequest { name: Some(name.into()), body: None }
}
fn nth(index: i64) -> TodoItemRef {
    TodoItemRef::Index(index as f64)
}
fn text(text: &str) -> TodoItemRef {
    TodoItemRef::Text(text.into())
}

/// A sandbox `<root>/w/p`, the daemon's todo routes over a real store, and the in-process client.
struct Tools {
    root: TempDir,
    todos: Rc<TodoListManager>,
    api: Rc<InjectDaemonApi>,
    app: Fastify,
}
impl Tools {
    fn new() -> Self {
        let root = temp_dir("todo-tools-");
        sync::mkdir(&root.join("w/p"), MkdirOptions::RECURSIVE).unwrap();
        let todos = TodoListManager::new(root.join("todos.json"), Some(silent()));
        let resolved = ResolvedPaths {
            daemon_dir: root.join("daemon"),
            workspaces_meta_file: root.join("workspaces.json"),
            workspaces_dir: RefCell::new(root.path().to_owned()),
            fs_root: RefCell::new(root.path().to_owned()),
            ..Default::default()
        };
        let app = server_with(config(), resolved, Services { todos: Some(todos.clone()), ..Default::default() }, LOCAL);
        let options = InjectDaemonApiOptions::new(&app, Rc::new(Broadcaster::new()), root.path(), root.path());
        Self { root, todos, api: InjectDaemonApi::new(options), app }
    }
    async fn create(&self, sel: &TodoSelector, name: &str) -> Result<TodoProjection> {
        create_todo_list(&*self.api, sel, name).await
    }
    /// The new list of workspace `w`, holding `items`.
    async fn list(&self, name: &str, items: &str) -> String {
        let todo = self.create(&w(), name).await.unwrap();
        self.update(&todo.id, body(items)).await.unwrap();
        todo.id
    }
    async fn update(&self, id: &str, patch: UpdateTodoRequest) -> Result<TodoProjection> {
        update_todo_list(&*self.api, &w(), id, patch).await
    }
    async fn remove(&self, id: &str) -> Result<TodoDeleteResult> {
        delete_todo_list(&*self.api, &w(), id).await
    }
    async fn toggle_item(&self, id: &str, item: TodoItemRef) -> Result<TodoToggleResult> {
        toggle_todo_item(&*self.api, &w(), id, item, None).await
    }
    fn count(&self, scope: &str, ref_key: &str) -> usize {
        self.todos.list(scope, ref_key).len()
    }
    /// The list's body in the store.
    fn stored(&self, id: &str) -> String {
        self.todos.get(id).unwrap().body
    }
    async fn close(self) {
        self.app.close().await.unwrap();
    }
}

/// The message of a `ToolError` refused with `code`.
#[track_caller]
fn refused<T: std::fmt::Debug>(result: Result<T>, code: &str) -> String {
    let error = result.unwrap_err();
    let tool = error.downcast_ref::<ToolError>().unwrap_or_else(|| panic!("not a ToolError: {error:?}"));
    assert_eq!(tool.code, code, "{}", tool.message);
    tool.message.clone()
}

/// invalid names and missing directories reject as PROJECT_NOT_FOUND before creating todos
#[rt::test]
async fn invalid_names_and_missing_directories_reject_before_creating_todos() {
    let t = Tools::new();
    sync::mkdir(&t.root.join("escape"), MkdirOptions::RECURSIVE).unwrap();
    for sel in [workspace("../w"), project("w", "../escape"), workspace("missing"), project("w", "missing")] {
        refused(t.create(&sel, "bad").await, "PROJECT_NOT_FOUND");
    }
    assert_eq!(t.count("workspace", "w"), 0);
    assert_eq!(t.count("project", &t.root.join("w/p")), 0);
    assert_eq!(t.count("project", &t.root.join("escape")), 0);
    t.close().await;
}

/// a write names the list's own scope: an id from another scope is NOT_FOUND and nothing changes
#[rt::test]
async fn a_write_names_the_lists_own_scope() {
    let t = Tools::new();
    let list = t.create(&project("w", "p"), "Project list").await.unwrap();
    assert!(refused(t.update(&list.id, name("x")).await, "NOT_FOUND").contains(&list.id));
    assert!(refused(t.remove(&list.id).await, "NOT_FOUND").contains(&list.id));
    assert!(refused(t.toggle_item(&list.id, nth(1)).await, "NOT_FOUND").contains(&list.id));
    assert_eq!(t.todos.get(&list.id).unwrap().name, "Project list");
    assert!(delete_todo_list(&*t.api, &project("w", "p"), &list.id).await.unwrap().deleted);
    assert!(t.todos.get(&list.id).is_none());
    t.close().await;
}

/// toggleItem errors are safe and actionable
#[rt::test]
async fn toggle_item_errors_are_safe_and_actionable() {
    let t = Tools::new();
    let empty = t.create(&w(), "Empty").await.unwrap();
    refused(t.toggle_item(&empty.id, nth(1)).await, "INVALID_ARGUMENT");

    let todo = t.list("Tasks", "- [ ] Alpha\n- [X] Beta\n* [ ] beta").await;
    let unknown = refused(t.toggle_item(&todo, text("Gamma")).await, "INVALID_ARGUMENT");
    for named in ["Gamma", "Alpha", "Beta"] {
        assert!(unknown.contains(named), "{unknown}");
    }
    let ambiguous = refused(t.toggle_item(&todo, text("beta")).await, "INVALID_ARGUMENT");
    assert!(ambiguous.contains("Beta") && ambiguous.contains("beta"), "{ambiguous}");

    // A list that does not exist is NOT_FOUND, named: the id and where the ids are.
    let missing = [
        refused(t.toggle_item("missing", nth(1)).await, "NOT_FOUND"),
        refused(t.update("missing", name("x")).await, "NOT_FOUND"),
        refused(t.remove("missing").await, "NOT_FOUND"),
    ];
    for message in missing {
        assert!(message.contains("missing") && message.contains("list_todos"), "{message}");
    }
    t.close().await;
}

/// a missing list's id is echoed capped and escaped: one short line whatever the caller sent
#[rt::test]
async fn a_missing_lists_id_is_echoed_capped_and_escaped() {
    let t = Tools::new();
    for (id, expected) in [("x".repeat(500), format!("\"{}…\"", "x".repeat(99))), ("a\nb\"c".to_owned(), r#""a\nb\"c""#.to_owned())] {
        let message = refused(t.remove(&id).await, "NOT_FOUND");
        assert!(message.contains(&expected), "{message}");
        assert!(!message.contains('\n') && rt::str16::len(&message) < 200, "{message}");
    }
    t.close().await;
}

/// the routes' other refusals map as the store's always did: 409 CONFLICT, 4xx INVALID_ARGUMENT, a 5xx never echoed
#[rt::test]
async fn the_routes_other_refusals_map_as_the_stores_always_did() {
    let root = temp_dir("todo-tools-fake-");
    sync::mkdir(&root.join("w"), MkdirOptions::RECURSIVE).unwrap();
    let api = FakeDaemonApi::new();
    api.set_roots(&root);
    let refusal = |status: i64, message: &str| DaemonResponse { status, body: json!({ "code": "TODO_ERROR", "message": message }) };
    let listed = json!({
        "id": "t1", "name": "L", "scope": "workspace", "refKey": "w", "body": "- [ ] a",
        "createdAt": "2026-10-15T00:00:00.000Z", "updatedAt": "2026-10-15T00:00:00.000Z"
    });
    api.on(DaemonMethod::Get, "/api/todos", DaemonResponse { status: 200, body: json!([listed]) });
    api.on(DaemonMethod::Put, "/api/todos/t1", refusal(409, "todo changed meanwhile"));
    assert_eq!(refused(update_todo_list(&*api, &w(), "t1", body("")).await, "CONFLICT"), "todo changed meanwhile");
    api.on(DaemonMethod::Post, "/api/todos/t1/toggle", refusal(400, "No task item at index 9."));
    assert_eq!(refused(toggle_todo_item(&*api, &w(), "t1", nth(9), None).await, "INVALID_ARGUMENT"), "No task item at index 9.");
    let toggle = Call { method: DaemonMethod::Post, path: "/api/todos/t1/toggle".into(), query: None, body: Some(json!({ "item": 9 })) };
    assert_eq!(api.calls.borrow().last(), Some(&toggle));
    api.on(DaemonMethod::Delete, "/api/todos/t1", refusal(500, "EACCES /secret/host/path"));
    assert!(!refused(delete_todo_list(&*api, &w(), "t1").await, "INTERNAL").contains("/secret"));
    let query = [("scope".to_owned(), "workspace".to_owned()), ("refKey".to_owned(), "w".to_owned())].into_iter().collect();
    assert_eq!(api.calls.borrow()[0], Call { method: DaemonMethod::Get, path: "/api/todos".into(), query: Some(query), body: None });
}

/// a refusal quotes the caller's item capped and escaped, and a long list's items bounded, never the whole list
#[rt::test]
async fn a_refusal_quotes_the_callers_item_capped_and_escaped_and_the_items_bounded() {
    let t = Tools::new();
    let todo = t.list("Tasks", "- [ ] Alpha\n- [ ] Beta").await;
    let refusal = async |id: &str, item: &str| refused(t.toggle_item(id, text(item)).await, "INVALID_ARGUMENT");
    // An unknown item: its text quoted, at most 100 code points, escaped onto one line; the items still listed.
    let junk = refusal(&todo, &format!("{}\"\n", "q".repeat(101))).await;
    assert_matches_re!(junk, r#""q{99}…""#);
    assert_matches_re!(junk, r"1\. Alpha, 2\. Beta");
    let escaped = refusal(&todo, "say \"hi\"\nnow").await;
    assert!(escaped.contains(r#"say \"hi\"\nnow"#) && !escaped.contains('\n'), "{escaped}");
    // An ambiguous item, two items with the same long text: the quote and each listed item are capped.
    let long = "L".repeat(5_000);
    let twins = t.list("Twins", &format!("- [ ] {long}\n- [ ] {long}")).await;
    let ambiguous = refusal(&twins, &long).await;
    assert_matches_re!(ambiguous, r#""L{99}…""#);
    assert_matches_re!(ambiguous, r"1\. L+…, 2\. L+…");
    assert!(!ambiguous.contains(&long), "suggestions stay bounded");
    t.close().await;
}

/// the longest refusal there can be ends whole under the error cap, whatever the input: the quote escaped at its longest, 40 items at their cap
#[rt::test]
async fn the_longest_refusal_there_can_be_ends_whole_under_the_error_cap() {
    let t = Tools::new();
    // The quote clips to 100 code points and THEN escapes: a control character is six characters, so a quote takes up to 602. The ambiguous
    // template is the longest one; two items share the control-character text.
    let control = "\u{1}".repeat(100);
    let mut lines: Vec<_> = (0..80).map(|i| format!("- [ ] {i} {}", "w".repeat(300))).collect();
    lines[0] = format!("- [ ] {control}");
    lines[1] = lines[0].clone();
    let wide = t.list("Wide", &lines.join("\n")).await;
    let ambiguous = refused(t.toggle_item(&wide, text(&control)).await, "INVALID_ARGUMENT");
    assert!(ambiguous.contains(&format!("\"{}\"", "\\u0001".repeat(100))), "{ambiguous}");
    // TS's other input, a hundred lone surrogates, is no Rust string; another control character is as long and names no item.
    let lone = refused(t.toggle_item(&wide, text(&"\u{2}".repeat(100))).await, "INVALID_ARGUMENT");
    assert!(lone.contains(&format!("\"{}\"", "\\u0002".repeat(100))), "{lone}");
    for message in [ambiguous, lone] {
        assert!(message.contains("80 items"), "{message}");
        let code_points = message.chars().count();
        assert!(code_points <= 4_000, "{code_points} code points");
        // So the backstop (result.rs) never cuts its tail: to_safe_tool_error hands it on untouched.
        let safe = to_safe_tool_error(&ToolError::new("INVALID_ARGUMENT", message.clone()).into());
        assert_eq!(safe.structured_content.message, message);
    }
    t.close().await;
}

/// a toggle is atomic: an edit landing after the tool read the list survives, and concurrent toggles both land
#[rt::test]
async fn a_toggle_is_atomic_an_edit_landing_after_the_read_survives_and_concurrent_toggles_both_land() {
    let t = Tools::new();
    let todo = t.list("Tasks", "- [ ] first\n- [ ] second").await;
    // The user (another client) appends an item right after the tool's scope read, exactly where a read-then-PUT toggle computed its body from
    // the stale copy and wrote the item away.
    let raced = Rc::new(Cell::new(false));
    let racing = FakeDaemonApi::new();
    racing.set_roots(&t.root);
    let (api, todos, once, id) = (t.api.clone(), t.todos.clone(), raced.clone(), todo.clone());
    racing.overrides.replace(FakeDaemonApiOverrides {
        request: Some(Rc::new(move |method, path, options| {
            let (api, todos, once, id) = (api.clone(), todos.clone(), once.clone(), id.clone());
            Box::pin(async move {
                let answer = api.request(method, &path, options).await;
                if method == DaemonMethod::Get && path == "/api/todos" && !once.replace(true) {
                    let more = format!("{}\n- [ ] added meanwhile", todos.get(&id).unwrap().body);
                    todos.update(&id, TodoPatch { body: Some(more), ..Default::default() }).await?;
                }
                answer
            })
        })),
        ..Default::default()
    });
    let toggled = toggle_todo_item(&*racing, &w(), &todo, nth(1), None).await.unwrap();
    assert!(raced.get());
    assert_eq!(toggled.body, "- [x] first\n- [ ] second\n- [ ] added meanwhile");
    assert_eq!(t.stored(&todo), "- [x] first\n- [ ] second\n- [ ] added meanwhile", "both writes survive");
    // Two toggles at once, different items: both land.
    let (second, third) = futures::join!(t.toggle_item(&todo, text("second")), t.toggle_item(&todo, nth(3)));
    second.unwrap();
    third.unwrap();
    assert_eq!(t.stored(&todo), "- [x] first\n- [x] second\n- [x] added meanwhile");
    t.close().await;
}

/// the toggle route refuses a bad body (400) and an unknown list (404) with the todo envelope
#[rt::test]
async fn the_toggle_route_refuses_a_bad_body_and_an_unknown_list_with_the_todo_envelope() {
    let t = Tools::new();
    let todo = t.create(&w(), "Tasks").await.unwrap();
    let toggle = async |id: &str, body: serde_json::Value| {
        let options = DaemonRequestOptions { body: Some(body), ..Default::default() };
        t.api.request(DaemonMethod::Post, &format!("/api/todos/{id}/toggle"), options).await.unwrap()
    };
    for body in [json!({}), json!({ "item": 0 }), json!({ "item": 1.5 }), json!({ "item": "a", "checked": "yes" })] {
        let res = toggle(&todo.id, body.clone()).await;
        assert_eq!(res.status, 400, "{body}");
        assert_eq!(res.body["code"], "TODO_ERROR");
    }
    assert_eq!(toggle("nope", json!({ "item": 1 })).await.status, 404);
    t.close().await;
}
