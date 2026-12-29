//! Port of apps/daemon/src/saved-prompts-routes.test.ts
//!
//! Route-level coverage for /api/saved-prompts, /api/git/working-diff and the saved-prompt cascades of the project/workspace delete routes:
//! status codes, the `{ code, message }` envelope, the 204 with no body. Inject only: nothing listens.
use crate::support::{LOCAL, Root, body, call, config, delete_cascades, list, pluck, resolved_split, send, server_with, text_of, with};
use async_trait::async_trait;
use fastify::{Fastify, Inject, InjectResponse};
use orq_api_5::api_pkg::{SavedPrompt, Workflow, WorkflowNodeType};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentPrincipal, CallerPrincipal, PRINCIPAL_TOKEN_HEADER};
use orq_api_workflows_3::api_pkg::workflows::testing::{test_node, test_workflow};
use orq_mcp_6::mcp::principal::mint_principal_token;
use orq_root_3::git::{GitOriginReader, GitService};
use orq_root_3::saved_prompts::{SavedPromptsService, SavedPromptsServiceOptions};
use orq_root_7::daemon_index::{ResolvedPaths, Services, TodoLists};
use orq_workflows_1::workflows::reference_index::{ReferenceIndexSource, WorkflowReferenceIndex};
use rt::console::silent;
use rt::fs::{RmOptions, sync};
use rt::json::{Value, to_value};
use rt::uri::encode_uri_component;
use serde_json::json;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

const PROMPTS: &str = "/api/saved-prompts";

/// The checkouts with an origin; no other directory is a repository.
#[derive(Default)]
struct Origins(RefCell<HashMap<String, String>>);
#[async_trait(?Send)]
impl GitOriginReader for Origins {
    async fn remote_url(&self, cwd: &str) -> rt::Result<Option<String>> {
        Ok(self.0.borrow().get(cwd).cloned())
    }
    async fn top_level(&self, cwd: &str) -> rt::Result<Option<String>> {
        Ok(self.0.borrow().contains_key(cwd).then(|| cwd.to_owned()))
    }
}

/// Notes every to-do cascade the delete routes ran, as `<method> <path>`.
#[derive(Default)]
struct TodoCascades(RefCell<Vec<String>>);
#[async_trait(?Send)]
impl TodoLists for TodoCascades {
    async fn delete_by_project_path(self: Rc<Self>, path: &str) {
        self.0.borrow_mut().push(format!("deleteByProjectPath {path}"));
    }
    async fn delete_by_workspace(self: Rc<Self>, _name: &str, path: &str) {
        self.0.borrow_mut().push(format!("deleteByWorkspace {path}"));
    }
}

struct Harness {
    root: Root,
    /// The live paths the routes AND the service read: changed as a config change does.
    resolved: Rc<ResolvedPaths>,
    saved_prompts: Rc<SavedPromptsService>,
    origins: Rc<Origins>,
    todos: Rc<TodoCascades>,
    workflows: Rc<RefCell<Vec<Rc<Workflow>>>>,
    app: Fastify,
}
impl Harness {
    /// Past its first run, so the library starts empty rather than seeded.
    async fn new() -> Self {
        let root = Root::new("orquester-saved-prompt-routes-", &["workspaces", "daemon"]);
        sync::write_file(&root.join("daemon/saved-prompts.json"), r#"{"version":1,"prompts":[]}"#).unwrap();
        Self::over(root).await
    }
    /// A directory where the file should be: every read fails, so the library is read-only.
    async fn unreadable() -> Self {
        Self::over(Root::new("orquester-saved-prompt-routes-", &["workspaces", "daemon/saved-prompts.json"])).await
    }
    async fn over(root: Root) -> Self {
        let resolved = Rc::new(resolved_split(&root.path));
        let (origins, todos) = (Rc::new(Origins::default()), Rc::new(TodoCascades::default()));
        // Wired as startDaemon wires it: the service reads the live paths at every use.
        let (dir, sandbox) = (resolved.clone(), resolved.clone());
        let saved_prompts = SavedPromptsService::new(SavedPromptsServiceOptions {
            file: root.join("daemon/saved-prompts.json"),
            workspaces_dir: Rc::new(move || dir.workspaces_dir.borrow().clone()),
            fs_root: Rc::new(move || sandbox.fs_root.borrow().clone()),
            git: Some(origins.clone()),
            logger: Some(silent()),
        });
        saved_prompts.load().await;
        let workflows: Rc<RefCell<Vec<Rc<Workflow>>>> = Rc::default();
        let stored = workflows.clone();
        // The delete routes' other cascades are stubbed: only the saved-prompt one is under test.
        let services = Services {
            saved_prompts: Some(saved_prompts.clone()),
            git: Some(GitService::new()),
            todos: Some(todos.clone()),
            // The store's reference index, over the (mutable) list as it is when read.
            workflow_references: Some(Rc::new(move || {
                let index = Rc::new(WorkflowReferenceIndex::default());
                index.rebuild(ReferenceIndexSource { workflows: &stored.borrow(), unreadable: &[], unavailable: None });
                index
            })),
            ..delete_cascades(&root.path)
        };
        let app = server_with(config(), resolved.clone(), services, LOCAL);
        Self { root, resolved, saved_prompts, origins, todos, workflows, app }
    }
    /// `<workspacesDir>/<project>`, made.
    fn project(&self, project: &str) -> String {
        self.root.mkdir(&format!("workspaces/{project}"));
        self.root.join(&format!("workspaces/{project}"))
    }
    async fn get(&self, url: &str) -> Value {
        let response = call(&self.app, "GET", url).await;
        assert_eq!(response.status_code, 200, "{url}: {}", response.body());
        body(&response)
    }
    async fn post(&self, payload: Value) -> InjectResponse {
        send(&self.app, "POST", PROMPTS, payload).await
    }
    /// The prompt a POST that succeeds answers.
    async fn created(&self, title: &str, project_path: Option<&str>) -> Value {
        let response = self.post(new_prompt(title, project_path)).await;
        assert_eq!(response.status_code, 201, "{}", response.body());
        body(&response)
    }
    /// A prompt of the library itself.
    async fn prompt(&self, project_path: Option<&str>) -> SavedPrompt {
        self.saved_prompts.create(&new_prompt("T", project_path), &CallerPrincipal::User).await.unwrap()
    }
    async fn deletes(&self, url: &str, status: i64) {
        let response = call(&self.app, "DELETE", url).await;
        assert_eq!(response.status_code, status, "{url}: {}", response.body());
    }
    /// `app.inject({ method, url, payload, headers: as(principal) })`.
    async fn as_principal(&self, principal: &CallerPrincipal, method: &str, url: &str, payload: Value) -> InjectResponse {
        let token = mint_principal_token(principal).token;
        self.app.inject(Inject::new(method, url).header(PRINCIPAL_TOKEN_HEADER, token).json(&payload)).await.unwrap()
    }
    async fn close(self) {
        self.app.close().await.unwrap();
    }
}

fn new_prompt(title: &str, project_path: Option<&str>) -> Value {
    json!({ "title": title, "body": "b", "projectPath": project_path })
}
fn prompt_url(prompt: &Value) -> String {
    format!("{PROMPTS}/{}", text_of(prompt, "id"))
}
fn of_project(path: &str) -> String {
    format!("{PROMPTS}?projectPath={}", encode_uri_component(path))
}
#[track_caller]
fn assert_refused(response: &InjectResponse, status: i64, code: &str) {
    assert_eq!(response.status_code, status, "{}", response.body());
    assert_eq!(body(response)["code"], code, "{}", response.body());
    assert!(body(response)["message"].is_string());
}

/// saved prompts: create, list, update, use and delete over HTTP
#[rt::test]
async fn a_prompt_is_created_listed_updated_used_and_deleted_over_http() {
    let h = Harness::new().await;
    assert_eq!(h.get(PROMPTS).await, json!({ "prompts": [] }));
    let created = h.post(json!({ "title": "Explain", "body": "Explain {project}", "projectPath": null })).await;
    assert_eq!(created.status_code, 201);
    let prompt = body(&created);
    assert_eq!(prompt["title"], "Explain");
    assert_eq!(h.get(PROMPTS).await, json!({ "prompts": [prompt] }));

    let updated = send(&h.app, "PUT", &prompt_url(&prompt), json!({ "pinned": true })).await;
    assert_eq!(updated.status_code, 200);
    assert_eq!(body(&updated)["pinned"], true);

    // No body at all, as the client sends it.
    let used = call(&h.app, "POST", &format!("{}/used", prompt_url(&prompt))).await;
    assert_eq!(used.status_code, 200);
    assert_eq!(body(&used)["useCount"], 1);
    assert!(body(&used)["lastUsedAt"].is_string());

    let deleted = call(&h.app, "DELETE", &prompt_url(&prompt)).await;
    assert_eq!(deleted.status_code, 204);
    assert_eq!(deleted.body(), "", "a 204 carries no body");
    assert_eq!(h.get(PROMPTS).await, json!({ "prompts": [] }));
    h.close().await;
}

/// saved prompts: refusals are { code, message } with the service's status
#[rt::test]
async fn refusals_are_a_code_and_a_message_with_the_services_status() {
    let h = Harness::new().await;
    let refused = async |method: &str, url: &str, payload: Option<Value>, status: i64, code: &str| {
        let response = match payload {
            Some(payload) => send(&h.app, method, url, payload).await,
            None => call(&h.app, method, url).await,
        };
        assert_refused(&response, status, code);
    };
    refused("POST", PROMPTS, Some(new_prompt(" ", None)), 400, "INVALID_REQUEST").await;
    refused("POST", PROMPTS, None, 400, "INVALID_REQUEST").await;
    refused("POST", PROMPTS, Some(new_prompt("t", Some("/etc"))), 400, "INVALID_PROJECT_PATH").await;
    refused("GET", "/api/saved-prompts?projectPath=%2Fetc", None, 400, "INVALID_PROJECT_PATH").await;
    refused("PUT", "/api/saved-prompts/nope", Some(json!({ "title": "x" })), 404, "SAVED_PROMPT_NOT_FOUND").await;
    refused("DELETE", "/api/saved-prompts/nope", None, 404, "SAVED_PROMPT_NOT_FOUND").await;
    refused("POST", "/api/saved-prompts/nope/used", None, 404, "SAVED_PROMPT_NOT_FOUND").await;
    h.close().await;
}

/// saved prompts: ?projectPath= adds that project's prompts to the global ones
#[rt::test]
async fn the_project_path_query_adds_that_projects_prompts_to_the_global_ones() {
    let h = Harness::new().await;
    let site = h.project("acme/site");
    let global = text_of(&h.created("G", None).await, "id");
    let scoped = h.created("S", Some(&site)).await;
    assert_eq!(scoped["projectPath"], site);
    let ids = async |url: &str| pluck(&h.get(url).await["prompts"], "id");
    assert_eq!(ids(&of_project(&site)).await, [global.clone(), text_of(&scoped, "id")]);
    assert_eq!(ids(PROMPTS).await, std::slice::from_ref(&global));
    assert_eq!(ids("/api/saved-prompts?projectPath=").await, [global], "an empty value is no project");
    h.close().await;
}

/// repository prompts list and stay editable from another checkout after deleting the original workspace
#[rt::test]
async fn repository_prompts_outlive_the_original_workspace_in_another_checkout() {
    let h = Harness::new().await;
    let (site, clone) = (h.project("acme/site"), h.project("other/site2"));
    let remotes = [(site.clone(), "git@github.com:acme/site.git"), (clone.clone(), "https://github.com/acme/site.git")];
    h.origins.0.borrow_mut().extend(remotes.map(|(path, remote)| (path, remote.to_owned())));
    let prompt = h.created("Shared", Some(&site)).await;
    let url = of_project(&clone);
    assert_eq!(h.get(&url).await, json!({ "prompts": [prompt], "projectRepoKey": "github.com/acme/site" }));
    h.deletes("/api/workspaces/acme/projects/site", 204).await;
    h.deletes("/api/workspaces/acme", 204).await;
    let edited = send(&h.app, "PUT", &prompt_url(&prompt), json!({ "title": "Edited from clone" })).await;
    assert_eq!(edited.status_code, 200, "{}", edited.body());
    assert_eq!(h.get(&url).await["prompts"][0]["title"], "Edited from clone");
    h.close().await;
}

/// deleting a project, then its workspace, deletes their folder prompts
#[rt::test]
async fn deleting_a_project_then_its_workspace_deletes_their_folder_prompts() {
    let h = Harness::new().await;
    let (site, docs, other) = (h.project("acme/site"), h.project("acme/docs"), h.project("other/site"));
    let global = h.prompt(None).await.id;
    let (in_site, in_docs, in_other) = (h.prompt(Some(&site)).await.id, h.prompt(Some(&docs)).await.id, h.prompt(Some(&other)).await.id);
    let kept = |id: &str| h.saved_prompts.get(id).is_some();

    h.deletes("/api/workspaces/acme/projects/site", 204).await;
    assert!(!kept(&in_site), "the project's prompt went with it");
    assert!(kept(&in_docs));

    h.deletes("/api/workspaces/acme", 204).await;
    assert!(!kept(&in_docs), "every project of the workspace");
    assert!(kept(&in_other), "another workspace's prompt stays");
    assert!(kept(&global), "global prompts stay");
    let workspace = h.root.join("workspaces/acme");
    assert_eq!(*h.todos.0.borrow(), [format!("deleteByProjectPath {site}"), format!("deleteByWorkspace {workspace}")]);
    h.close().await;
}

/// a workspace or project that is a symlink is not deleted, nor is what it points to
#[rt::test]
async fn a_workspace_or_project_that_is_a_symlink_is_not_deleted_nor_is_what_it_points_to() {
    let h = Harness::new().await;
    let site = h.project("acme/site");
    let workspaces = h.root.join("workspaces");
    sync::symlink(&format!("{workspaces}/acme"), &format!("{workspaces}/linked")).unwrap();
    sync::symlink(&site, &format!("{workspaces}/acme/linked")).unwrap();

    for url in ["/api/workspaces/linked", "/api/workspaces/linked/projects/site", "/api/workspaces/acme/projects/linked"] {
        h.deletes(url, 404).await;
    }
    assert!(sync::exists(&site));
    assert!(h.todos.0.borrow().is_empty());

    // A workspaces root that is a link itself still works.
    let root = h.root.join("linked-root");
    sync::symlink(&workspaces, &root).unwrap();
    *h.resolved.workspaces_dir.borrow_mut() = root;
    h.deletes("/api/workspaces/acme/projects/site", 204).await;
    assert!(!sync::exists(&site));
    h.close().await;
}

/// a delete whose rm fails leaves the project's prompts and to-dos alone
#[rt::test]
async fn a_delete_whose_rm_fails_leaves_the_projects_prompts_and_to_dos_alone() {
    // Root can remove anything (TS skips there too).
    if rt::process::getuid() == 0 {
        return;
    }
    let h = Harness::new().await;
    let locked = h.project("acme/site/locked");
    let site = h.root.join("workspaces/acme/site");
    sync::write_file(&format!("{locked}/file.txt"), "x").unwrap();
    // Its entries cannot be unlinked, so removing the tree fails.
    sync::chmod(&locked, 0o500).unwrap();
    let prompt = h.prompt(Some(&site)).await;
    h.deletes("/api/workspaces/acme/projects/site", 500).await;
    h.deletes("/api/workspaces/acme", 500).await;
    sync::chmod(&locked, 0o700).unwrap();
    assert!(h.saved_prompts.get(&prompt.id).is_some(), "the prompt outlives both failed deletes");
    assert!(h.todos.0.borrow().is_empty(), "and so do the to-dos");
    h.close().await;
}

/// a read-only library answers reads, refuses writes with a 503, and never fails a project delete
#[rt::test]
async fn a_read_only_library_answers_reads_refuses_writes_and_never_fails_a_project_delete() {
    let h = Harness::unreadable().await;
    assert_eq!(h.get(PROMPTS).await, json!({ "prompts": [] }));
    let any = "/api/saved-prompts/any";
    let writes = [
        h.post(new_prompt("T", None)).await,
        send(&h.app, "PUT", any, json!({ "title": "x" })).await,
        call(&h.app, "DELETE", any).await,
        call(&h.app, "POST", "/api/saved-prompts/any/used").await,
    ];
    for response in &writes {
        assert_refused(response, 503, "SAVED_PROMPTS_UNAVAILABLE");
    }
    h.project("acme/site");
    // The cascade has nothing to do, and does not fail the delete.
    h.deletes("/api/workspaces/acme/projects/site", 204).await;
    h.close().await;
}

/// a workspaces directory moved at runtime is followed by validation and cascades alike
#[rt::test]
async fn a_workspaces_directory_moved_at_runtime_is_followed_by_validation_and_cascades() {
    let h = Harness::new().await;
    let old = h.project("acme/site");
    h.root.mkdir("moved-workspaces/acme/site");
    let (moved, site) = (h.root.join("moved-workspaces"), h.root.join("moved-workspaces/acme/site"));
    // What PUT /api/config/daemon does: reassign the live paths in place, no restart.
    h.resolved.workspaces_dir.replace(moved.clone());
    h.resolved.fs_root.replace(moved);
    let id = text_of(&h.created("T", Some(&site)).await, "id");
    assert_eq!(pluck(&h.get(&of_project(&site)).await["prompts"], "id"), std::slice::from_ref(&id));
    // A project under the old directory is no longer one.
    assert_refused(&h.post(new_prompt("T", Some(&old))).await, 400, "INVALID_PROJECT_PATH");
    h.deletes("/api/workspaces/acme/projects/site", 204).await;
    assert!(h.saved_prompts.get(&id).is_none(), "the cascade followed the move too");
    h.close().await;
}

/// working diff route rejects missing and outside paths
#[rt::test]
async fn the_working_diff_route_rejects_missing_and_outside_paths() {
    let h = Harness::new().await;
    assert_refused(&call(&h.app, "GET", "/api/git/working-diff").await, 400, "INVALID_REQUEST");
    let outside = format!("/api/git/working-diff?path={}", encode_uri_component(&h.root.path));
    assert_refused(&call(&h.app, "GET", &outside).await, 403, "FS_FORBIDDEN");
    h.close().await;
}

/// saved prompts: createdBy and the pin refusal follow the server-stamped principal, never the body
#[rt::test]
async fn created_by_and_the_pin_refusal_follow_the_stamped_principal_never_the_body() {
    let h = Harness::new().await;
    let agent = CallerPrincipal::Agent(AgentPrincipal {
        thread_id: "t-1".into(),
        project_path: String::new(),
        agent: Some("codex".into()),
        title: Some("Docs".into()),
        ..Default::default()
    });
    let by_agent = with(new_prompt("By agent", None), json!({ "createdBy": { "kind": "user" } }));
    let created = h.as_principal(&agent, "POST", PROMPTS, by_agent).await;
    assert_eq!(created.status_code, 201, "{}", created.body());
    let prompt = body(&created);
    assert_eq!(prompt["createdBy"], json!({ "kind": "agent", "threadId": "t-1", "agent": "codex", "title": "Docs" }));

    // A forged body field from the user's own UI is ignored too.
    let forged = h.post(with(new_prompt("Mine", None), json!({ "createdBy": { "kind": "agent", "threadId": "x" } }))).await;
    assert_eq!(body(&forged).get("createdBy"), None);

    let pin = json!({ "pinned": true });
    for principal in [&agent, &CallerPrincipal::External { credential_id: Some("cred_1".into()) }] {
        let refused = h.as_principal(principal, "PUT", &prompt_url(&prompt), pin.clone()).await;
        assert_refused(&refused, 403, "AGENT_PROMPT_PIN_REFUSED");
    }
    // The user's UI (no token) pins it.
    let pinned = send(&h.app, "PUT", &prompt_url(&prompt), pin).await;
    assert_eq!(pinned.status_code, 200);
    assert_eq!(body(&pinned)["pinned"], true);
    h.close().await;
}

/// saved prompts: list rows name the workflows that reference each prompt, read live from the workflow store's reference index
#[rt::test]
async fn list_rows_name_the_workflows_that_reference_each_prompt_read_live() {
    let h = Harness::new().await;
    let prompt = text_of(&h.created("Used", None).await, "id");
    let uses = async || h.get(PROMPTS).await["prompts"][0].get("usedByWorkflows").cloned();
    assert_eq!(uses().await, None, "absent when none references it");
    let add = |id: &str, name: &str, project: Value| {
        let config = json!({ "prompt": { "kind": "saved", "promptId": prompt } });
        let agent = test_node("n", WorkflowNodeType::Agent, config, json!({ "name": "Agent" }));
        let workflow = test_workflow(&[agent], &[], json!({ "id": id, "name": name, "project": project }));
        h.workflows.borrow_mut().push(Rc::new(workflow));
    };
    // TS leaves the project out; a typed workflow always has one, here in no workspace.
    add("wf_1", "Nightly", json!({ "kind": "existing", "projectPath": "/elsewhere" }));
    assert_eq!(uses().await, Some(json!([{ "workflowId": "wf_1", "name": "Nightly" }])), "no workspace's project: none named");
    add("wf_2", "Temp", json!({ "kind": "temp", "workspace": "beta", "source": { "kind": "empty" } }));
    add("wf_3", "Api", json!({ "kind": "existing", "projectPath": h.root.join("workspaces/acme/api") }));
    let rows = uses().await.unwrap();
    let workspaces: Vec<Option<&str>> = list(&rows).iter().map(|row| row["workspace"].as_str()).collect();
    assert_eq!(workspaces, [None, Some("beta"), Some("acme")], "each workflow's own workspace");
    // `?usedByWorkflows=omit`: a caller that reads the reference index itself gets the rows without it.
    let omitted = h.get("/api/saved-prompts?usedByWorkflows=omit").await;
    assert_eq!(list(&omitted["prompts"]).len(), 1);
    assert_eq!(omitted["prompts"][0].get("usedByWorkflows"), None);
    // Never persisted: the stored record has no such field.
    assert_eq!(to_value(&h.saved_prompts.get(&prompt).unwrap()).get("usedByWorkflows"), None);
    h.close().await;
}

/// GET /api/saved-prompts/:id answers one prompt whatever its scope (a repository prompt no checkout lists too); 404 when none
#[rt::test]
async fn one_prompt_is_answered_by_id_whatever_its_scope() {
    let h = Harness::new().await;
    let site = h.project("acme/site");
    h.origins.0.borrow_mut().insert(site.clone(), "git@github.com:acme/site.git".into());
    let prompt = h.created("Shared", Some(&site)).await;
    sync::rm(&site, RmOptions::RECURSIVE_FORCE).unwrap();
    assert_eq!(h.get(&prompt_url(&prompt)).await, prompt);
    assert_refused(&call(&h.app, "GET", "/api/saved-prompts/nope").await, 404, "SAVED_PROMPT_NOT_FOUND");
    h.close().await;
}
