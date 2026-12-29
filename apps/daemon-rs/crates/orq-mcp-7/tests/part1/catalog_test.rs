//! Port of apps/daemon/src/mcp/tools/catalog.test.ts
use crate::support::*;
use mcp_sdk::types::CallToolResult;
use orq_api_5::api_pkg::ApprovalKind;
use orq_api_agent_chat_13::api_pkg::agent_chat::{ModelSelection, RuntimeMode, ThreadHead, ThreadSnapshotPayload};
use orq_config_3::config_pkg::AgentAdapterId;
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonMethod};
use orq_mcp_1::mcp::result::ok as ok_result;
use orq_mcp_3::mcp::fixtures::{chat_summary, head, shell_summary, snapshot, stamp};
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_mcp_catalog_1::mcp::catalog::approval_double::FakeApprovalPort;
use orq_mcp_catalog_1::mcp::catalog::contract::{AnyOrquesterTool, ApprovalOutcome, CallContext, CallTurn, ScopeContext, ThreadCaller, ToolCaller};
use orq_mcp_tools_4::mcp::tools::catalog::catalog_family;
use rt::abort::AbortSignal;
use rt::{date, json};
use serde::Serialize;
use serde_json::{Value, json};
use std::rc::Rc;

type Api = Rc<FakeDaemonApi>;

fn tool(name: &str) -> AnyOrquesterTool {
    catalog_family().iter().find(|tool| tool.name == name).unwrap().clone()
}
/// The tool's own `run` on arguments no schema saw; `includeLegacy` is TS's absent-is-false, which only the schema fills in here.
async fn run(api: &Api, caller: impl Into<ToolCaller>, name: &str, args: Value) -> rt::Result<Value> {
    let mut given = json!({ "includeLegacy": false }).as_object().unwrap().clone();
    json::spread(&mut given, &args);
    let now = date::parse("2026-09-22T12:00:00.000Z") as i64;
    let base = ScopeContext { api: api.clone() as Rc<dyn DaemonApi>, signal: AbortSignal::never(), now: Rc::new(move || now), caller: caller.into() };
    let result = tool(name).run(given, CallContext::new(base, CallTurn::external())).await?;
    Ok(Value::Object(result.as_object().expect("a record").clone()))
}
async fn projects(api: &Api, args: Value) -> Value {
    run(api, EXTERNAL, "list_projects", args).await.unwrap()
}
async fn conversations(api: &Api, args: Value) -> Value {
    run(api, EXTERNAL, "list_conversations", args).await.unwrap()
}
async fn agents(api: &Api, args: Value) -> Value {
    run(api, EXTERNAL, "list_agents", args).await.unwrap()
}
fn thread() -> ThreadCaller {
    ThreadCaller { thread_id: "c1".into(), title: "Claude Code".into(), runtime_mode: RuntimeMode::Auto, ..chat_of("/w/acme/api") }
}
fn thread_at(project_path: &str, workspace: &str, runtime_mode: RuntimeMode) -> ThreadCaller {
    ThreadCaller { project_path: project_path.into(), workspace: workspace.into(), runtime_mode, ..thread() }
}
/// The refusal's code and message.
#[track_caller]
fn rejects(result: rt::Result<Value>, code: &str) -> String {
    let error = result.expect_err(code);
    assert_eq!(error.code(), Some(code), "{error}");
    error.message().to_owned()
}

fn workspace(name: &str, count: i64) -> Value {
    json!({ "name": name, "path": format!("/w/{name}"), "projectCount": count })
}
fn project(workspace: &str, name: &str) -> Value {
    json!({ "name": name, "workspace": workspace, "path": format!("/w/{workspace}/{name}") })
}
fn conversation(id: &str, agent: &str, title: &str, at: i64) -> Value {
    json!({ "id": id, "agentRefId": agent, "title": title, "updatedAt": stamp(at) })
}
fn find<'a>(entries: &'a Value, key: &str, wanted: &str) -> &'a Value {
    list(entries).iter().find(|entry| entry[key] == wanted).unwrap()
}
/// A fake with those workspaces, no recent project and no session.
fn listing(workspaces: Value) -> Api {
    let api = FakeDaemonApi::new();
    api.serve("GET", "/api/workspaces", 200, workspaces)
        .serve("GET", "/api/projects/recent", 200, json!([]))
        .serve("GET", "/api/sessions", 200, json!([]));
    api
}
fn serve_projects(api: &Api, workspace: &str, projects: impl Serialize) {
    api.serve("GET", &format!("/api/workspaces/{workspace}/projects"), 200, projects);
}
fn has_warning(result: &Value, parts: [&str; 2]) -> bool {
    list(&result["warnings"]).iter().any(|warning| parts.iter().all(|part| warning.as_str().unwrap().contains(part)))
}

/// list_projects flattens workspaces, hides archived by default, marks recency and open sessions, recent first
#[rt::test]
async fn list_projects_flattens_workspaces() {
    let archived = json!({ "isArchived": true });
    let api = listing(json!([workspace("acme", 2), with(workspace("old", 1), archived.clone())]));
    serve_projects(&api, "acme", json!([project("acme", "api"), with(project("acme", "web"), archived)]));
    serve_projects(&api, "old", json!([project("old", "x")]));
    let mut second = chat_summary();
    second.id = "c2".into();
    let recent = json!([with(project("acme", "api"), json!({ "lastInteractedAt": stamp(5), "interactionCount": 3 }))]);
    api.serve("GET", "/api/projects/recent", 200, recent).serve("GET", "/api/sessions", 200, [chat_summary(), second]);
    let listed = projects(&api, json!({ "includeArchived": false })).await;
    let row = json!({ "workspace": "acme", "name": "api", "path": "/w/acme/api", "isArchived": false, "lastInteractedAt": stamp(5), "openSessions": 2 });
    assert_eq!(listed, json!({ "projects": [row], "workspaces": [{ "name": "acme", "gitAccount": null }] }));
    let all = projects(&api, json!({ "includeArchived": true })).await;
    assert_eq!(pluck(&all["projects"], "path"), ["/w/acme/api", "/w/acme/web", "/w/old/x"]);
    let one = projects(&api, json!({ "workspace": "old", "includeArchived": true })).await;
    assert_eq!(list(&one["projects"]).len(), 1);
}

/// list_projects reports a project of an archived workspace as archived (the daemon's project flag is per-project only)
#[rt::test]
async fn list_projects_archived_workspace() {
    let api = listing(json!([with(workspace("old", 1), json!({ "isArchived": true }))]));
    serve_projects(&api, "old", json!([with(project("old", "x"), json!({ "isArchived": false }))]));
    let listed = projects(&api, json!({ "includeArchived": true })).await;
    let row = json!({ "workspace": "old", "name": "x", "path": "/w/old/x", "isArchived": true, "openSessions": 0 });
    assert_eq!(listed, json!({ "projects": [row], "workspaces": [{ "name": "old", "isArchived": true, "gitAccount": null }] }));
}

/// list_projects orders recent projects newest first, then the rest alphabetically
#[rt::test]
async fn list_projects_order() {
    let api = listing(json!([workspace("zeta", 1), workspace("acme", 3)]));
    serve_projects(&api, "zeta", json!([project("zeta", "a")]));
    serve_projects(&api, "acme", json!([project("acme", "d"), project("acme", "c"), project("acme", "b")]));
    let recent = |workspace, name, at| with(project(workspace, name), json!({ "lastInteractedAt": stamp(at), "interactionCount": 1 }));
    api.serve("GET", "/api/projects/recent", 200, json!([recent("acme", "c", 3), recent("zeta", "a", 7)]));
    let listed = projects(&api, json!({ "includeArchived": false })).await;
    assert_eq!(pluck(&listed["projects"], "path"), ["/w/zeta/a", "/w/acme/c", "/w/acme/b", "/w/acme/d"]);
}

fn chat_agent(id: &str, name: &str) -> Value {
    json!({ "id": id, "kind": "agent", "name": name, "bin": [id], "enabled": true, "installState": "idle", "chat": { "adapter": id } })
}
fn registry(agents: Value) -> Value {
    json!({ "shells": [], "ides": [], "fileExplorers": [], "browsers": [], "agents": agents })
}
fn chat_registry() -> Value {
    let deepseek = json!({ "id": "deepseek", "kind": "agent", "name": "DeepSeek", "bin": ["deepseek"], "enabled": false, "installState": "idle" });
    registry(json!([chat_agent("claude", "Claude Code"), chat_agent("codex", "Codex"), deepseek]))
}
/// The routes `list_agents` reads, with no account.
fn serve_agents(api: &Api, agents: Value, providers: Value) {
    let accounts = json!({ "accounts": [], "defaults": { "claude": null, "codex": null, "grok": null } });
    api.serve("GET", "/api/registry", 200, registry(agents))
        .serve("GET", "/api/agent/providers", 200, json!({ "hostInstanceId": "h", "providers": providers }))
        .serve("GET", "/api/agent-accounts", 200, accounts);
}

/// list_agents returns the catalogue, optionally one agent
#[rt::test]
async fn list_agents_all_or_one() {
    let api = FakeDaemonApi::new();
    serve_agents(&api, json!([chat_agent("claude", "Claude Code"), chat_agent("grok", "Grok Build")]), json!([]));
    let all = agents(&api, json!({ "includeLegacyModels": false })).await;
    assert_eq!(pluck(&all["agents"], "id"), ["claude", "grok"]);
    let one = agents(&api, json!({ "agent": "grok", "includeLegacyModels": false })).await;
    assert_eq!(pluck(&one["agents"], "id"), ["grok"]);
    rejects(run(&api, EXTERNAL, "list_agents", json!({ "agent": "nope", "includeLegacyModels": false })).await, "INVALID_ARGUMENT");
}

/// A fake whose sandbox holds the project directory acme/api, as resolve_project needs.
fn project_api() -> (Root, Api) {
    let root = Root::new("mcp-cat-", &["acme/api"]);
    let api = FakeDaemonApi::new();
    api.set_roots(&root.path);
    (root, api)
}
fn serve_conversations(api: &Api, registry: Value, conversations: &Value) {
    api.serve("GET", "/api/registry", 200, registry).serve(
        "GET",
        "/api/agents/conversations",
        200,
        json!({ "conversations": conversations }),
    );
}

/// list_conversations resolves the project, names each row's agent and flags resumability
#[rt::test]
async fn list_conversations_rows() {
    let (root, api) = project_api();
    let own = root.join("acme/api");
    let rows = json!([
        with(conversation("s1", "claude", "Fix build", 9), json!({ "home": "account", "accountId": "acc-1" })),
        with(conversation("s2", "codex", "Codex chat", 8), json!({ "home": "system" })),
        conversation("s3", "deepseek", "Old", 7),
        with(conversation("s4", "claude", "Other", 6), json!({ "preview": "p", "home": "system" })),
    ]);
    let wanted = own.clone();
    api.serve("GET", "/api/registry", 200, registry(json!([chat_agent("claude", "Claude Code"), chat_agent("codex", "Codex")])))
        .serve_fn("GET", "/api/agents/conversations", move |call| {
            let rows = if query(call, "path").as_ref() == Some(&wanted) { rows.clone() } else { json!([]) };
            reply(200, json!({ "conversations": rows }))
        });
    let listed = conversations(&api, json!({ "project": "acme/api", "limit": 3 })).await;
    let expected = json!([
        { "id": "s1", "agent": "claude", "title": "Fix build", "updatedAt": stamp(9), "home": "account", "accountId": "acc-1", "resumable": true },
        { "id": "s2", "agent": "codex", "title": "Codex chat", "updatedAt": stamp(8), "home": "system", "resumable": true },
        { "id": "s3", "agent": "deepseek", "title": "Old", "updatedAt": stamp(7), "home": "system", "resumable": false },
    ]);
    assert_eq!(listed, json!({ "conversations": expected }));
    let only = conversations(&api, json!({ "project": own, "agent": "codex", "limit": 20 })).await;
    assert_eq!(pluck(&only["conversations"], "id"), ["s2"]);
}

/// list_projects counts each project's own open sessions, terminal tabs included
#[rt::test]
async fn list_projects_open_sessions() {
    let api = listing(json!([workspace("acme", 3)]));
    serve_projects(&api, "acme", json!([project("acme", "api"), project("acme", "web"), project("acme", "docs")]));
    let mut web = chat_summary();
    web.id = "c2".into();
    web.project_path = "/w/acme/web".into();
    web.cwd = "/w/acme/web".into();
    api.serve("GET", "/api/sessions", 200, [chat_summary(), shell_summary(), web]);
    let listed = projects(&api, json!({ "includeArchived": false })).await;
    let counts: Vec<Value> = list(&listed["projects"]).iter().map(|project| json!([project["path"], project["openSessions"]])).collect();
    assert_eq!(counts, [json!(["/w/acme/api", 2]), json!(["/w/acme/docs", 0]), json!(["/w/acme/web", 1])]);
}

/// list_projects leaves out a workspace whose projects cannot be read and names it in warnings; the rest is listed
#[rt::test]
async fn list_projects_unreadable_workspace() {
    let api = listing(json!([workspace("acme", 1), workspace("gone", 1), workspace("zeta", 1)]));
    serve_projects(&api, "acme", json!([project("acme", "api")]));
    let denied = json!({
        "statusCode": 500, "code": "EACCES", "error": "Internal Server Error", "message": "EACCES: permission denied, scandir '/w/gone'",
    });
    api.serve("GET", "/api/workspaces/gone/projects", 500, denied);
    api.on_fn(DaemonMethod::Get, "/api/workspaces/zeta/projects", |_| Err(rt::Error::new("socket hang up /w/zeta")));
    let listed = projects(&api, json!({ "includeArchived": false })).await;
    assert_eq!(listed["projects"], json!([{ "workspace": "acme", "name": "api", "path": "/w/acme/api", "isArchived": false, "openSessions": 0 }]));
    assert_eq!(list(&listed["warnings"]).len(), 2);
    assert!(has_warning(&listed, ["gone", "INTERNAL"]));
    assert!(has_warning(&listed, ["zeta", "HOST_UNAVAILABLE"]));
    assert!(list(&listed["warnings"]).iter().all(|warning| !warning.as_str().unwrap().contains("/w/")));
}

/// a filter naming nothing that exists is refused, not answered with an empty list; an archived workspace says why it is empty
#[rt::test]
async fn a_filter_naming_nothing_is_refused() {
    let api = listing(json!([workspace("acme", 1), with(workspace("old", 1), json!({ "isArchived": true }))]));
    serve_projects(&api, "acme", json!([project("acme", "api")]));
    serve_projects(&api, "old", json!([project("old", "x")]));
    let unknown = run(&api, EXTERNAL, "list_projects", json!({ "workspace": "acm", "includeArchived": false })).await;
    let message = rejects(unknown, "INVALID_ARGUMENT");
    assert!(["acm", "acme", "old"].iter().all(|name| message.contains(name)), "{message}");
    assert!(!calls(&api).iter().any(|call| text_of(call, "path").ends_with("/projects")), "refused before any project read");
    let archived = projects(&api, json!({ "workspace": "old", "includeArchived": false })).await;
    assert_eq!(archived["projects"], json!([]));
    assert!(has_warning(&archived, ["old", "includeArchived"]));
    let row = json!({ "workspace": "old", "name": "x", "path": "/w/old/x", "isArchived": true, "openSessions": 0 });
    assert_eq!(projects(&api, json!({ "workspace": "old", "includeArchived": true })).await["projects"], json!([row]));
    let (_root, conv) = project_api();
    serve_conversations(&conv, chat_registry(), &json!([conversation("s1", "claude", "A", 1), conversation("s2", "gemini", "Legacy", 0)]));
    let of = |agent: &str| json!({ "project": "acme/api", "agent": agent, "limit": 20 });
    rejects(run(&conv, EXTERNAL, "list_conversations", of("cluade")).await, "INVALID_ARGUMENT");
    // Known ids answer honestly: an agent with nothing recorded is an empty list, and an agent a row names is a valid filter.
    assert_eq!(conversations(&conv, of("codex")).await, json!({ "conversations": [] }));
    let legacy = json!({ "id": "s2", "agent": "gemini", "title": "Legacy", "updatedAt": stamp(0), "home": "system", "resumable": false });
    assert_eq!(conversations(&conv, of("gemini")).await["conversations"], json!([legacy]));
}

/// list_conversations: preview is kept, a detect-only agent's row is not resumable, and the agent filter runs before the limit
#[rt::test]
async fn list_conversations_filters_before_the_limit() {
    let (_root, api) = project_api();
    let rows = json!([
        with(conversation("s1", "claude", "In an account home", 9), json!({ "home": "account", "accountId": "acc-1" })),
        with(conversation("s2", "codex", "Codex", 8), json!({ "preview": "the long blurb", "home": "system" })),
        conversation("s3", "deepseek", "Detect-only", 7),
        with(conversation("s4", "claude", "Mine", 6), json!({ "home": "system" })),
        with(conversation("s5", "codex", "Codex again", 5), json!({ "home": "system" })),
    ]);
    serve_conversations(&api, chat_registry(), &rows);
    // Filtered first, then cut: codex's first row, not the first row overall.
    let listed = conversations(&api, json!({ "project": "acme/api", "agent": "codex", "limit": 1 })).await;
    let row = json!({
        "id": "s2", "agent": "codex", "title": "Codex", "preview": "the long blurb", "updatedAt": stamp(8), "home": "system", "resumable": true,
    });
    assert_eq!(listed, json!({ "conversations": [row] }));
}

/// list_conversations fails INTERNAL when the registry cannot be read, as list_agents does, instead of calling every row unresumable
#[rt::test]
async fn an_unreadable_registry_is_internal() {
    let (_root, api) = project_api();
    serve_conversations(&api, Value::Null, &json!([conversation("s1", "claude", "A", 1)]));
    api.serve("GET", "/api/registry", 500, Value::Null);
    for name in ["list_conversations", "list_agents"] {
        let args = json!({ "project": "acme/api", "limit": 20, "includeLegacyModels": false });
        assert_eq!(rejects(run(&api, EXTERNAL, name, args).await, "INTERNAL"), "Could not read the agent registry.", "{name}");
    }
}

/// an empty filter is refused like any unknown one, never read as "no filter"
#[rt::test]
async fn an_empty_filter_is_refused() {
    let (_root, api) = project_api();
    api.serve("GET", "/api/workspaces", 200, json!([workspace("acme", 1)]))
        .serve("GET", "/api/projects/recent", 200, json!([]))
        .serve("GET", "/api/sessions", 200, json!([]));
    serve_projects(&api, "acme", json!([project("acme", "api")]));
    serve_agents(&api, json!([]), json!([]));
    serve_conversations(&api, chat_registry(), &json!([conversation("s1", "claude", "A", 1)]));
    for (name, args) in [
        ("list_projects", json!({ "workspace": "", "includeArchived": false })),
        ("list_agents", json!({ "agent": "", "includeLegacyModels": false })),
        ("list_conversations", json!({ "project": "acme/api", "agent": "", "limit": 20 })),
    ] {
        let message = rejects(run(&api, EXTERNAL, name, args).await, "INVALID_ARGUMENT");
        assert!(rt::re!(r#"^Unknown (workspace|agent) ""\."#).test(&message), "{name}: {message}");
    }
    for def in catalog_family().iter() {
        let filter = if def.name == "list_projects" { "workspace" } else { "agent" };
        assert!(def.input[filter].safe_parse(&json!("")).is_err(), "{}'s schema refuses \"\"", def.name);
    }
}

// list_agents and list_conversations bound themselves under ok()'s 60 000-byte cap.

/// A select option; the second value is its default.
fn select(id: &str, label: &str, values: &[&str], description: Option<&str>) -> Value {
    let option = |(i, value): (usize, &&str)| {
        let mut option = json!({ "id": value, "label": format!("{}{}", value[..1].to_uppercase(), &value[1..]) });
        if i == 1 {
            option["isDefault"] = json!(true);
        }
        option
    };
    let mut select = json!({ "id": id, "label": label, "type": "select" });
    if let Some(description) = description {
        select["description"] = json!(description);
    }
    select["options"] = values.iter().enumerate().map(option).collect();
    select
}

/// `n` OpenCode models, their option descriptors in 22 distinct sets (as on a real host: 389 models, a few dozen sets); `default_at` is
/// flagged default, or none.
fn open_code_catalogue(n: usize, default_at: Option<usize>) -> Vec<Value> {
    let set = |s: usize| {
        let efforts = &["low", "medium", "high", "xhigh", "max"][..2 + s % 4];
        let variant = select("variant", "Reasoning", efforts, Some(&format!("Reasoning depth, profile {}.", s + 1)));
        let mut set = vec![variant, select("agent", "Agent", &["plan", "build"], None)];
        if s >= 11 {
            let description = format!("Trade depth for speed (tier {}).", s - 10);
            set.push(json!({ "id": "fast", "label": "Fast mode", "type": "boolean", "description": description }));
        }
        set
    };
    let model = |i: usize| {
        let mut model = json!({ "slug": open_code_slug(i), "name": format!("Vendor {} Model {i}", i % 40) });
        if default_at == Some(i) {
            model["isDefault"] = json!(true);
        }
        model["capabilities"] = json!({ "optionDescriptors": set(i % 22) });
        model
    };
    (0..n).map(model).collect()
}
fn open_code_slug(i: usize) -> String {
    format!("openrouter/vendor-{}/model-{i}", i % 40)
}
fn provider_row(id: &str, models: impl Serialize, auth: Value, capabilities: Value) -> Value {
    json!({
        "id": id, "refIds": [id], "installed": true, "version": "1.0.0", "status": "ready", "auth": auth, "checkedAt": stamp(0), "slashCommands": [],
        "skills": [], "capabilities": with(json!({ "sessionModelSwitch": "in-session", "showPlanModeToggle": true }), capabilities), "models": models,
    })
}

/// Every chat agent of a real registry over a catalogue whose OpenCode models are `open_code_models`.
fn catalogue_api(open_code_models: Vec<Value>) -> Api {
    let claude_options = json!([
        select("effort", "Effort", &["low", "medium", "high", "max"], Some("How much reasoning the model spends on a turn.")),
        { "id": "thinking", "label": "Thinking", "type": "boolean", "description": "Show the model's summarised reasoning." },
    ]);
    let model = |slug: &str, name: &str, options: Value| json!({ "slug": slug, "name": name, "capabilities": { "optionDescriptors": options } });
    let claude = json!([
        with(model("default", "Default (recommended)", claude_options.clone()), json!({ "isDefault": true })),
        model("opus", "Opus", claude_options.clone()),
        model("sonnet", "Sonnet", claude_options),
        model("haiku", "Haiku", json!([])),
    ]);
    let codex_options = json!([
        select("effort", "Effort", &["low", "medium", "high", "xhigh"], None),
        select("serviceTier", "Service tier", &["flex", "default", "priority"], None),
    ]);
    let slugs = ["gpt-6-astra", "gpt-6-sol", "gpt-6-luna", "gpt-5.6-sol", "gpt-5.5"];
    let mut codex: Vec<Value> = slugs.iter().map(|slug| model(slug, &slug.to_uppercase(), codex_options.clone())).collect();
    codex[0]["isDefault"] = json!(true);
    codex[4]["isLegacy"] = json!(true);
    let grok_options = json!([select("reasoningEffort", "Reasoning", &["low", "high"], None)]);
    let mut grok: Vec<Value> = ["grok-4.6", "grok-4.5"].iter().map(|slug| model(slug, &format!("Grok {}", &slug[5..]), grok_options.clone())).collect();
    grok[0]["isDefault"] = json!(true);
    let row = |id: &str, models: Value| {
        provider_row(id, models, json!({ "status": "authenticated" }), json!({ "reportsContextWindow": true, "compaction": { "type": "native" } }))
    };
    let api = FakeDaemonApi::new();
    let all = json!([
        chat_agent("claude", "Claude Code"), chat_agent("codex", "Codex"), chat_agent("opencode", "OpenCode"), chat_agent("grok", "Grok Build"),
    ]);
    serve_agents(&api, all, json!([row("claude", claude), row("codex", json!(codex)), row("opencode", json!(open_code_models)), row("grok", json!(grok))]));
    api
}

async fn try_list_agents(api: &Api, args: Value) -> rt::Result<Value> {
    run(api, EXTERNAL, "list_agents", with(json!({ "includeLegacyModels": false }), args)).await
}
async fn list_agents(api: &Api, args: Value) -> Value {
    try_list_agents(api, args).await.unwrap()
}
/// The models of the first agent listed.
fn first_models(result: &Value) -> &[Value] {
    list(&result["agents"][0]["models"])
}
/// `[id, [value ids]]` of each option.
fn option_values(model: &Value) -> Value {
    list(&model["options"]).iter().map(|option| json!([option["id"], pluck(&option["values"], "id")])).collect()
}
fn is_omitted(model: &Value) -> bool {
    model["optionsOmitted"] == true && model.get("options").is_none()
}

/// list_agents bounds large catalogues, preserves every model and the default options, and restores named model options
#[rt::test]
async fn list_agents_bounds_large_catalogues() {
    let api = catalogue_api(open_code_catalogue(400, Some(137)));
    let listed = list_agents(&api, json!({})).await;
    assert!(bytes(&listed) <= 60_000);
    assert_eq!(pluck(&listed["agents"], "id"), ["claude", "codex", "opencode", "grok"]);
    let models = &find(&listed["agents"], "id", "opencode")["models"];
    assert_eq!(pluck(models, "slug"), (0..400).map(open_code_slug).collect::<Vec<_>>());
    assert_eq!(models[137]["isDefault"], true);
    assert!(!list(&models[137]["options"]).is_empty());
    assert!(list(models).iter().any(|model| model["optionsOmitted"] == true));
    let named = list_agents(&api, json!({ "agent": "opencode", "model": "openrouter/vendor-39/model-399" })).await;
    let [model] = first_models(&named) else { panic!("one model") };
    assert_eq!(model["slug"], "openrouter/vendor-39/model-399");
    assert_eq!(model.get("optionsOmitted"), None);
    assert_eq!(option_values(model), json!([["variant", ["low", "medium", "high", "xhigh", "max"]], ["agent", ["plan", "build"]]]));
}

/// list_agents reports omitted models while preserving the default and keeping a bounded result
#[rt::test]
async fn list_agents_reports_omitted_models() {
    let api = catalogue_api(open_code_catalogue(1_500, Some(900)));
    let listed = list_agents(&api, json!({})).await;
    assert!(bytes(&listed) <= 60_000);
    let opencode = find(&listed["agents"], "id", "opencode");
    assert_eq!((&opencode["modelsTruncated"], &opencode["modelCount"]), (&json!(true), &json!(1_500)));
    let models = list(&opencode["models"]);
    assert!(!models.is_empty() && models.len() < 1_500);
    let selected = find(&opencode["models"], "slug", "openrouter/vendor-20/model-900");
    assert_eq!(selected["isDefault"], true);
    assert!(!list(&selected["options"]).is_empty());
    assert!(models.iter().filter(|model| model["isDefault"] != true).all(is_omitted));
    let haiku = find(&find(&listed["agents"], "id", "claude")["models"], "slug", "haiku");
    assert_eq!((&haiku["options"], haiku.get("optionsOmitted")), (&json!([]), None));
    let one = list_agents(&api, json!({ "agent": "opencode" })).await;
    assert!(bytes(&one) <= 60_000);
    assert_eq!(one["agents"][0]["modelCount"], 1_500);
    assert!(first_models(&one).len() > models.len());
}

/// list_agents preserves launch-default options when no model has an explicit default flag
#[rt::test]
async fn list_agents_keeps_the_launch_defaults_options() {
    let api = catalogue_api(open_code_catalogue(1_500, None));
    let listed = list_agents(&api, json!({})).await;
    let opencode = find(&listed["agents"], "id", "opencode");
    let models = list(&opencode["models"]);
    assert_eq!(models[0]["slug"], "openrouter/vendor-0/model-0");
    assert_eq!(option_values(&models[0]), json!([["variant", ["low", "medium"]], ["agent", ["plan", "build"]]]));
    assert!(models[1..].iter().all(|model| model["optionsOmitted"] == true));
    assert_eq!(opencode["modelsTruncated"], true);
}

/// list_agents {agent, model}: one model with its full options; a model needs an agent, an unknown one is refused naming valid slugs
#[rt::test]
async fn list_agents_one_model() {
    let api = catalogue_api(open_code_catalogue(400, Some(137)));
    let named = list_agents(&api, json!({ "agent": "codex", "model": "gpt-6-sol" })).await;
    let [model] = first_models(&named) else { panic!("one model") };
    assert_eq!(model["slug"], "gpt-6-sol");
    assert_eq!(pluck(&model["options"], "id"), ["effort", "serviceTier"]);
    // A model named outright is found even when legacy: the flag only trims a listing.
    let legacy = list_agents(&api, json!({ "agent": "codex", "model": "gpt-5.5" })).await;
    let [model] = first_models(&legacy) else { panic!("one model") };
    assert_eq!((&model["slug"], &model["isLegacy"]), (&json!("gpt-5.5"), &json!(true)));
    let message = rejects(try_list_agents(&api, json!({ "model": "gpt-6-sol" })).await, "INVALID_ARGUMENT");
    assert!(rt::re!("model.*agent", "i").test(&message), "{message}");
    let message = rejects(try_list_agents(&api, json!({ "agent": "opencode", "model": "nope" })).await, "INVALID_ARGUMENT");
    let start = "Unknown model \"nope\" for opencode. Valid models: openrouter/vendor-0/model-0, openrouter/vendor-1/model-1, ";
    assert!(message.starts_with(start) && message.ends_with(", ….") && rt::str16::len(&message) < 4_000, "{message}");
    let message = rejects(try_list_agents(&api, json!({ "agent": "nope", "model": "x" })).await, "INVALID_ARGUMENT");
    assert!(message.contains("Unknown agent \"nope\""), "{message}");
    // Still probing: nothing to look up yet, and the refusal says so.
    let probing = catalogue_api(Vec::new());
    let message = rejects(try_list_agents(&probing, json!({ "agent": "opencode", "model": "x" })).await, "INVALID_ARGUMENT");
    assert!(message.contains("Still loading opencode's models"), "{message}");
    assert!(tool("list_agents").input["model"].safe_parse(&json!("")).is_err(), "an empty model is refused like an empty agent");
}

/// list_projects keeps within the result cap: the last projects are left out with their workspaces, and truncated/omitted say how many
#[rt::test]
async fn list_projects_keeps_within_the_cap() {
    let names: Vec<String> = (0..150).map(|i| format!("workspace-{i:03}")).collect();
    let api = listing(names.iter().map(|name| workspace(name, 4)).collect());
    let recent = json!([{ "path": "/w/workspace-149/p3", "lastInteractedAt": stamp(5), "interactionCount": 1 }]);
    api.serve("GET", "/api/projects/recent", 200, recent);
    let mut order = vec!["/w/workspace-149/p3".to_owned()];
    for name in &names {
        let row = |i: usize| with(project(name, &format!("p{i}")), json!({ "repoId": format!("github.com/acme/{name}-p{i}") }));
        serve_projects(&api, name, (0..4).map(row).collect::<Vec<_>>());
        order.extend((0..4).map(|i| format!("/w/{name}/p{i}")));
    }
    let listed = projects(&api, json!({ "includeArchived": false })).await;
    let size = bytes(&listed);
    assert!(size <= 60_000 && size > 59_000, "{size} bytes");
    let paths = pluck(&listed["projects"], "path");
    assert_eq!(paths, order[..paths.len()]);
    assert_eq!((&listed["truncated"], &listed["omitted"]), (&json!(true), &json!(600 - paths.len())));
    let mut shown = pluck(&listed["projects"], "workspace");
    shown.sort();
    shown.dedup();
    assert_eq!(pluck(&listed["workspaces"], "name"), shown);
}

/// list_conversations keeps within the result cap: 200 long rows lose the oldest ones, and truncated/omitted say how many
#[rt::test]
async fn list_conversations_keeps_within_the_cap() {
    let (_root, api) = project_api();
    let long = |i: i64| -> String { rt::str16::slice(&format!("会話 {i} {}", "長いタイトルの説明".repeat(9)), 0, 80).into() };
    let id = |i: i64| format!("0f6d2c5e-8a1b-4c3d-9e7f-{i:012}");
    let row = |i: i64| {
        let home = json!({ "preview": long(i + 1_000), "home": "account", "accountId": "acc-1" });
        with(conversation(&id(i), "claude", &long(i), 1_000 - i), home)
    };
    let projected = |i: i64| {
        json!({
            "id": id(i), "agent": "claude", "title": long(i), "preview": long(i + 1_000), "updatedAt": stamp(1_000 - i), "home": "account",
            "accountId": "acc-1", "resumable": true,
        })
    };
    let first = |n: usize| (0..n as i64).map(projected).collect::<Vec<_>>();
    serve_conversations(&api, chat_registry(), &(0..200).map(row).collect());
    assert!(bytes(&json!({ "conversations": first(200) })) > 100_000, "the unbounded list is far past the cap");
    let listed = conversations(&api, json!({ "project": "acme/api", "limit": 200 })).await;
    let rows = list(&listed["conversations"]).len();
    assert!(bytes(&listed) <= 60_000, "{} bytes", bytes(&listed));
    assert_eq!(body(&ok_result(listed.as_object().unwrap().clone())), listed);
    assert!(rows > 50 && rows < 200, "{rows} rows");
    assert_eq!(listed, json!({ "conversations": first(rows), "truncated": true, "omitted": 200 - rows }), "the newest rows, in order");
    // A list that fits is returned as before, unflagged.
    let fits = conversations(&api, json!({ "project": "acme/api", "limit": 20 })).await;
    assert_eq!(fits, json!({ "conversations": first(20) }));
}

/// list_conversations: a row is resumable only through an ENABLED chat agent, as the GUI's resume lists require (create_session refuses a
/// disabled one)
#[rt::test]
async fn list_conversations_a_disabled_agent_cannot_resume() {
    let (_root, api) = project_api();
    let mut registry = chat_registry();
    registry["agents"][1]["enabled"] = json!(false);
    let system = json!({ "home": "system" });
    let rows = json!([with(conversation("s1", "codex", "Codex chat", 3), system.clone()), with(conversation("s2", "claude", "Mine", 2), system)]);
    serve_conversations(&api, registry, &rows);
    let listed = conversations(&api, json!({ "project": "acme/api", "limit": 20 })).await;
    let shown: Vec<Value> = list(&listed["conversations"]).iter().map(|row| json!([row["id"], row["agent"], row["resumable"]])).collect();
    assert_eq!(shown, [json!(["s1", "codex", false]), json!(["s2", "claude", true])]);
    // The filter still names the disabled agent's rows: it lists them, it just cannot resume them.
    let codex = conversations(&api, json!({ "project": "acme/api", "agent": "codex", "limit": 20 })).await;
    let row = json!({ "id": "s1", "agent": "codex", "title": "Codex chat", "updatedAt": stamp(3), "home": "system", "resumable": false });
    assert_eq!(codex["conversations"], json!([row]));
}

// repoId, git accounts, chat current/sameRepo; the picker view; chat views

/// list_projects: repoId per project, each workspace's git account joined from /api/accounts (label, login, provider only), query filter
#[rt::test]
async fn list_projects_git_accounts_and_query() {
    let account = json!({
        "id": "acct-1", "label": "Work GitHub", "provider": "github", "login": "jasper", "githubLogin": "jasper", "host": "github.com", "gitName": "J",
        "gitEmail": "j@x.io", "publicKey": "ssh-ed25519 AAAA", "repoAccess": true, "createdAt": stamp(0),
    });
    let repo = "github.com/acme/orquester";
    let clone = |workspace: &str, name: &str| with(project(workspace, name), json!({ "repoId": repo }));
    let api = listing(json!([
        with(workspace("acme", 2), json!({ "gitAccountId": "acct-1" })),
        with(workspace("solo", 1), json!({ "gitAccountId": "gone" })),
        workspace("free", 1),
    ]));
    serve_projects(&api, "acme", json!([clone("acme", "orquester"), clone("acme", "orquester-3")]));
    serve_projects(&api, "solo", json!([clone("solo", "orq")]));
    serve_projects(&api, "free", json!([project("free", "notes")]));
    api.serve("GET", "/api/accounts", 200, json!([account]));
    let listed = projects(&api, json!({ "includeArchived": false })).await;
    let text = json::stringify(&listed);
    assert!(!text.contains("ssh-ed25519") && !text.contains("j@x.io"), "no key, no git email");
    let workspaces = json!([
        { "name": "acme", "gitAccount": { "label": "Work GitHub", "login": "jasper", "provider": "github" } },
        { "name": "solo", "gitAccount": null },
        { "name": "free", "gitAccount": null },
    ]);
    assert_eq!(listed["workspaces"], workspaces);
    assert_eq!(find(&listed["projects"], "path", "/w/acme/orquester")["repoId"], repo);
    assert_eq!(find(&listed["projects"], "path", "/w/free/notes").get("repoId"), None);
    for project in list(&listed["projects"]) {
        assert!(project.get("current").is_none() && project.get("sameRepo").is_none(), "external callers get no current/sameRepo");
    }
    let filtered = projects(&api, json!({ "query": "ORQ", "includeArchived": false })).await;
    let mut names = pluck(&filtered["projects"], "name");
    names.sort();
    assert_eq!(names, ["orq", "orquester", "orquester-3"]);
    assert_eq!(pluck(&filtered["workspaces"], "name"), ["acme", "solo"], "only workspaces with a listed project");
}

/// list_projects for a chat: `current` marks its project and `sameRepo` every other clone of its repository, in any workspace
#[rt::test]
async fn list_projects_marks_a_chats_project_and_its_clones() {
    let api = listing(json!([workspace("acme", 3), workspace("solo", 1)]));
    let of = |workspace: &str, name: &str, repo: &str| with(project(workspace, name), json!({ "repoId": repo }));
    let archived = with(of("acme", "orquester-3", "r1"), json!({ "isArchived": true }));
    serve_projects(&api, "acme", json!([of("acme", "orquester", "r1"), archived, of("acme", "site", "r2")]));
    serve_projects(&api, "solo", json!([of("solo", "fork", "r1")]));
    let full = |path: &str, workspace: &str| thread_at(path, workspace, RuntimeMode::FullAccess);
    // The caller's canonical path may be spelt differently from the listing's: matched by workspace/name.
    // Full access: every workspace is listed (below it, other workspaces are only counted — the test below).
    let rows = run(&api, full("/real/w/acme/orquester", "acme"), "list_projects", json!({ "includeArchived": true })).await.unwrap();
    let marks: Vec<Value> =
        list(&rows["projects"]).iter().map(|project| json!([project["name"], project["current"] == true, project["sameRepo"] == true])).collect();
    let expected = [json!(["orquester", true, false]), json!(["orquester-3", false, true]), json!(["site", false, false]), json!(["fork", false, true])];
    assert_eq!(marks, expected);
    // An archived own project still names the repository its listed siblings share.
    let hidden = run(&api, full("/w/acme/orquester-3", "acme"), "list_projects", json!({ "includeArchived": false })).await.unwrap();
    // The repository is the own project's whatever the filter lists: naming another workspace still marks its clones.
    let named = json!({ "workspace": "solo", "includeArchived": false });
    let filtered = run(&api, full("/w/acme/orquester", "acme"), "list_projects", named).await.unwrap();
    let marks: Vec<Value> = list(&filtered["projects"]).iter().map(|project| json!([project["name"], project["sameRepo"]])).collect();
    assert_eq!(marks, [json!(["fork", true])]);
    let same: Vec<String> =
        list(&hidden["projects"]).iter().filter(|project| json::truthy(&project["sameRepo"])).map(|project| text_of(project, "name")).collect();
    assert_eq!(same, ["orquester", "fork"]);
    // A chat with no project: nothing is current, nothing sameRepo.
    let none = run(&api, full("", ""), "list_projects", json!({ "includeArchived": true })).await.unwrap();
    assert!(list(&none["projects"]).iter().all(|project| project.get("current").is_none() && project.get("sameRepo").is_none()));
}

/// A catalogue with a legacy default-flagged model, a sub-provider, a chip label and option defaults.
fn picker_api() -> Api {
    let effort = json!({
        "id": "effort", "label": "Effort", "type": "select", "options": [{ "id": "low", "label": "Low" }, { "id": "high", "label": "High", "isDefault": true }],
    });
    let fast = json!({ "id": "fastMode", "label": "Fast", "type": "boolean", "currentValue": false });
    let models = json!([
        { "slug": "gpt-5.5", "name": "GPT-5.5", "isDefault": true, "isLegacy": true, "capabilities": { "optionDescriptors": [effort] } },
        { "slug": "gpt-6-sol", "name": "GPT-6 Sol", "shortName": "Sol", "capabilities": { "optionDescriptors": [effort, fast] } },
        { "slug": "openai/gpt-6-luna", "name": "GPT-6 Luna", "subProvider": "OpenRouter", "capabilities": { "optionDescriptors": [] } },
    ]);
    let auth = json!({ "status": "authenticated", "email": "me@x.io" });
    let api = FakeDaemonApi::new();
    let providers = json!([provider_row("claude", json!([]), auth.clone(), json!({})), provider_row("codex", models, auth, json!({}))]);
    serve_agents(&api, json!([chat_agent("claude", "Claude Code"), chat_agent("codex", "Codex")]), providers);
    let account = json!({
        "id": "acc-9", "agent": "codex", "label": "Work", "email": "work@x.io", "plan": "pro", "needsReauth": false, "createdAt": stamp(0), "importedAt": stamp(0),
    });
    let mut session = chat_summary();
    session.ref_id = "codex".into();
    let session = with(json::to_value(&session), json!({ "accountId": "acc-9" }));
    let options = json::from_value(json!([{ "id": "effort", "value": "low" }])).unwrap();
    let model_selection = ModelSelection { model: "gpt-6-sol".into(), options, ..head().model_selection };
    let read = ThreadSnapshotPayload { head: ThreadHead { model_selection, ..head() }, ..snapshot() };
    let accounts = json!({ "accounts": [account], "defaults": { "claude": null, "codex": "acc-9", "grok": null } });
    api.serve("GET", "/api/agent-accounts", 200, accounts)
        .serve("GET", "/api/sessions", 200, json!([session]))
        .serve("GET", "/api/sessions/c1/thread", 200, json!({ "kind": "snapshot", "thread": read }));
    api
}

/// list_agents is the composer picker's view: the launch default (never a legacy model), chip labels, hints, option defaults; legacy only on
/// request
#[rt::test]
async fn list_agents_is_the_pickers_view() {
    let listed = agents(&picker_api(), json!({})).await;
    let view = find(&listed["agents"], "id", "codex");
    let default = "the default flag sits on a legacy model: the launch default is the first non-legacy one";
    assert_eq!(view["defaultModel"], "gpt-6-sol", "{default}");
    let shown: Vec<Value> = list(&view["models"]).iter().map(|model| json!([model["slug"], model["isDefault"]])).collect();
    assert_eq!(shown, [json!(["gpt-6-sol", true]), json!(["openai/gpt-6-luna", false])]);
    let sol = &view["models"][0];
    assert_eq!(sol["shortName"], "Sol");
    let defaults: Vec<Value> = list(&sol["options"]).iter().map(|option| json!([option["id"], option["default"]])).collect();
    assert_eq!(defaults, [json!(["effort", "high"]), json!(["fastMode", false])]);
    assert_eq!(view["models"][1]["hint"], "OpenRouter");
    assert_eq!(view["catalogueLoading"], false);
    let claude = find(&listed["agents"], "id", "claude");
    assert_eq!(claude["catalogueLoading"], true, "a ready provider with no models is still loading");
    assert_eq!(pluck(&listed["permissionModes"], "label"), ["Supervised", "Accept edits", "Auto", "Full access"]);
    // Legacy: listed only with includeLegacy (or the old includeLegacyModels), always marked.
    for flag in ["includeLegacy", "includeLegacyModels"] {
        let all = agents(&picker_api(), json!({ flag: true })).await;
        let models = &find(&all["agents"], "id", "codex")["models"];
        let shown: Vec<Value> = list(models).iter().map(|model| json!([model["slug"], model["isLegacy"] == true, model["isDefault"]])).collect();
        let expected = [json!(["gpt-5.5", true, false]), json!(["gpt-6-sol", false, true]), json!(["openai/gpt-6-luna", false, false])];
        assert_eq!(shown, expected, "{flag}");
    }
    // query: slug, name, chip label or sub-provider.
    for (query, slugs) in [
        ("sol", &["gpt-6-sol"][..]),
        ("openrouter", &["openai/gpt-6-luna"]),
        ("GPT-6", &["gpt-6-sol", "openai/gpt-6-luna"]),
    ] {
        let found = agents(&picker_api(), json!({ "query": query })).await;
        let shown: Vec<Value> = list(&found["agents"]).iter().map(|agent| json!([agent["id"], pluck(&agent["models"], "slug")])).collect();
        assert_eq!(shown, [json!(["codex", slugs])], "{query}");
    }
}

/// list_agents for a chat: thisThread, allowedRuntimeModes, and no email anywhere (accounts as id, label, plan, needsReauth, isDefault)
#[rt::test]
async fn list_agents_for_a_chat() {
    let api = picker_api();
    let caller = ThreadCaller { runtime_mode: RuntimeMode::AutoAcceptEdits, agent_id: AgentAdapterId::Codex, ..thread() };
    let listed = run(&api, caller, "list_agents", json!({})).await.unwrap();
    let this = json!({ "agent": "codex", "model": "gpt-6-sol", "options": { "effort": "low" }, "runtimeMode": "auto-accept-edits", "accountId": "acc-9" });
    assert_eq!(listed["thisThread"], this);
    assert_eq!(listed["allowedRuntimeModes"], json!(["approval-required", "auto-accept-edits"]));
    assert!(!json::stringify(&listed).contains("@x.io"), "no email in the chat view");
    let codex = find(&listed["agents"], "id", "codex");
    let accounts = json!([
        { "id": "system", "label": "System", "plan": null, "needsReauth": false, "isDefault": false },
        { "id": "acc-9", "label": "Work", "plan": "pro", "needsReauth": false, "isDefault": true },
    ]);
    assert_eq!(codex["accounts"], accounts);
    assert_eq!(codex.get("runtimeModes"), None);
    assert_eq!(codex.get("defaultRuntimeMode"), None);
    // The external view keeps them, as it always did.
    let external = agents(&api, json!({})).await;
    assert!(json::stringify(&external).contains("work@x.io"));
    assert_eq!(external.get("thisThread"), None);
}

/// list_conversations: a chat's project defaults to its own; an external caller must name one
#[rt::test]
async fn list_conversations_defaults_to_the_chats_project() {
    let (root, api) = project_api();
    let own = root.join("acme/api");
    let wanted = own.clone();
    api.serve("GET", "/api/registry", 200, chat_registry()).serve_fn("GET", "/api/agents/conversations", move |call| {
        let rows = if query(call, "path").as_ref() == Some(&wanted) { json!([conversation("s1", "claude", "A", 1)]) } else { json!([]) };
        reply(200, json!({ "conversations": rows }))
    });
    let args = || json!({ "limit": 20 });
    let listed = run(&api, thread_at(&own, "acme", RuntimeMode::Auto), "list_conversations", args()).await.unwrap();
    let row = json!({ "id": "s1", "agent": "claude", "title": "A", "updatedAt": stamp(1), "home": "system", "resumable": true });
    assert_eq!(listed["conversations"], json!([row]));
    rejects(run(&api, EXTERNAL, "list_conversations", args()).await, "INVALID_ARGUMENT");
    rejects(run(&api, thread_at("", "", RuntimeMode::Auto), "list_conversations", args()).await, "PROJECT_NOT_FOUND");
}

/// list_projects below Full access: its own workspace whole, the others only counted; naming another workspace raises the
/// cross-workspace metadata card
#[rt::test]
async fn list_projects_below_full_access() {
    let root = Root::new("mcp-cat-s13-", &["acme/api", "acme/web", "beta/app", "beta/old", "gamma/x"]);
    let at = |mut value: Value, path: &str| {
        value["path"] = json!(root.join(path));
        value
    };
    let project_at = |workspace: &str, name: &str| at(project(workspace, name), &format!("{workspace}/{name}"));
    let archived = || json!({ "isArchived": true });
    let api = listing(json!([
        at(workspace("acme", 2), "acme"),
        with(at(workspace("beta", 2), "beta"), json!({ "archivedProjectCount": 1 })),
        with(at(workspace("gamma", 1), "gamma"), archived()),
    ]));
    api.set_roots(&root.path);
    serve_projects(&api, "acme", json!([project_at("acme", "api"), project_at("acme", "web")]));
    serve_projects(&api, "beta", json!([project_at("beta", "app"), with(project_at("beta", "old"), archived())]));
    serve_projects(&api, "gamma", json!([project_at("gamma", "x")]));
    let own = root.join("acme/api");
    let as_mode = |runtime_mode| ThreadCaller { cwd: own.clone(), ..thread_at(&own, "acme", runtime_mode) };
    let me = || as_mode(RuntimeMode::Auto);
    let names = |listed: &Value| -> Vec<String> {
        list(&listed["projects"]).iter().map(|project| format!("{}/{}", text_of(project, "workspace"), text_of(project, "name"))).collect()
    };
    let current = || json!({ "includeArchived": false });
    let listed = run(&api, me(), "list_projects", current()).await.unwrap();
    assert_eq!(names(&listed), ["acme/api", "acme/web"]);
    assert_eq!(listed["excludedWorkspaces"], json!([{ "workspace": "beta", "projectCount": 1 }]));
    let read = calls(&api).iter().any(|call| call["path"] == "/api/workspaces/beta/projects");
    assert!(!read, "an excluded workspace's projects are never read");
    let all = run(&api, me(), "list_projects", json!({ "includeArchived": true })).await.unwrap();
    let excluded = json!([{ "workspace": "beta", "projectCount": 2 }, { "workspace": "gamma", "projectCount": 1 }]);
    assert_eq!(all["excludedWorkspaces"], excluded);
    // A chat with no project has no own workspace: everything is counted, nothing listed.
    let loose = run(&api, thread_at("", "", RuntimeMode::Auto), "list_projects", current()).await.unwrap();
    assert_eq!(loose["projects"], json!([]));
    assert_eq!(pluck(&loose["excludedWorkspaces"], "workspace"), ["acme", "beta"]);
    // Full access and external callers list everything.
    for who in [ToolCaller::from(as_mode(RuntimeMode::FullAccess)), EXTERNAL] {
        let all = run(&api, who, "list_projects", current()).await.unwrap();
        assert_eq!(names(&all), ["acme/api", "acme/web", "beta/app"]);
        assert_eq!(all.get("excludedWorkspaces"), None);
    }

    // Naming another workspace: its projects are the call's targets, so the gate cards it (approved → listed); own: no card.
    let port = FakeApprovalPort::answering(ApprovalOutcome::approved("a1"));
    let deps = approvals(Some(&port));
    let call = async |args: Value, caller: ThreadCaller| -> CallToolResult { execute(&deps, &api, caller, "list_projects", args).await };
    let beta = || json!({ "workspace": "beta" });
    let named = ok(&call(beta(), me()).await);
    assert_eq!(card_count(&port), 1);
    let shown = card(&port, 0);
    assert_eq!(shown.kind, ApprovalKind::Boundary);
    let scoped: Vec<String> = pluck(&json::to_value(&shown.scope)["projects"], "workspace");
    assert_eq!(scoped, ["acme", "beta"]);
    assert_eq!(pluck(&named["projects"], "name"), ["app"]);
    call(json!({ "workspace": "acme" }), me()).await;
    call(beta(), as_mode(RuntimeMode::FullAccess)).await;
    call(json!({}), me()).await;
    assert_eq!(card_count(&port), 1, "own workspace, Full access and the unnamed list raise no card");
    port.answer_with(ApprovalOutcome::Denied { approval_id: "a2".into(), reason: Some("no".into()) });
    assert_eq!(code(&call(beta(), me()).await), "APPROVAL_DENIED");
}
