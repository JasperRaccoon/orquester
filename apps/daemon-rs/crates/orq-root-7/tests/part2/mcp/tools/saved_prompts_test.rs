//! Port of apps/daemon/src/mcp/tools/saved-prompts.test.ts
//!
//! list_saved_prompts / update_saved_prompts (rows 24 to 25): through the executor, the in-process
//! client with the caller's principal, and the daemon's real `/api/saved-prompts` routes over a real library, so `createdBy` is what the
//! daemon stamps from the principal. Tiers: Act on an agent-created prompt no workflow uses, Admin `saved-prompts` on the user's, Admin
//! `workflows` (never grantable, the card naming the workflows) on a referenced one; no pinning from chats.
use crate::assert_matches_re;
use crate::support::{
    LOCAL, Root, card, cards, chat_of, config, execute, has_section, inject_api, list, ok, pluck, refused, resolved_split, server_with, text_of,
    with,
};
use async_trait::async_trait;
use fastify::Fastify;
use orq_api_5::api_pkg::{SavedPrompt, Workflow, WorkflowNodeType};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentPrincipal, CallerPrincipal, RuntimeMode};
use orq_api_workflows_3::api_pkg::workflows::testing::{test_node, test_workflow};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonMethod};
use orq_mcp_1::mcp::result::{MAX_RESULT_BYTES, result_bytes};
use orq_mcp_3::mcp::testing::{FakeDaemonApi, FakeDaemonApiOverrides};
use orq_mcp_catalog_1::mcp::catalog::approval_double::{CardAnswer, FakeApprovalPort};
use orq_mcp_catalog_1::mcp::catalog::contract::{ApprovalOutcome, Grant, ThreadCaller};
use orq_root_3::git::GitOriginReader;
use orq_root_3::saved_prompts::{SavedPromptsService, SavedPromptsServiceOptions, WriteOptions};
use orq_root_7::daemon_index::Services;
use orq_workflows_1::workflows::reference_index::ReferenceIndexSource;
use orq_workflows_2::workflows::run_store::{FileRunStore, RunStoreOptions};
use orq_workflows_2::workflows::secrets::{WorkflowSecretsService, WorkflowSecretsServiceOptions};
use orq_workflows_2::workflows::service::{WorkflowService, WorkflowServiceOptions};
use rt::console::silent;
use rt::fs::{RmOptions, sync};
use rt::json::{Value, stringify, to_value};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

const LIST: &str = "list_saved_prompts";
const UPDATE: &str = "update_saved_prompts";
const SITE: &str = "git@github.com:acme/site.git";

/// Every directory is a repository's top level; the origins of some.
#[derive(Default)]
struct Origins(RefCell<HashMap<String, String>>);
#[async_trait(?Send)]
impl GitOriginReader for Origins {
    async fn remote_url(&self, cwd: &str) -> rt::Result<Option<String>> {
        Ok(self.0.borrow().get(cwd).cloned())
    }
    async fn top_level(&self, cwd: &str) -> rt::Result<Option<String>> {
        Ok(Some(cwd.to_owned()))
    }
}

/// Runs before a request of the tools reaches the daemon.
type Before = Rc<dyn Fn(DaemonMethod, &str)>;

/// The workflow store as its reference index sees it: the readable definitions, and the records it keeps but cannot read.
struct Workflows {
    store: Rc<WorkflowService>,
    readable: RefCell<Vec<Rc<Workflow>>>,
    unreadable: RefCell<Vec<Value>>,
}
impl Workflows {
    fn index(&self) {
        let (workflows, unreadable) = (self.readable.borrow().clone(), self.unreadable.borrow().clone());
        self.store.references.rebuild(ReferenceIndexSource { workflows: &workflows, unreadable: &unreadable, unavailable: None });
    }
    /// The workflow `id` of `project_path` uses the prompt from now on.
    fn uses(&self, prompt_id: &str, id: &str, name: &str, project_path: &str) {
        let agent = test_node("n1", WorkflowNodeType::Agent, json!({ "prompt": { "kind": "saved", "promptId": prompt_id } }), json!({ "name": "Agent" }));
        let project = json!({ "kind": "existing", "projectPath": project_path });
        let workflow = test_workflow(&[agent], &[], json!({ "id": id, "name": name, "project": project }));
        self.readable.borrow_mut().push(Rc::new(workflow));
        self.index();
    }
    fn clear(&self) {
        self.readable.borrow_mut().clear();
        self.unreadable.borrow_mut().clear();
        self.index();
    }
    /// A record the store keeps but cannot read.
    fn unread(&self, record: Value) {
        self.unreadable.borrow_mut().push(record);
        self.index();
    }
}

/// Workspaces `acme` (`api`, `api-2`, `web`) and `beta` (`app`); a real library behind the daemon's routes, and the workflow store's reference
/// index, rebuilt from the test's workflows.
struct Harness {
    root: Root,
    own: String,
    origins: Rc<Origins>,
    library: Rc<SavedPromptsService>,
    workflows: Rc<Workflows>,
    before: Rc<RefCell<Option<Before>>>,
    api: Rc<dyn DaemonApi>,
    app: Fastify,
}
impl Harness {
    async fn new() -> Self {
        Self::with_origins(&[]).await
    }
    /// `remotes`: the origin of each named project.
    async fn with_origins(remotes: &[(&str, &str)]) -> Self {
        let dirs = ["workspaces/acme/api", "workspaces/acme/api-2", "workspaces/acme/web", "workspaces/beta/app", "daemon"];
        let root = Root::new("mcp-saved-prompts-", &dirs);
        let workspaces = root.join("workspaces");
        let file = root.join("daemon/saved-prompts.json");
        sync::write_file(&file, r#"{"version":1,"prompts":[]}"#).unwrap();
        let origins = Rc::new(Origins::default());
        origins.0.borrow_mut().extend(remotes.iter().map(|(project, url)| (format!("{workspaces}/{project}"), (*url).to_owned())));
        let (dir, sandbox) = (workspaces.clone(), workspaces.clone());
        let library = SavedPromptsService::new(SavedPromptsServiceOptions {
            file,
            workspaces_dir: Rc::new(move || dir.clone()),
            fs_root: Rc::new(move || sandbox.clone()),
            git: Some(origins.clone()),
            logger: Some(silent()),
        });
        library.load().await;
        let store = WorkflowService::new(WorkflowServiceOptions {
            file: root.join("daemon/workflows.json"),
            logger: Some(silent()),
            secret_names: None,
            saved_prompt_ids: None,
            session_profile_ids: None,
            agent_catalog: None,
        });
        let workflows = Rc::new(Workflows { store: store.clone(), readable: RefCell::default(), unreadable: RefCell::default() });
        workflows.index();
        let secrets = WorkflowSecretsServiceOptions { file: root.join("daemon/workflow-secrets.json"), logger: Some(silent()) };
        let services = Services {
            saved_prompts: Some(library.clone()),
            workflows: Some(store),
            workflow_secrets: Some(WorkflowSecretsService::new(secrets)),
            workflow_runs: Some(FileRunStore::new(RunStoreOptions { dir: root.join("daemon/workflow-runs"), logger: Some(silent()) })),
            ..Default::default()
        };
        let app = server_with(config(), resolved_split(&root.path), services, LOCAL);
        // The daemon's own client, with a stop before each of its requests.
        let before: Rc<RefCell<Option<Before>>> = Rc::default();
        let (stop, inner) = (before.clone(), inject_api(&app, &workspaces));
        let api = FakeDaemonApi::new();
        api.set_roots(&workspaces);
        api.overrides.replace(FakeDaemonApiOverrides {
            request: Some(Rc::new(move |method, path, options| {
                let (hook, inner) = (stop.borrow().clone(), inner.clone());
                Box::pin(async move {
                    if let Some(hook) = hook {
                        hook(method, &path);
                    }
                    inner.request(method, &path, options).await
                })
            })),
            ..Default::default()
        });
        Self { own: format!("{workspaces}/acme/api"), root, origins, library, workflows, before, api, app }
    }
    fn project(&self, project: &str) -> String {
        self.root.join(&format!("workspaces/{project}"))
    }
    /// A chat of `acme/api`, in Full access unless `mode` says otherwise.
    fn chat(&self) -> ThreadCaller {
        self.chat_in(RuntimeMode::FullAccess)
    }
    fn chat_in(&self, mode: RuntimeMode) -> ThreadCaller {
        chat_of(&self.own, "Release prep", mode)
    }
    /// A chat of `project` (`<workspace>/<name>`).
    fn chat_at(&self, project: &str, mode: RuntimeMode) -> ThreadCaller {
        chat_of(&self.project(project), "Release prep", mode)
    }
    async fn value(&self, caller: Option<&ThreadCaller>, port: &Rc<FakeApprovalPort>, name: &str, args: Value) -> Value {
        ok(&execute(&self.api, port, caller, name, args).await)
    }
    /// An update_saved_prompts call that succeeds: the prompt it answers.
    async fn prompt(&self, caller: Option<&ThreadCaller>, port: &Rc<FakeApprovalPort>, args: Value) -> Value {
        self.value(caller, port, UPDATE, args).await["prompt"].clone()
    }
    /// An update_saved_prompts call refused with `code`; its message.
    async fn refused(&self, caller: Option<&ThreadCaller>, port: &Rc<FakeApprovalPort>, args: Value, code: &str) -> String {
        refused(&execute(&self.api, port, caller, UPDATE, args).await, code)
    }
    /// The rows list_saved_prompts answers.
    async fn rows(&self, caller: Option<&ThreadCaller>, args: Value) -> Value {
        self.value(caller, &FakeApprovalPort::new(), LIST, args).await["prompts"].clone()
    }
    /// The prompt an agent of `acme/api` made, with this title and body.
    async fn agents(&self, title: &str, body: &str) -> Value {
        self.prompt(Some(&self.chat()), &FakeApprovalPort::new(), create(title, body)).await
    }
    /// A prompt the user made in the right rail (no principal).
    async fn users(&self, fields: Value) -> SavedPrompt {
        let request = with(json!({ "title": "Mine", "body": "Review {diff}", "projectPath": null }), fields);
        self.library.create(&request, &CallerPrincipal::User).await.unwrap()
    }
    fn stored(&self, id: &str) -> SavedPrompt {
        self.library.get(id).expect("the prompt")
    }
    /// A `saved-prompts` grant of the chat `me` of `project_path`, on a port that approves every card.
    fn granting(&self, project_path: &str) -> Rc<FakeApprovalPort> {
        FakeApprovalPort::new().grant(chat_grant(project_path))
    }
    async fn close(self) {
        self.app.close().await.unwrap();
    }
}

fn chat_grant(project_path: &str) -> Grant {
    Grant {
        family: "saved-prompts".into(),
        scope: "chat".into(),
        thread_id: Some("me".into()),
        project_path: project_path.into(),
        ..Default::default()
    }
}
fn quiet() -> Rc<FakeApprovalPort> {
    FakeApprovalPort::new()
}
fn denying(reason: &str) -> Rc<FakeApprovalPort> {
    FakeApprovalPort::answering(ApprovalOutcome::Denied { approval_id: String::new(), reason: Some(reason.into()) })
}
fn create(title: &str, body: &str) -> Value {
    json!({ "action": "create", "title": title, "body": body })
}
/// An update of the prompt `id`: `fields`.
fn update(id: &str, fields: Value) -> Value {
    with(json!({ "action": "update", "id": id }), fields)
}
fn delete(id: &str) -> Value {
    json!({ "action": "delete", "id": id })
}
fn id_of(prompt: &Value) -> String {
    text_of(prompt, "id")
}
/// `[card.kind, card.family]`.
#[track_caller]
fn assert_card(card: &Value, kind: &str, family: &str) {
    assert_eq!((&card["kind"], &card["family"]), (&json!(kind), &json!(family)));
}
#[track_caller]
fn row<'a>(rows: &'a Value, id: &str) -> &'a Value {
    list(rows).iter().find(|row| row["id"] == id).expect("the row")
}

/// from a chat: add a per-project prompt (the chat's project by default) and a global one — Act, no card, createdBy stamped by the daemon
#[rt::test]
async fn a_chat_adds_a_project_prompt_and_a_global_one_with_no_card_stamped_by_the_daemon() {
    let h = Harness::new().await;
    let port = quiet();
    let below = h.chat_in(RuntimeMode::ApprovalRequired);
    let local = h.prompt(Some(&below), &port, with(create("Release notes", "Summarise {diff}"), json!({ "tags": ["Docs"] }))).await;
    assert_eq!(local["projectPath"], h.own);
    assert_eq!(local["scope"], "project");
    assert_eq!(local["createdBy"], json!({ "kind": "agent", "threadId": "me", "agent": "claude", "title": "Release prep" }));
    let global = h.prompt(Some(&below), &port, with(create("Explain", "Explain this"), json!({ "global": true }))).await;
    assert_eq!(global["projectPath"], Value::Null);
    assert_eq!(global["createdBy"]["kind"], "agent");
    assert_eq!(cards(&port), 0);
    // Stored as such: the right rail shows the "by Claude" badge from it.
    assert_eq!(to_value(&h.stored(&id_of(&local)).created_by), local["createdBy"]);
    // Another project of the workspace, named: allowed for a Full-access chat.
    let web = h.prompt(Some(&h.chat()), &port, with(create("Web", "w"), json!({ "project": "acme/web" }))).await;
    assert_eq!(web["projectPath"], h.project("acme/web"));
    h.close().await;
}

/// create: project and global are exclusive; external callers name one; chats cannot pin; an external pin of an agent prompt is refused
#[rt::test]
async fn project_and_global_are_exclusive_and_chats_cannot_pin() {
    let h = Harness::new().await;
    let (port, chat) = (quiet(), h.chat());
    let plain = || create("t", "b");
    h.refused(Some(&chat), &port, with(plain(), json!({ "global": true, "project": "acme/api" })), "INVALID_ARGUMENT").await;
    assert!(h.refused(None, &port, plain(), "INVALID_ARGUMENT").await.contains("project, or global"));
    h.refused(Some(&chat), &port, with(plain(), json!({ "pinned": true })), "INVALID_ARGUMENT").await;
    let homeless = chat_of("", "Release prep", RuntimeMode::FullAccess);
    assert!(h.refused(Some(&homeless), &port, plain(), "INVALID_ARGUMENT").await.contains("global: true"));
    let agents = id_of(&h.agents("A", "a").await);
    h.refused(None, &port, update(&agents, json!({ "project": "acme/api", "pinned": true })), "AGENT_PROMPT_PIN_REFUSED").await;
    let mine = h.users(json!({})).await;
    let pinned = h.prompt(None, &port, update(&mine.id, json!({ "pinned": true }))).await;
    assert_eq!(pinned["pinned"], true, "an external client pins the user's prompt");
    let created = h.prompt(None, &port, with(create("E", "e"), json!({ "global": true, "pinned": true }))).await;
    assert_eq!(created["pinned"], true);
    assert_eq!(created.get("createdBy"), None, "an external client's prompt is the user's");
    h.close().await;
}

/// an agent-created prompt no workflow uses: update and delete are Act, with no card
#[rt::test]
async fn an_agent_created_prompt_no_workflow_uses_is_changed_with_no_card() {
    let h = Harness::new().await;
    let (port, below) = (quiet(), h.chat_in(RuntimeMode::ApprovalRequired));
    let id = id_of(&h.prompt(Some(&below), &port, create("Draft", "one")).await);
    assert_eq!(h.prompt(Some(&below), &port, update(&id, json!({ "body": "two" }))).await["body"], "two");
    assert_eq!(h.value(Some(&below), &port, UPDATE, delete(&id)).await, json!({ "deleted": true, "id": id }));
    assert_eq!(cards(&port), 0);
    h.close().await;
}

/// the user's prompt: Admin saved-prompts — a card with the diff; grantable for this chat in Full access only, and the grant covers the next edit
#[rt::test]
async fn the_users_prompt_takes_a_card_with_the_diff_grantable_in_full_access_only() {
    let h = Harness::new().await;
    let before = (1..=20).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n");
    let after = before.replacen("line 2\n", "line two\n", 1).replacen("line 18\n", "line eighteen\n", 1);
    let mine = h.users(json!({ "title": "Review", "body": before })).await.id;
    let port = quiet();
    let below = h.chat_in(RuntimeMode::ApprovalRequired);
    h.value(Some(&below), &port, UPDATE, update(&mine, json!({ "body": after, "reason": "fix wording" }))).await;
    let first = card(&port, 0);
    assert_card(&first, "admin", "saved-prompts");
    assert_eq!(first["reason"], "fix wording");
    assert_eq!(first["grantOptions"], json!([]));
    assert!(text_of(&first, "title").contains("Review"));
    let diff = list(&first["sections"]).iter().find(|section| section["kind"] == "diff").expect("a diff");
    let diff = text_of(diff, "unifiedDiff");
    for line in ["-line 2", "+line two", "-line 18", "+line eighteen"] {
        assert!(diff.split('\n').any(|shown| shown == line), "{line}");
    }
    assert!(has_section(&first, "text", |section| section["text"] == "Created by you."));
    assert_eq!(h.stored(&mine).body, after);
    // Full access, its own (global) target: the card offers a chat grant; with it, the next edit runs card-free.
    h.value(Some(&h.chat()), &port, UPDATE, update(&mine, json!({ "title": "Review 2" }))).await;
    assert_eq!(card(&port, 1)["grantOptions"], json!(["chat"]));
    port.grant(chat_grant(&h.own));
    h.value(Some(&h.chat()), &port, UPDATE, update(&mine, json!({ "title": "Review 3" }))).await;
    assert_eq!(cards(&port), 2, "covered by the grant");
    // Denied: nothing changes, and the agent is told not to retry.
    let denying = denying("keep it");
    assert!(h.refused(Some(&below), &denying, delete(&mine), "APPROVAL_DENIED").await.contains("keep it"));
    assert!(h.library.get(&mine).is_some());
    let deleted = |section: &Value| section["title"] == "Body (deleted)" && section["text"] == after;
    assert!(has_section(&card(&denying, 0), "code", deleted));
    h.close().await;
}

/// a prompt a workflow uses: Admin workflows — the card names the workflows, never a grant, even under a saved-prompts grant
#[rt::test]
async fn a_prompt_a_workflow_uses_takes_a_card_naming_the_workflows_never_a_grant() {
    let h = Harness::new().await;
    let id = id_of(&h.agents("Nightly", "Check {branch}").await);
    h.workflows.uses(&id, "wf_1", "Nightly review", &h.own);
    let port = h.granting(&h.own);
    h.value(Some(&h.chat()), &port, UPDATE, update(&id, json!({ "body": "Check {branch} twice" }))).await;
    let card = card(&port, 0);
    assert_card(&card, "admin", "workflows");
    assert_eq!(card["workflowReferencedPrompt"], true);
    assert_eq!(card["grantOptions"], json!([]));
    let names = |section: &Value| list(&section["items"]).iter().any(|item| item["label"] == "Nightly review" && item["detail"] == "wf_1");
    assert!(has_section(&card, "changes", names));
    assert!(has_section(&card, "warning", |section| section["level"] == "danger"));
    assert!(has_section(&card, "diff", |section| text_of(section, "unifiedDiff").contains("+Check {branch} twice")));
    // A workflow-owned chat never gets the card.
    let owned = ThreadCaller { workflow_owned: true, ..h.chat() };
    h.refused(Some(&owned), &quiet(), update(&id, json!({ "title": "x" })), "ADMIN_NOT_AVAILABLE").await;
    h.close().await;
}

/// fail closed: a prompt a workflow definition the daemon cannot read mentions counts as used — Admin workflows, never grantable, the card says why
#[rt::test]
async fn a_prompt_an_unreadable_workflow_mentions_counts_as_used() {
    let h = Harness::new().await;
    let id = id_of(&h.agents("Draft", "one").await);
    // A newer build's record (not readable here) that names the prompt.
    let agent = json!({ "type": "agent", "config": { "prompt": { "kind": "saved-v2", "ref": id } } });
    h.workflows.unread(json!({ "id": "wf_future", "name": "From a newer build", "nodes": [agent] }));
    let port = h.granting(&h.own);
    h.value(Some(&h.chat()), &port, UPDATE, update(&id, json!({ "body": "two" }))).await;
    let card = card(&port, 0);
    assert_card(&card, "admin", "workflows");
    assert_eq!(card["workflowReferencedPrompt"], true);
    assert_eq!(card["grantOptions"], json!([]));
    assert!(has_section(&card, "warning", |section| text_of(section, "text").contains("could not check which workflows use this prompt")));
    // A prompt it does not mention stays an Act.
    let other = id_of(&h.agents("Other", "x").await);
    h.value(Some(&h.chat()), &port, UPDATE, update(&other, json!({ "body": "y" }))).await;
    assert_eq!(cards(&port), 1);
    h.close().await;
}

/// what is approved is what runs: a prompt edited while its card waits is PREVIEW_STALE; one a workflow started using is refused
#[rt::test]
async fn a_prompt_edited_while_its_card_waits_is_stale_and_one_a_workflow_started_using_is_refused() {
    let h = Harness::new().await;
    let mine = h.users(json!({ "title": "Shared", "body": "v1" })).await.id;
    let (library, id) = (h.library.clone(), mine.clone());
    let port = FakeApprovalPort::answering(CardAnswer::with_async(move |_, _| {
        let (library, id) = (library.clone(), id.clone());
        async move {
            let edit = json!({ "body": "changed by the user meanwhile" });
            library.update(&id, &edit, &CallerPrincipal::User, WriteOptions::default()).await?;
            Ok(ApprovalOutcome::approved(""))
        }
    }));
    h.refused(Some(&h.chat()), &port, update(&mine, json!({ "body": "v2" })), "PREVIEW_STALE").await;
    assert_eq!(h.stored(&mine).body, "changed by the user meanwhile");
    // An agent's own prompt passes as Act at the gate; a workflow references it before the write: from the index's second read on.
    let id = id_of(&h.agents("Mine", "a").await);
    let (workflows, own, used, reads) = (h.workflows.clone(), h.own.clone(), id.clone(), Cell::new(0));
    h.before.replace(Some(Rc::new(move |method, path| {
        if method == DaemonMethod::Get && path.starts_with("/api/workflow-references/prompts/") {
            reads.set(reads.get() + 1);
            if reads.get() == 2 {
                workflows.uses(&used, "wf_9", "Late", &own);
            }
        }
    })));
    let message = h.refused(Some(&h.chat()), &quiet(), update(&id, json!({ "body": "b" })), "PERMISSION_DENIED").await;
    assert!(message.contains("approval"), "{message}");
    assert_eq!(h.stored(&id).body, "a");
    h.close().await;
}

/// update/delete find the prompt among the global ones and the named (or own) project's; another workspace's user prompt is a cross-project card
#[rt::test]
async fn a_prompt_is_found_among_the_global_ones_and_the_named_projects() {
    let h = Harness::new().await;
    let (chat, unused) = (h.chat(), quiet());
    let beta = h.users(json!({ "title": "Beta", "projectPath": h.project("beta/app") })).await.id;
    let missed = h.refused(Some(&chat), &unused, update(&beta, json!({ "title": "x" })), "SAVED_PROMPT_NOT_FOUND").await;
    assert!(missed.contains("pass the prompt's project"), "{missed}");
    let port = quiet();
    h.value(Some(&chat), &port, UPDATE, update(&beta, json!({ "project": "beta/app", "title": "Beta 2" }))).await;
    assert_eq!(card(&port, 0)["family"], "saved-prompts");
    assert_eq!(card(&port, 0)["grantOptions"], json!([]), "an Admin call outside the chat's project is never grantable");
    assert_eq!(h.stored(&beta).title, "Beta 2");
    h.refused(Some(&chat), &unused, update(&beta, json!({ "title": "x", "global": true })), "INVALID_ARGUMENT").await;
    h.refused(Some(&chat), &unused, with(delete(&beta), json!({ "project": "beta/app", "body": "x" })), "INVALID_ARGUMENT").await;
    let planning = ThreadCaller { planning: true, ..chat };
    assert!(h.refused(Some(&planning), &unused, create("t", "b"), "PERMISSION_DENIED").await.contains("planning"));
    h.close().await;
}

/// list_saved_prompts: the chat's project and the global prompts, with createdBy and usedByWorkflows; bodies on request; query
#[rt::test]
async fn list_saved_prompts_answers_the_chats_project_and_the_global_prompts() {
    let h = Harness::new().await;
    let mine = h.users(json!({ "title": "Global one", "body": "global body" })).await.id;
    h.workflows.uses(&mine, "wf_1", "Nightly review", &h.own);
    h.users(json!({ "title": "Web only", "projectPath": h.project("acme/web") })).await;
    let agents = id_of(&h.agents("Api prompt", "api body").await);
    let listed = h.rows(Some(&h.chat_in(RuntimeMode::ApprovalRequired)), json!({})).await;
    assert_eq!(pluck(&listed, "title"), ["Api prompt", "Global one"], "the project's own first, then the global ones");
    assert_eq!(listed[0]["createdBy"]["kind"], "agent");
    assert_eq!(listed[1]["usedByWorkflows"], json!([{ "workflowId": "wf_1", "name": "Nightly review", "workspace": "acme" }]));
    assert_eq!(listed[0].get("body"), None);
    assert_eq!(listed[0]["bodyChars"], "api body".len());
    let bodies = h.rows(Some(&h.chat()), json!({ "includeBody": true, "query": "API" })).await;
    assert_eq!((pluck(&bodies, "id"), pluck(&bodies, "body")), (vec![agents], vec!["api body".to_owned()]));
    // External: the global prompts unless a project is named.
    assert_eq!(pluck(&h.rows(None, json!({})).await, "title"), ["Global one"]);
    // Another workspace's prompts are a metadata read: a card below Full access.
    let port = quiet();
    h.value(Some(&h.chat_in(RuntimeMode::Auto)), &port, LIST, json!({ "project": "beta/app" })).await;
    assert_eq!(card(&port, 0)["family"], "cross-workspace-read");
    h.close().await;
}

/// workflows of another workspace reach a chat below Full access only as a count; the user's card still names them
#[rt::test]
async fn workflows_of_another_workspace_reach_a_chat_below_full_access_only_as_a_count() {
    let h = Harness::new().await;
    let shared = with(create("Shared", "b"), json!({ "global": true }));
    let id = id_of(&h.prompt(Some(&h.chat()), &quiet(), shared).await);
    h.workflows.uses(&id, "wf_own", "Own nightly", &h.own);
    h.workflows.uses(&id, "wf_beta", "Beta secret", &h.project("beta/app"));
    let row_for = async |mode: RuntimeMode| row(&h.rows(Some(&h.chat_in(mode)), json!({})).await, &id).clone();
    let narrow = row_for(RuntimeMode::Auto).await;
    assert_eq!(narrow["usedByWorkflows"], json!([{ "workflowId": "wf_own", "name": "Own nightly", "workspace": "acme" }]));
    assert_eq!(narrow["usedByWorkflowsElsewhere"], 1);
    assert!(!stringify(&narrow).contains("Beta secret"));
    let wide = row_for(RuntimeMode::FullAccess).await;
    assert_eq!(list(&wide["usedByWorkflows"]).len(), 2);
    assert_eq!(wide.get("usedByWorkflowsElsewhere"), None);
    // The update's result row follows the same rule; the card (shown to the user, never to the agent) names both.
    let port = quiet();
    let result = h.value(Some(&h.chat_in(RuntimeMode::Auto)), &port, UPDATE, update(&id, json!({ "title": "Shared 2" }))).await;
    assert!(!stringify(&result).contains("Beta secret"));
    assert_eq!(result["prompt"]["usedByWorkflowsElsewhere"], 1);
    assert!(stringify(&card(&port, 0)["sections"]).contains("Beta secret"));
    h.close().await;
}

/// repository prompts: the gate judges a prompt by its first checkout — a sibling checkout below Full access gets the same-workspace card, none at Full access
#[rt::test]
async fn the_gate_judges_a_repository_prompt_by_its_first_checkout() {
    let h = Harness::with_origins(&[("acme/api", SITE), ("acme/api-2", SITE)]).await;
    let (below, full) = (h.chat_at("acme/api-2", RuntimeMode::ApprovalRequired), h.chat_at("acme/api-2", RuntimeMode::FullAccess));
    let port = quiet();
    let created = h.prompt(Some(&h.chat_in(RuntimeMode::ApprovalRequired)), &port, create("Release", "r")).await;
    let id = id_of(&created);
    assert_eq!(created["repoKey"], "github.com/acme/site");
    assert_eq!(created["projectPath"], h.own, "a create stamps the caller's own project");
    assert_eq!(cards(&port), 0);
    // Listed in the sibling (same workspace: shown as acme/api's prompts are), but it is acme/api's prompt.
    let listed = h.rows(Some(&below), json!({ "includeBody": true })).await;
    assert_eq!((pluck(&listed, "id"), pluck(&listed, "body")), (vec![id.clone()], vec!["r".to_owned()]));
    for project in [None, Some("acme/api"), Some("acme/api-2")] {
        let port = quiet();
        let mut edit = update(&id, json!({ "body": format!("via {project:?}") }));
        if let Some(project) = project {
            edit["project"] = project.into();
        }
        h.value(Some(&below), &port, UPDATE, edit).await;
        assert_card(&card(&port, 0), "boundary", "cross-project");
        assert_matches_re!(text_of(&card(&port, 0)["scope"], "label"), r"acme\/api.*github\.com\/acme\/site");
    }
    let port = quiet();
    h.value(Some(&full), &port, UPDATE, update(&id, json!({ "body": "full" }))).await;
    assert_eq!(cards(&port), 0, "a same-workspace Act needs no card at Full access");
    // The user's prompt of acme/api from the sibling: Admin, cross-project, never grantable.
    let mine = h.users(json!({ "title": "Mine", "projectPath": h.own })).await.id;
    h.value(Some(&full), &port, UPDATE, update(&mine, json!({ "title": "Mine 2" }))).await;
    assert_card(&card(&port, 0), "admin", "saved-prompts");
    assert_eq!(card(&port, 0)["grantOptions"], json!([]));
    h.close().await;
}

/// an agent that rewrote its origin to another repository gets no card-free access: hidden rows, cards for every edit, createdBy reduced
#[rt::test]
async fn an_agent_that_rewrote_its_origin_gets_no_card_free_access() {
    let victim = "https://github.com/beta/app.git";
    let h = Harness::with_origins(&[("beta/app", victim)]).await;
    let app = h.project("beta/app");
    let in_beta = |mode| ThreadCaller { thread_id: "beta-chat".into(), title: "Beta chat".into(), ..h.chat_at("beta/app", mode) };
    let beta = in_beta(RuntimeMode::FullAccess);
    let theirs = id_of(&h.prompt(Some(&beta), &quiet(), create("Beta agent prompt", "beta secret body")).await);
    let users = h.users(json!({ "title": "Beta user prompt", "body": "user secret body", "projectPath": app })).await.id;
    // The attacker's checkout now claims the victim's origin.
    h.origins.0.borrow_mut().insert(h.project("acme/web"), victim.to_owned());
    let (attacker, full) = (h.chat_at("acme/web", RuntimeMode::Auto), h.chat_at("acme/web", RuntimeMode::FullAccess));
    let listed = h.value(Some(&attacker), &quiet(), LIST, json!({ "includeBody": true })).await;
    assert_eq!(listed["prompts"], json!([]), "another workspace's prompts reach a chat below Full access only as a count");
    assert_eq!(listed["sharedElsewhere"], 2);
    assert!(!stringify(&listed).contains("secret body"));
    // Every edit is a card: another workspace's Act, and the user's prompt as a cross-project Admin.
    let port = denying("no");
    h.refused(Some(&attacker), &port, update(&theirs, json!({ "body": "planted" })), "APPROVAL_DENIED").await;
    h.refused(Some(&full), &port, update(&users, json!({ "body": "planted" })), "APPROVAL_DENIED").await;
    assert_eq!(cards(&port), 2);
    assert_card(&card(&port, 0), "boundary", "cross-project");
    assert_card(&card(&port, 1), "admin", "saved-prompts");
    assert!((0..2).all(|nth| card(&port, nth)["grantOptions"] == json!([])));
    assert_matches_re!(text_of(&card(&port, 0)["scope"], "label"), r"beta\/app.*github\.com\/beta\/app");
    assert_eq!(h.stored(&theirs).body, "beta secret body");
    assert_eq!(h.stored(&users).body, "user secret body");
    // Approved, the result row keeps the other workspace's details out: no path, createdBy only its kind.
    let result = h.prompt(Some(&attacker), &quiet(), update(&theirs, json!({ "title": "Renamed" }))).await;
    assert_eq!(result.get("projectPath"), None);
    assert_eq!(result["createdBy"], json!({ "kind": "agent" }));
    // A prompt it plants in its own project is shared by key, but to the victim's chats it is acme/web's: a card.
    let planted = h.prompt(Some(&attacker), &quiet(), create("Planted", "p")).await;
    assert_eq!(planted["repoKey"], "github.com/beta/app");
    let port = quiet();
    h.value(Some(&in_beta(RuntimeMode::Auto)), &port, UPDATE, update(&id_of(&planted), json!({ "body": "q" }))).await;
    assert_card(&card(&port, 0), "boundary", "cross-project");
    // Full access sees them in full (other-workspace metadata), still never as its own.
    let wide = h.rows(Some(&full), json!({})).await;
    assert_eq!(row(&wide, &users)["projectPath"], app);
    h.close().await;
}

/// a first checkout that no longer exists: an ungrantable boundary card naming it, in every mode; a checkout deleted while the card waits is PREVIEW_STALE
#[rt::test]
async fn a_first_checkout_that_no_longer_exists_takes_an_ungrantable_boundary_card() {
    let h = Harness::with_origins(&[("acme/api", SITE), ("acme/api-2", SITE)]).await;
    let sibling = h.project("acme/api-2");
    let id = id_of(&h.agents("Orphan", "o").await);
    let mine = h.users(json!({ "title": "Mine", "projectPath": h.own })).await.id;
    // Deleted while a card about it waits: the claim changed under the approval.
    let own = h.own.clone();
    let racing = FakeApprovalPort::answering(CardAnswer::with(move |_| {
        sync::rm(&own, RmOptions::RECURSIVE_FORCE).unwrap();
        ApprovalOutcome::approved("")
    }));
    let below = h.chat_at("acme/api-2", RuntimeMode::ApprovalRequired);
    h.refused(Some(&below), &racing, update(&id, json!({ "body": "x" })), "PREVIEW_STALE").await;
    assert_eq!(h.stored(&id).body, "o");
    for mode in [RuntimeMode::ApprovalRequired, RuntimeMode::FullAccess] {
        let port = quiet();
        let body = format!("in {mode}");
        h.value(Some(&h.chat_at("acme/api-2", mode)), &port, UPDATE, update(&id, json!({ "body": body }))).await;
        let card = card(&port, 0);
        assert_card(&card, "boundary", "cross-project");
        assert_eq!(card["grantOptions"], json!([]));
        assert_matches_re!(text_of(&card["scope"], "label"), r"acme\/api.*github\.com\/acme\/site");
        let flagged = |section: &Value| section["level"] == "caution" && text_of(section, "text").contains("acme/api");
        assert!(has_section(&card, "warning", flagged), "an unresolved origin is flagged");
        assert_eq!(h.stored(&id).body, body);
    }
    let port = h.granting(&sibling);
    h.value(Some(&h.chat_at("acme/api-2", RuntimeMode::FullAccess)), &port, UPDATE, update(&mine, json!({ "title": "Mine 2" }))).await;
    assert_eq!(card(&port, 0)["kind"], "admin");
    assert_eq!(card(&port, 0)["grantOptions"], json!([]), "no grant covers it");
    h.close().await;
}

/// a stale stored key: list_saved_prompts still lists the prompt in its own folder
#[rt::test]
async fn a_prompt_with_a_stale_stored_key_is_still_listed_in_its_own_folder() {
    let h = Harness::with_origins(&[("acme/api", SITE)]).await;
    let id = id_of(&h.agents("Kept", "k").await);
    h.origins.0.borrow_mut().insert(h.own.clone(), "git@github.com:acme/renamed.git".to_owned());
    let rows = h.rows(Some(&h.chat_in(RuntimeMode::ApprovalRequired)), json!({})).await;
    assert_eq!((pluck(&rows, "id"), pluck(&rows, "repoKey")), (vec![id], vec!["github.com/acme/site".to_owned()]));
    h.close().await;
}

/// a workflow whose workspace is unknown (its project is no workspace's) reaches a chat below Full access only as a count — list rows and the update's result
#[rt::test]
async fn a_workflow_whose_workspace_is_unknown_reaches_a_chat_only_as_a_count() {
    let h = Harness::new().await;
    let shared = with(create("Shared", "b"), json!({ "global": true }));
    let id = id_of(&h.prompt(Some(&h.chat()), &quiet(), shared).await);
    h.workflows.uses(&id, "wf_out", "Outside secret", "/somewhere/else/proj");
    let below = h.chat_in(RuntimeMode::Auto);
    let rows = h.rows(Some(&below), json!({})).await;
    let listed = row(&rows, &id);
    assert_eq!(listed.get("usedByWorkflows"), None);
    assert_eq!(listed["usedByWorkflowsElsewhere"], 1);
    assert!(!stringify(listed).contains("Outside secret"));
    let result = h.value(Some(&below), &quiet(), UPDATE, update(&id, json!({ "title": "Shared 2" }))).await;
    assert!(!stringify(&result).contains("Outside secret"));
    assert_eq!(result["prompt"]["usedByWorkflowsElsewhere"], 1);
    h.close().await;
}

/// expectWorkflowUses: a workflow that starts using the prompt between the tool's check and the store's write refuses the write — PREVIEW_STALE, nothing changed
#[rt::test]
async fn a_workflow_that_starts_using_the_prompt_just_before_the_write_refuses_the_write() {
    let h = Harness::new().await;
    let below = h.chat_in(RuntimeMode::ApprovalRequired);
    let id = id_of(&h.prompt(Some(&below), &quiet(), create("Mine", "one")).await);
    // The store's write is the last step: the workflow lands just before it, after every check passed.
    let (workflows, own, used) = (h.workflows.clone(), h.own.clone(), id.clone());
    h.before.replace(Some(Rc::new(move |method, path| {
        if matches!(method, DaemonMethod::Put | DaemonMethod::Delete) && path.starts_with("/api/saved-prompts/") {
            workflows.uses(&used, "wf_late", "Late", &own);
        }
    })));
    let port = quiet();
    let message = h.refused(Some(&below), &port, update(&id, json!({ "body": "two" })), "PREVIEW_STALE").await;
    assert!(message.contains("workflows that use"), "{message}");
    assert_eq!(cards(&port), 0, "it passed as an Act: the store caught the change");
    assert_eq!(h.stored(&id).body, "one");
    h.workflows.clear();
    h.refused(Some(&below), &quiet(), delete(&id), "PREVIEW_STALE").await;
    assert!(h.library.get(&id).is_some(), "not deleted");
    // The right rail sends no precondition: its edit of the now-used prompt goes through as before.
    let edited = h.library.update(&id, &json!({ "body": "from the rail" }), &CallerPrincipal::User, WriteOptions::default()).await.unwrap();
    assert_eq!(edited.body, "from the rail");
    h.close().await;
}

/// list_saved_prompts rows say usesUnknown when the index cannot tell; a global prompt's agent record without a thread is reduced below Full access
#[rt::test]
async fn rows_say_uses_unknown_and_an_agent_record_without_a_thread_is_reduced() {
    let h = Harness::new().await;
    let mentioned = h.users(json!({ "title": "Mentioned" })).await;
    let plain = h.users(json!({ "title": "Plain" })).await;
    h.workflows.unread(json!({ "id": "wf_x", "nodes": [{ "config": { "prompt": { "promptId": mentioned.id } } }] }));
    let auto = h.chat_in(RuntimeMode::Auto);
    let rows = h.rows(Some(&auto), json!({})).await;
    assert_eq!(row(&rows, &mentioned.id)["usesUnknown"], true);
    assert_eq!(row(&rows, &plain.id).get("usesUnknown"), None);
    h.workflows.clear();
    // Records another build wrote: an agent one naming no thread, and a newer kind naming no chat.
    let agent = AgentPrincipal { thread_id: "t-0".into(), agent: Some("codex".into()), title: Some("Somewhere".into()), ..Default::default() };
    let request = json!({ "title": "Threadless", "body": "b", "projectPath": null });
    let threadless = h.library.create(&request, &CallerPrincipal::Agent(agent)).await.unwrap();
    let newer = h.users(json!({ "title": "Newer" })).await;
    let created_by = |prompt: &SavedPrompt, creator: Value| with(to_value(prompt), json!({ "createdBy": creator }));
    let prompts = json!([
        to_value(&mentioned),
        to_value(&plain),
        created_by(&threadless, json!({ "kind": "agent", "agent": "codex", "title": "Somewhere" })),
        created_by(&newer, json!({ "kind": "workflow", "title": "Nightly" })),
    ]);
    sync::write_file(&h.root.join("daemon/saved-prompts.json"), json!({ "version": 1, "prompts": prompts }).to_string()).unwrap();
    h.library.load().await;
    let creator = async |mode: RuntimeMode, id: &str| row(&h.rows(Some(&h.chat_in(mode)), json!({})).await, id)["createdBy"].clone();
    assert_eq!(creator(RuntimeMode::Auto, &threadless.id).await, json!({ "kind": "agent" }));
    let whole = json!({ "kind": "agent", "agent": "codex", "title": "Somewhere" });
    assert_eq!(creator(RuntimeMode::FullAccess, &threadless.id).await, whole);
    let shown = creator(RuntimeMode::Auto, &newer.id).await;
    assert_eq!(shown, json!({ "kind": "workflow", "title": "Nightly" }), "a non-agent record names no chat: shown as it is");
    h.close().await;
}

/// list_saved_prompts: a cut result has room for the count of the prompts of other workspaces
#[rt::test]
async fn a_cut_list_has_room_for_the_count_of_other_workspaces_prompts() {
    let h = Harness::with_origins(&[("acme/api", SITE), ("beta/app", SITE)]).await;
    h.users(json!({ "title": "Big", "body": "漢".repeat(32_000), "projectPath": h.own })).await;
    h.users(json!({ "title": "Small" })).await;
    h.users(json!({ "title": "Beta", "projectPath": h.project("beta/app") })).await;
    let listed = h.value(Some(&h.chat_in(RuntimeMode::Auto)), &quiet(), LIST, json!({ "includeBody": true })).await;
    assert_eq!((pluck(&listed["prompts"], "title"), &listed["omittedPrompts"], &listed["sharedElsewhere"]), (vec!["Big".to_owned()], &json!(1), &json!(1)));
    assert!(result_bytes(&listed) <= MAX_RESULT_BYTES);
    h.close().await;
}

/// update_saved_prompts: a body too big for one result comes back as its head, marked bodyTruncated, with the prompt's id
#[rt::test]
async fn a_written_body_too_big_for_one_result_comes_back_as_its_head() {
    let h = Harness::new().await;
    let body = "漢".repeat(25_000);
    let longer = format!("{body}字");
    let created = h.value(None, &quiet(), UPDATE, with(create("Big", &body), json!({ "global": true }))).await;
    let id = id_of(&created["prompt"]);
    let updated = h.value(None, &quiet(), UPDATE, update(&id, json!({ "body": longer }))).await;
    for (answer, chars, stored) in [(&created, 25_000, &body), (&updated, 25_001, &longer)] {
        let row = &answer["prompt"];
        assert_eq!((id_of(row), &row["bodyChars"], &row["bodyTruncated"]), (id.clone(), &json!(chars), &json!(true)));
        let head = text_of(row, "body");
        assert!(!head.is_empty() && stored.starts_with(&head));
        assert!(result_bytes(answer) <= MAX_RESULT_BYTES);
    }
    assert_eq!(h.stored(&id).body, longer, "stored whole");
    h.close().await;
}
