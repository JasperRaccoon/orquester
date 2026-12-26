//! Port of apps/daemon/src/mcp/tools/secret-files.test.ts
//!
//! `secret_files_status` and `push_secret_files` (secret files spec §8) through the executor, against a fake DaemonApi: the status of the
//! chat's own project, a named one, no vault, the plugin off; the push refused before any card (no project, no repo, no vault, nothing
//! modified, an unmanaged path, the plugin off); its card (repo, source clone, each file's variable names, the clones it overwrites, a
//! warning; never grantable), approve / deny, a stale preview, and the request it sends (body and the chat's principal). A planted value the
//! fake routes slip into extra fields never reaches a result or a card.
use crate::assert_matches_re;
use crate::support::*;
use mcp_sdk::types::CallToolResult;
use orq_api_5::api_pkg::{ApprovalFamily, ApprovalKind};
use orq_api_agent_chat_13::api_pkg::agent_chat::{CallerPrincipal, RuntimeMode};
use orq_contracts_1::mcp::daemon_api_contract::DaemonMethod;
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_mcp_7::mcp::executor::ExecutorDeps;
use orq_mcp_catalog_1::mcp::catalog::approval_double::{CardAnswer, FakeApprovalPort};
use orq_mcp_catalog_1::mcp::catalog::contract::{ApprovalOutcome, ApprovalRequest, ThreadCaller, ToolCaller};
use rt::json;
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

type Port = Rc<FakeApprovalPort>;

/// A value no result or card may ever carry.
const PLANTED: &str = "sk-live-PLANTED-VALUE-0042";
const REPO: &str = "github.com/acme/api";
const PUSH: &str = "/api/secret-files/push";
const COMPARE: &str = "/api/secret-files/compare";
const PATHS: [&str; 3] = [".env", "config/creds.json", "apps/web/.env.local"];

/// Each clone, with the state of each of [`PATHS`].
type Clones = [(&'static str, [&'static str; 3]); 3];
const BEFORE: Clones = [
    ("api", ["modified", "modified", "synced"]),
    ("api-2", ["synced", "outdated", "synced"]),
    ("api-3", ["modified", "missing-dir", "refused"]),
];
const AFTER: Clones = [
    ("api", ["synced", "synced", "synced"]),
    ("api-2", ["synced", "synced", "synced"]),
    ("api-3", ["modified", "missing-dir", "refused"]),
];

fn vault_of(root: &Root, clones: &Clones, version: &str) -> Value {
    let at = "2026-10-19T10:00:00.000Z";
    // `content` is no field of the contract: a route that sent one by mistake must still not leak it.
    let file = |path: &str| {
        json!({ "path": path, "version": format!("{version}-{path}"), "updatedAt": at, "updatedBy": { "kind": "user" }, "content": PLANTED })
    };
    let clone = |(name, states): &(&str, [&str; 3])| {
        let entry = |(path, state): (&str, &str)| {
            let mut entry = json!({ "path": path, "state": state });
            if state == "refused" {
                entry["refusal"] = json!("tracked");
            }
            if ["synced", "outdated", "modified"].contains(&state) {
                entry["contentToken"] = json!(format!("tok-{name}-{path}"));
            }
            entry
        };
        let files: Vec<Value> = PATHS.into_iter().zip(*states).map(entry).collect();
        let needs_attention = states.iter().any(|state| ["modified", "deleted", "missing-dir", "refused"].contains(state));
        json!({ "projectPath": root.join(&format!("acme/{name}")), "projectName": name, "files": files, "needsAttention": needs_attention })
    };
    json!({
        "workspace": "acme", "repoKey": REPO, "fileCount": PATHS.len(), "clonesNeedingAttention": 1, "newCandidates": 1, "updatedAt": at,
        "files": PATHS.map(file), "excluded": [], "candidates": [".env.test"], "clones": clones.iter().map(clone).collect::<Vec<_>>(),
    })
}

fn env_compare() -> Value {
    // `value` is no field of the contract: a route that sent one by mistake must still not leak it.
    let key = |(key, change)| json!({ "key": key, "change": change, "value": PLANTED });
    let keys = [("API_TOKEN", "changed"), ("NEW_FLAG", "added"), ("OLD_URL", "removed"), ("PORT", "same")].map(key);
    json!({ "format": "env", "keys": keys })
}

/// What the fake routes answer from.
struct State {
    enabled: bool,
    vault: Value,
    after: Value,
    env_compare: Value,
    /// Each clone copy's content token as the compare route reports it (default `tok-<clone>-<path>`, as in the vault detail).
    tokens: HashMap<String, String>,
    /// What the push route checks `expect` against: an edit landing right before the push.
    disk: HashMap<String, String>,
}
impl State {
    fn token_for(&self, project_path: &str, path: &str) -> String {
        self.tokens.get(path).cloned().unwrap_or_else(|| format!("tok-{}-{path}", project_path.rsplit('/').next().unwrap()))
    }
}

struct Rig {
    root: Root,
    api: Rc<FakeDaemonApi>,
    state: Rc<RefCell<State>>,
    /// Each request's principal (the executor binds it).
    principals: Rc<RefCell<Vec<(DaemonMethod, String, Option<CallerPrincipal>)>>>,
}
impl Rig {
    fn new() -> Self {
        let root = Root::new("mcp-secret-files-", &["acme/api", "acme/api-2", "acme/api-3", "acme/plain", "beta/api"]);
        let api = FakeDaemonApi::new();
        api.set_roots(&root.path);
        let principals: Rc<RefCell<Vec<_>>> = Rc::default();
        let (inner, record) = (Rc::downgrade(&api), principals.clone());
        api.overrides.borrow_mut().request = Some(Rc::new(move |method, path, opts| {
            record.borrow_mut().push((method, path.clone(), opts.principal.clone()));
            let api = inner.upgrade().unwrap();
            Box::pin(async move { api.default_request(method, &path, opts).await })
        }));
        let row = |workspace: &str, name: &str| {
            let path = root.join(&format!("{workspace}/{name}"));
            json!({ "workspace": workspace, "name": name, "path": path, "repoKey": REPO, "repoName": "acme/api" })
        };
        let plain = json!({ "workspace": "acme", "name": "plain", "path": root.join("acme/plain") });
        let state = Rc::new(RefCell::new(State {
            enabled: true,
            vault: vault_of(&root, &BEFORE, "v1"),
            after: vault_of(&root, &AFTER, "v2"),
            env_compare: env_compare(),
            tokens: HashMap::new(),
            disk: HashMap::new(),
        }));
        let [plugins, vault, compare, push] = [(); 4].map(|()| state.clone());
        api.serve("GET", "/api/workspaces/acme/projects", 200, json!([row("acme", "api"), row("acme", "api-2"), row("acme", "api-3"), plain]))
            .serve("GET", "/api/workspaces/beta/projects", 200, json!([row("beta", "api")]))
            .serve_fn("GET", "/api/plugins", move |_| {
                reply(200, json!({ "plugins": [{ "id": "secret-files", "enabled": plugins.borrow().enabled }] }))
            })
            .serve_fn("GET", "/api/secret-files/vault", move |call| {
                if query(call, "workspace").as_deref() == Some("acme") && query(call, "repoKey").as_deref() == Some(REPO) {
                    reply(200, json!({ "vault": vault.borrow().vault }))
                } else {
                    reply(404, json!({ "code": "VAULT_NOT_FOUND", "message": "No vault." }))
                }
            })
            .serve_fn("GET", COMPARE, move |call| {
                let (state, path) = (compare.borrow(), query(call, "path").unwrap());
                let lines = || json!({ "format": "lines", "linesAdded": 3, "linesRemoved": 1, "text": PLANTED });
                let shown = if path == ".env" { state.env_compare.clone() } else { lines() };
                let token = state.token_for(&query(call, "projectPath").unwrap(), &path);
                reply(200, json!({ "path": path, "compare": shown, "contentToken": token, "content": PLANTED }))
            })
            .serve_fn("POST", PUSH, move |call| {
                let (state, request) = (push.borrow(), call.body.clone().unwrap());
                for (path, token) in request["expect"].as_object().into_iter().flatten() {
                    let on_disk = state.disk.get(path).cloned().unwrap_or_else(|| state.token_for(&text_of(&request, "projectPath"), path));
                    if *token != on_disk {
                        let message = format!("{path} changed in api since it was shown; nothing was written.");
                        return reply(409, json!({ "code": "CONTENT_CHANGED", "message": message }));
                    }
                }
                reply(200, json!({ "vault": state.after }))
            });
        Self { root, api, state, principals }
    }
    /// The chat of a `<workspace>/<name>`.
    fn chat(&self, project: &str) -> ThreadCaller {
        ThreadCaller { thread_id: "thread-1".into(), title: "Env fix".into(), call_id: "c1".into(), ..chat_of(&self.root.join(project)) }
    }
    async fn exec(&self, name: &str, args: Value, who: impl Into<ToolCaller>, port: Option<&Port>) -> CallToolResult {
        let deps = ExecutorDeps { now: Some(Rc::new(|| 0)), ..approvals(port) };
        execute(&deps, &self.api, who, name, args).await
    }
    async fn status(&self, project: &str) -> Value {
        safe(&self.exec("secret_files_status", json!({ "project": project }), EXTERNAL, None).await)
    }
    async fn push(&self, args: Value, who: ThreadCaller, port: &Port) -> CallToolResult {
        self.exec("push_secret_files", args, who, Some(port)).await
    }
    /// The bodies pushed.
    fn pushes(&self) -> Vec<Value> {
        let pushed = calls(&self.api).into_iter().filter(|call| call["method"] == "POST" && call["path"] == PUSH);
        pushed.map(|call| call["body"].clone()).collect()
    }
}

/// [`ok`], of a result that carries no planted value.
#[track_caller]
fn safe(result: &CallToolResult) -> Value {
    assert!(!json::stringify(result).contains(PLANTED), "a result carries a secret value");
    ok(result)
}
/// Approves after `before` ran.
fn after(before: impl Fn() + 'static) -> CardAnswer {
    CardAnswer::with(move |_| {
        before();
        ApprovalOutcome::approved("")
    })
}
/// The card's section of that kind and title.
fn section(card: &ApprovalRequest, kind: &str, title: Option<&str>) -> Value {
    let found = card.sections.iter().map(json::to_value).find(|section| section["kind"] == kind && title.is_none_or(|title| section["title"] == title));
    found.unwrap_or_else(|| panic!("no {kind} section {title:?}"))
}
fn rows(section: &Value) -> Vec<(String, String)> {
    list(&section["rows"]).iter().map(|row| (text_of(row, "label"), text_of(row, "value"))).collect()
}
fn pair(left: &str, right: &str) -> (String, String) {
    (left.into(), right.into())
}

// secret_files_status

/// secret_files_status for the chat's own project: files, every clone's states, and its own compare by name only
#[rt::test]
async fn status_of_the_own_project() {
    let s = Rig::new();
    let who = ThreadCaller { runtime_mode: RuntimeMode::ApprovalRequired, ..s.chat("acme/api") };
    let r = safe(&s.exec("secret_files_status", json!({}), who, None).await);
    assert_eq!((&r["project"], &r["repoKey"], &r["pluginEnabled"]), (&json!("acme/api"), &json!(REPO), &json!(true)));
    assert_eq!(pluck(&r["vault"]["files"], "path"), PATHS);
    assert_eq!(r["vault"]["newCandidates"], json!([".env.test"]));
    let clones: Vec<Value> = list(&r["clones"]).iter().map(|clone| json!([clone["project"], clone["current"] == true])).collect();
    assert_eq!(clones, [json!(["acme/api", true]), json!(["acme/api-2", false]), json!(["acme/api-3", false])]);
    assert_eq!(r["clones"][2]["files"][2], json!({ "path": "apps/web/.env.local", "state": "refused", "refusal": "tracked" }));
    assert_eq!(r["compare"]["project"], "acme/api");
    let env = json!({ "format": "env", "added": ["NEW_FLAG"], "removed": ["OLD_URL"], "changed": ["API_TOKEN"], "unchanged": 1 });
    let compared = json!([
        { "path": ".env", "state": "modified", "compare": env },
        { "path": "config/creds.json", "state": "modified", "compare": { "format": "lines", "linesAdded": 3, "linesRemoved": 1 } },
    ]);
    assert_eq!(r["compare"]["files"], compared);
    // Only the own clone's differing files are compared; a synced one is not.
    let own = s.root.join("acme/api");
    let asked: Vec<Value> = calls(&s.api).into_iter().filter(|call| call["path"] == COMPARE).map(|call| call["query"].clone()).collect();
    let expected: Vec<Value> = PATHS[..2].iter().map(|path| json!([own, path])).collect();
    assert_eq!(asked.iter().map(|query| json!([query["projectPath"], query["path"]])).collect::<Vec<_>>(), expected);
}

/// secret_files_status for a named project: an external caller names it (required) and gets that clone's compare
#[rt::test]
async fn status_of_a_named_project() {
    let s = Rig::new();
    refused(&s.exec("secret_files_status", json!({}), EXTERNAL, None).await, "INVALID_ARGUMENT");
    let r = s.status("acme/api-2").await;
    assert_eq!(r["project"], "acme/api-2");
    let current: Vec<String> =
        list(&r["clones"]).iter().filter(|clone| json::truthy(&clone["current"])).map(|clone| text_of(clone, "project")).collect();
    assert_eq!(current, ["acme/api-2"]);
    let files: Vec<Value> = list(&r["compare"]["files"]).iter().map(|file| json!([file["path"], file["state"]])).collect();
    assert_eq!(files, [json!(["config/creds.json", "outdated"])]);
}

/// secret_files_status with no vault, no repo, or the plugin off: says so
#[rt::test]
async fn status_says_what_is_missing() {
    let s = Rig::new();
    let none = s.status("beta/api").await;
    assert_eq!((none.get("vault"), &none["repoKey"]), (Some(&Value::Null), &json!(REPO)));
    assert_matches_re!(text_of(&none, "note"), r"has no secret-files vault in workspace beta");
    let plain = s.status("acme/plain").await;
    assert_eq!(plain.get("repoKey"), Some(&Value::Null));
    assert_matches_re!(text_of(&plain, "note"), r"no git origin remote");
    s.state.borrow_mut().enabled = false;
    let off = s.status("beta/api").await;
    assert_eq!(off["pluginEnabled"], false);
    assert_matches_re!(text_of(&off, "note"), r"plugin is off");
    let off_with_vault = s.status("acme/api").await;
    assert_eq!(off_with_vault["pluginEnabled"], false);
    assert!(!off_with_vault["vault"].is_null());
    assert_matches_re!(text_of(&off_with_vault, "note"), r"nothing is synced");
}

// push_secret_files

/// push_secret_files is chat-only: an external caller has no such tool
#[rt::test]
async fn push_is_chat_only() {
    let s = Rig::new();
    refused(&s.exec("push_secret_files", json!({}), EXTERNAL, None).await, "TOOL_NOT_FOUND");
}

/// push_secret_files is refused before any card: no project, no repo, no vault, nothing modified, an unmanaged path, the plugin off
#[rt::test]
async fn push_refused_before_any_card() {
    let s = Rig::new();
    let port = FakeApprovalPort::new();
    let homeless = ThreadCaller { project_path: String::new(), workspace: String::new(), cwd: s.root.path.clone(), ..s.chat("acme/api") };
    let files = |files: &[&str]| json!({ "files": files });
    for (who, args, code, message) in [
        (homeless, json!({}), "PROJECT_NOT_FOUND", "own project"),
        (s.chat("acme/plain"), json!({}), "VAULT_NOT_FOUND", "no git origin remote"),
        (s.chat("beta/api"), json!({}), "VAULT_NOT_FOUND", "no secret-files vault in workspace beta"),
        (s.chat("acme/api-2"), json!({}), "NOTHING_TO_PUSH", ""),
        (s.chat("acme/api"), files(&["apps/web/.env.local"]), "NOTHING_TO_PUSH", ""),
        (s.chat("acme/api"), files(&[".env", "nope/.env"]), "FILE_NOT_MANAGED", "nope/.env"),
    ] {
        let refusal = refused(&s.push(args, who, &port).await, code);
        assert!(refusal.contains(message), "{refusal}");
    }
    s.state.borrow_mut().enabled = false;
    refused(&s.push(json!({}), s.chat("acme/api"), &port).await, "SECRET_FILES_DISABLED");
    assert_eq!(card_count(&port), 0);
    assert_eq!(s.pushes().len(), 0);
}

/// push_secret_files: the card names the repo, the source clone, each file's variable names and the clones overwritten — never a value,
/// never a grant
#[rt::test]
async fn push_card_and_request() {
    let s = Rig::new();
    let port = FakeApprovalPort::new();
    let r = safe(&s.push(json!({ "reason": "Rotated the API token" }), s.chat("acme/api"), &port).await);
    assert_eq!(card_count(&port), 1);
    let shown = card(&port, 0);
    assert_eq!((shown.kind, shown.family, shown.tool.as_str()), (ApprovalKind::Admin, ApprovalFamily::SecretFiles, "push_secret_files"));
    assert_eq!(shown.grant_options, [], "never grantable, even in full access");
    assert_eq!(shown.reason.as_deref(), Some("Rotated the API token"));
    let text = json::stringify(&shown);
    assert!(!text.contains(PLANTED), "the card carries a secret value");
    let expected =
        [pair("Repo", &format!("acme/api ({REPO})")), pair("Workspace", "acme"), pair("From clone", "acme/api"), pair("Files", ".env, config/creds.json")];
    assert_eq!(rows(&section(&shown, "fields", Some("Push secret files"))), expected);
    let env = section(&shown, "changes", None);
    assert_matches_re!(text_of(&env, "title"), r"^\.env\b");
    let items: Vec<(String, String)> = list(&env["items"]).iter().map(|item| (text_of(item, "label"), text_of(item, "change"))).collect();
    assert_eq!(items, [pair("NEW_FLAG", "added"), pair("OLD_URL", "removed"), pair("API_TOKEN", "changed")]);
    assert_matches_re!(text_of(&section(&shown, "text", Some("config/creds.json")), "text"), r"3 line\(s\) added, 1 removed");
    let clones = section(&shown, "fields", Some("Clones that will be updated"));
    assert_eq!(rows(&clones), [pair("acme/api-2", ".env (overwritten), config/creds.json (outdated, updated)")]);
    let flagged = text_of(&section(&shown, "text", Some("Clones left flagged")), "text");
    assert_matches_re!(flagged, r"acme\/api-3: \.env \(modified\), config\/creds\.json \(missing-dir\)");
    assert_matches_re!(text_of(&section(&shown, "warning", None), "text"), r"overwrites that file in every clone listed above");
    // The scope names the chat's project and the clone it overwrites.
    let mut scoped = pluck(&json::to_value(&shown.scope)["projects"], "path");
    scoped.sort();
    assert_eq!(scoped, [s.root.join("acme/api"), s.root.join("acme/api-2")]);

    // Approved: exactly the previewed files, from the chat's clone, as the chat's agent principal. `expect` is the content tokens the card
    // pinned: the daemon refuses the push if those bytes changed.
    let sent = json!({
        "workspace": "acme", "repoKey": REPO, "projectPath": s.root.join("acme/api"), "files": [".env", "config/creds.json"],
        "expect": { ".env": "tok-api-.env", "config/creds.json": "tok-api-config/creds.json" },
    });
    assert_eq!(s.pushes(), [sent]);
    assert!(!text.contains("tok-api"), "tokens are pins, never shown on the card");
    assert!(!json::stringify(&r).contains("tok-api"), "nor in the result");
    let principals = s.principals.borrow();
    let (.., principal) = principals.iter().find(|(method, path, _)| *method == DaemonMethod::Post && path == PUSH).unwrap();
    let Some(CallerPrincipal::Agent(agent)) = principal else { panic!("{principal:?}") };
    assert_eq!(agent.thread_id, "thread-1");
    assert_eq!(r["pushed"], json!([".env", "config/creds.json"]));
    assert_eq!(r["updatedClones"], json!([{ "project": "acme/api-2", "files": [".env", "config/creds.json"] }]));
    let states = |env: &str, creds: &str| json!([{ "path": ".env", "state": env }, { "path": "config/creds.json", "state": creds }]);
    assert_eq!(r["stillFlagged"], json!([{ "project": "acme/api-3", "files": states("modified", "missing-dir") }]));
    assert_eq!(r["sourceStates"], states("synced", "synced"));
}

/// push_secret_files: named files push only the modified ones; the rest are reported, not pushed
#[rt::test]
async fn push_named_files() {
    let s = Rig::new();
    let args = json!({ "files": [".env", "apps/web/.env.local"] });
    let r = safe(&s.push(args, s.chat("acme/api"), &FakeApprovalPort::new()).await);
    assert_eq!(s.pushes()[0]["files"], json!([".env"]));
    assert_eq!(r["notPushed"], json!([{ "path": "apps/web/.env.local", "state": "synced" }]));
}

/// push_secret_files: a denied card pushes nothing
#[rt::test]
async fn push_denied() {
    let s = Rig::new();
    let port = FakeApprovalPort::answering(ApprovalOutcome::Denied { approval_id: String::new(), reason: Some("not now".into()) });
    assert_matches_re!(refused(&s.push(json!({}), s.chat("acme/api"), &port).await, "APPROVAL_DENIED"), r"not now");
    assert_eq!(s.pushes().len(), 0);
}

/// push_secret_files: a file that changed while the card waited is PREVIEW_STALE, and nothing is pushed
#[rt::test]
async fn push_stale_preview() {
    let s = Rig::new();
    let state = s.state.clone();
    let port = FakeApprovalPort::answering(after(move || {
        let keys = json!([{ "key": "API_TOKEN", "change": "changed" }, { "key": "ANOTHER", "change": "added" }]);
        state.borrow_mut().env_compare = json!({ "format": "env", "keys": keys });
    }));
    refused(&s.push(json!({}), s.chat("acme/api"), &port).await, "PREVIEW_STALE");
    assert_eq!(s.pushes().len(), 0);
    // A vault version moved by another push is stale too.
    s.state.borrow_mut().env_compare = env_compare();
    let state = s.state.clone();
    port.answer_with(after(move || {
        for file in state.borrow_mut().vault["files"].as_array_mut().unwrap() {
            file["version"] = json!(format!("{}-other", text_of(file, "version")));
        }
    }));
    refused(&s.push(json!({}), s.chat("acme/api"), &port).await, "PREVIEW_STALE");
    assert_eq!(s.pushes().len(), 0);
}

/// push_secret_files: a copy whose content changed after the card (same variable names) is PREVIEW_STALE
#[rt::test]
async fn push_content_changed_after_the_card() {
    let s = Rig::new();
    let state = s.state.clone();
    // A value edited under an already-changed key: the compare reads the same, the token does not.
    let port = FakeApprovalPort::answering(after(move || {
        state.borrow_mut().tokens.insert(".env".into(), "tok-api-.env-edited".into());
    }));
    refused(&s.push(json!({}), s.chat("acme/api"), &port).await, "PREVIEW_STALE");
    assert_eq!(s.pushes().len(), 0);
    assert_eq!(s.state.borrow().env_compare, env_compare(), "only the token moved: the pin is what caught it");
}

/// push_secret_files: content changed between the run's re-read and the push is CONTENT_CHANGED, nothing pushed
#[rt::test]
async fn push_content_changed_at_the_last_moment() {
    let s = Rig::new();
    // The daemon, inside its queue, finds other bytes than the card's (an edit that landed after the re-read).
    s.state.borrow_mut().disk.insert(".env".into(), "tok-api-.env-edited-at-the-last-moment".into());
    let result = s.push(json!({}), s.chat("acme/api"), &FakeApprovalPort::new()).await;
    assert_matches_re!(refused(&result, "CONTENT_CHANGED"), r"nothing was pushed");
    let sent = s.pushes();
    assert_eq!(sent.len(), 1, "the request went out with expect");
    assert_eq!(sent[0]["expect"], json!({ ".env": "tok-api-.env", "config/creds.json": "tok-api-config/creds.json" }));
}

/// push_secret_files: never while planning, never for a workflow-owned chat
#[rt::test]
async fn push_never_while_planning_or_workflow_owned() {
    let s = Rig::new();
    let port = FakeApprovalPort::new();
    let planning = ThreadCaller { planning: true, ..s.chat("acme/api") };
    refused(&s.push(json!({}), planning, &port).await, "PERMISSION_DENIED");
    let owned = ThreadCaller { workflow_owned: true, ..s.chat("acme/api") };
    refused(&s.push(json!({}), owned, &port).await, "ADMIN_NOT_AVAILABLE");
    assert_eq!(card_count(&port), 0);
}
