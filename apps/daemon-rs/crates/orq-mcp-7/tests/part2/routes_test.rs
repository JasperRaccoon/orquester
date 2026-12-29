//! Port of apps/daemon/src/session-profiles/routes.test.ts
use async_trait::async_trait;
use fastify::{Fastify, FastifyOptions, Inject, InjectResponse};
use orq_agent_profile_1::agent_profile::import::{ProfileImportStore, ProfileImportStoreOptions};
use orq_agent_profile_infra_1::agent_profile::adapters::types::{PluginSourceLocation, PortableItem, PortableMcpServer, ProfileLogger};
use orq_api_5::api_pkg::{
    AgentProfileSnapshot, ImportSessionProfileResponse, McpTransport, ProfileImportScanResponse, ProfileInstructionsResponse, ProfileItemDetail,
    SESSION_PROFILES_CHANNEL, SessionProfileAgentId, SessionProfileDetail, SessionProfileImportResponse, SessionProfileMutationResponse, Workflow,
    session_profile_routes as routes,
};
use orq_mcp_7::session_profiles::routes::{SessionProfileRouteDeps, register_session_profile_routes};
use orq_root_3::broadcaster::EventPublisher;
use orq_root_3::session_profiles::files::{ZipEntry, build_zip};
use orq_session_profiles_1::session_profiles::store::{SessionProfileStore, SessionProfileStoreOptions};
use orq_session_profiles_2::session_profiles::imports::{SessionProfileGlobalConfig, SessionProfileImports, SessionProfileImportsOptions};
use orq_session_profiles_3::session_profiles::service::{SessionProfileService, SessionProfileServiceOptions, publish_session_profile_events};
use orq_workflows_1::workflows::reference_index::{ReferenceIndexSource, WorkflowReferenceIndex};
use rt::testing::{TempDir, temp_dir};
use rt::{Error, Result, buffer, fs, json};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;

const SECRET: &str = "xoxb-THE-SECRET-VALUE";

/// `(channel, type, payload)` of every published event.
#[derive(Default)]
struct Published(RefCell<Vec<(String, String, Value)>>);
impl EventPublisher for Published {
    fn publish(&self, channel: &str, r#type: &str, payload: Value) {
        self.0.borrow_mut().push((channel.into(), r#type.into(), payload));
    }
}

type References = Rc<dyn Fn() -> Option<Rc<WorkflowReferenceIndex>>>;

struct Harness {
    app: Fastify,
    events: Rc<Published>,
    _appdir: TempDir,
}
impl Harness {
    async fn new() -> Self {
        Self::with(None).await
    }
    async fn with(workflow_references: Option<References>) -> Self {
        let appdir = temp_dir("orq-session-profile-routes-");
        let store = SessionProfileStore::new(SessionProfileStoreOptions { appdir: appdir.path().to_owned(), now: None, new_id: None });
        let service = SessionProfileService::new(SessionProfileServiceOptions::new(store));
        service.init().await.unwrap();
        let events = Rc::new(Published::default());
        publish_session_profile_events(&service, events.clone());
        let app = Fastify::new(FastifyOptions::default());
        register_session_profile_routes(&app, SessionProfileRouteDeps { service, imports_dir: appdir.join("imports"), workflow_references });
        app.ready().await.unwrap();
        Self { app, events, _appdir: appdir }
    }
    async fn send(&self, request: Inject) -> InjectResponse {
        self.app.inject(request).await.unwrap()
    }
    async fn get(&self, url: String) -> InjectResponse {
        self.send(Inject::get(url)).await
    }
    async fn post(&self, url: String, payload: Value) -> InjectResponse {
        self.send(Inject::post(url).payload(payload)).await
    }
    async fn delete(&self, url: String) -> InjectResponse {
        self.send(Inject::delete(url)).await
    }
    async fn profile(&self, name: &str) -> SessionProfileDetail {
        self.post(routes::LIST.into(), json!({"name": name})).await.json_as().unwrap()
    }
}

/// `(error.code, error.message)` of a refusal.
fn refusal(response: &InjectResponse) -> (String, String) {
    let body = response.json().unwrap();
    let field = |name: &str| body["error"][name].as_str().unwrap_or_else(|| panic!("no error.{name}: {body}")).to_owned();
    (field("code"), field("message"))
}

/// A stored workflow whose agent block launches with `profile_id`.
fn using_workflow(id: &str, profile_id: &str) -> Rc<Workflow> {
    const STAMP: &str = "2026-10-18T00:00:00.000Z";
    let workflow = json!({
        "id": id, "name": format!("WF {id}"), "enabled": true, "revision": 1, "project": {"kind": "existing", "projectPath": "/w/acme/api"},
        "settings": {
            "overlap": "skip", "maxConcurrent": 2, "timezone": "UTC", "notify": {"onFailure": true, "onSuccess": false}, "keepFailedTempDays": 3
        },
        "nodes": [{
            "id": "a", "name": "Fix", "type": "agent", "position": {"x": 0, "y": 0},
            "config": {
                "prompt": {"kind": "text", "text": "x"}, "chain": [{"agent": "claude", "model": "default"}], "profileId": profile_id
            },
        }],
        "edges": [], "createdAt": STAMP, "updatedAt": STAMP,
    });
    Rc::new(json::from_value(workflow).unwrap())
}

fn rebuild(index: &WorkflowReferenceIndex, workflows: &[Rc<Workflow>]) {
    index.rebuild(ReferenceIndexSource { workflows, ..Default::default() });
}

// session profile delete guard (the saved-prompt expectWorkflowUses pattern)

struct Guarded {
    h: Harness,
    profile: SessionProfileDetail,
}
impl Guarded {
    /// A profile "Ops" behind routes whose reference index is `index`.
    async fn new(index: Option<Rc<WorkflowReferenceIndex>>) -> Self {
        let h = Harness::with(Some(Rc::new(move || index.clone()))).await;
        let profile = h.profile("Ops").await;
        Self { h, profile }
    }
    async fn del(&self, expect: Option<&str>) -> InjectResponse {
        let expect = expect.map(|expect| format!("&expectWorkflowUses={expect}")).unwrap_or_default();
        self.h.delete(format!("{}?revision={}{expect}", routes::profile(&self.profile.id), self.profile.revision)).await
    }
    async fn exists(&self) -> bool {
        self.h.get(routes::profile(&self.profile.id)).await.status_code == 200
    }
}

/// refuses 409 WORKFLOW_USES_CHANGED, nothing deleted, unless the uses are exactly the ones confirmed; any order
#[rt::test]
async fn delete_refuses_unless_the_uses_are_the_confirmed_ones() {
    let index = Rc::new(WorkflowReferenceIndex::new());
    let g = Guarded::new(Some(index.clone())).await;
    let id = &g.profile.id;
    rebuild(&index, &[using_workflow("wf_1", id), using_workflow("wf_2", id), using_workflow("wf_3", "other")]);
    let stale = g.del(Some("")).await;
    assert_eq!(stale.status_code, 409);
    let (code, message) = refusal(&stale);
    assert_eq!(code, "WORKFLOW_USES_CHANGED");
    assert!(message.contains(r#""WF wf_1", "WF wf_2""#), "names the workflows that use it now: {message}");
    assert_eq!(g.del(Some("wf_1")).await.status_code, 409, "one of two is not the set");
    assert!(g.exists().await, "nothing was deleted");
    assert_eq!(g.del(Some("wf_2,wf_1")).await.status_code, 200);
    assert!(!g.exists().await);
}

/// an empty expectation deletes an unused profile; without one (an older client) nothing is checked
#[rt::test]
async fn delete_with_an_empty_expectation_or_none() {
    let index = Rc::new(WorkflowReferenceIndex::new());
    rebuild(&index, &[]);
    let unused = Guarded::new(Some(index.clone())).await;
    assert_eq!(unused.del(Some("")).await.status_code, 200);
    let used = Guarded::new(Some(index.clone())).await;
    rebuild(&index, &[using_workflow("wf_1", &used.profile.id)]);
    assert_eq!(used.del(None).await.status_code, 200, "no precondition: the delete goes through");
}

/// fails closed: unknown uses, or no index, refuse a delete that names the precondition; a malformed one is 400
#[rt::test]
async fn delete_fails_closed() {
    let unloaded = Guarded::new(Some(Rc::new(WorkflowReferenceIndex::new()))).await;
    let refused = unloaded.del(Some("")).await;
    assert_eq!(refused.status_code, 409);
    assert!(refusal(&refused).1.contains("cannot tell"));
    let no_index = Guarded::new(None).await;
    assert_eq!(no_index.del(Some("")).await.status_code, 409);
    assert!(no_index.exists().await);
    let twice = format!("{}?revision=1&expectWorkflowUses=a&expectWorkflowUses=b", routes::profile(&no_index.profile.id));
    assert_eq!(no_index.h.delete(twice).await.status_code, 400);
}

// session profile routes

/// runs the CRUD flow and never answers a secret value
#[rt::test]
async fn runs_the_crud_flow_without_secrets() {
    let h = Harness::new().await;
    let created = h.post(routes::LIST.into(), json!({"name": "Editor", "icon": "\u{1F3AC}"})).await;
    assert_eq!(created.status_code, 201, "{}", created.body());
    let profile = created.json().unwrap();
    let id = profile["id"].as_str().unwrap();
    assert_eq!(profile["revision"], "1");
    assert_eq!(profile["settings"]["hideBuiltinSkills"], json!({"claude": true, "codex": true, "grok": true, "opencode": true}));
    let preparation = profile["preparation"].as_array().unwrap();
    assert_eq!(preparation.len(), 4);
    assert!(preparation.iter().all(|status| status["state"] == "not-prepared"));

    let mcp = json!({"name": "slack", "transport": "http", "url": "https://mcp.example", "headers": [{"key": "Authorization", "value": SECRET}]});
    let item = h.post(routes::items(id), json!({"revision": "1", "draft": {"kind": "mcp", "agents": "all", "mcp": mcp}})).await;
    assert_eq!(item.status_code, 201, "{}", item.body());
    let after_item = item.json().unwrap();
    let item_id = after_item["itemId"].as_str().filter(|id| !id.is_empty()).unwrap();
    assert_eq!(after_item["profile"]["revision"], "2");
    assert_eq!(after_item["profile"]["counts"]["mcp"]["total"], 1);

    let reads = [h.get(routes::LIST.into()).await, h.get(routes::profile(id)).await, h.get(routes::item(id, item_id)).await];
    for res in [&item].into_iter().chain(&reads) {
        assert!(res.status_code < 300, "{}", res.body());
        assert!(!res.body().contains(SECRET), "a secret value crossed the wire");
    }
    let detail = reads[2].json().unwrap();
    assert_eq!(detail["kind"], "mcp");
    assert_eq!(detail["mcp"]["headers"], json!([{"key": "Authorization", "set": true}]));
    assert_eq!(reads[0].json().unwrap()["profiles"][0]["name"], "Editor");

    let toggled = h.post(routes::item_enabled(id, item_id), json!({"revision": "2", "enabled": false})).await;
    assert_eq!(toggled.json().unwrap()["profile"]["counts"]["mcp"]["enabled"], 0);

    let instructions = h.send(Inject::put(routes::instructions(id)).payload(json!({"revision": "3", "text": "Edit videos."}))).await;
    assert_eq!(instructions.status_code, 200, "{}", instructions.body());
    assert_eq!(h.get(routes::instructions(id)).await.json().unwrap(), json!({"text": "Edit videos.", "revision": "4"}));

    assert_eq!(h.get(routes::prepare_status(id)).await.json().unwrap()["revision"], "4");

    let copy = h.post(routes::duplicate(id), json!({})).await;
    assert_eq!(copy.status_code, 201, "{}", copy.body());
    assert_eq!(copy.json().unwrap()["name"], "Editor copy");
    assert!(!copy.body().contains(SECRET));

    let removed_item = h.delete(format!("{}?revision=4", routes::item(id, item_id))).await;
    assert_eq!(removed_item.status_code, 200, "{}", removed_item.body());
    let removed = h.delete(format!("{}?revision=5", routes::profile(id))).await;
    assert_eq!(removed.json().unwrap(), json!({"profileId": id, "deleted": true}));

    let events = h.events.0.borrow();
    assert!(events.iter().all(|(channel, ..)| channel == SESSION_PROFILES_CHANNEL));
    assert!(!json::stringify(&*events).contains(SECRET));
    assert_eq!(
        events.iter().map(|(_, r#type, _)| r#type.as_str()).collect::<Vec<_>>(),
        [
            "sessionProfile.changed",
            "sessionProfile.changed",
            "sessionProfile.changed",
            "sessionProfile.changed",
            "sessionProfile.changed",
            "sessionProfile.changed",
            "sessionProfile.deleted",
        ]
    );
}

/// Each request answers its status and its `error.code`.
async fn refusals(h: &Harness, cases: Vec<(&str, Inject, i64, &str)>) {
    for (label, request, status, code) in cases {
        let res = h.send(request).await;
        assert_eq!(res.status_code, status, "{label}: {}", res.body());
        assert_eq!(refusal(&res).0, code, "{label}");
    }
}

/// answers refusals in the {error: {code, message}} shape
#[rt::test]
async fn answers_refusals_in_the_error_shape() {
    let h = Harness::new().await;
    let id = &h.profile("P").await.id;
    let item = |draft: Value| Inject::post(routes::items(id)).payload(json!({"revision": "1", "draft": draft}));
    let cases = vec![
        ("stale revision", Inject::put(routes::profile(id)).payload(json!({"revision": "0", "name": "Q"})), 409, "PROFILE_CONFLICT"),
        ("missing revision", Inject::put(routes::profile(id)).payload(json!({"name": "Q"})), 400, "INVALID_REQUEST"),
        ("unknown profile", Inject::get(routes::profile("nope")), 404, "PROFILE_NOT_FOUND"),
        ("path-like profile id", Inject::get(routes::profile("../../etc")), 404, "PROFILE_NOT_FOUND"),
        ("unknown item", Inject::get(routes::item(id, "nope")), 404, "ITEM_NOT_FOUND"),
        ("duplicate name", Inject::post(routes::LIST).payload(json!({"name": "p"})), 409, "PROFILE_NAME_TAKEN"),
        ("plugin by hand", item(json!({"kind": "plugin", "agents": ["claude"], "plugin": {"name": "x"}})), 400, "KIND_NOT_SUPPORTED"),
        (
            "unknown agent in scope",
            item(json!({"kind": "skill", "agents": ["cursor"], "document": {"name": "a", "body": ""}})),
            400,
            "INVALID_REQUEST",
        ),
        (
            "bad skill name",
            item(json!({"kind": "skill", "document": {"name": "Bad Name", "frontmatter": {"description": "d"}, "body": ""}})),
            400,
            "INVALID_NAME",
        ),
        ("not JSON", Inject::post(routes::LIST).payload("{nope").header("content-type", "application/json"), 400, "INVALID_REQUEST"),
    ];
    refusals(&h, cases).await;
}

/// a JSON body over the route limit is 413 naming that limit
#[rt::test]
async fn a_body_over_the_limit_is_413_naming_that_limit() {
    let h = Harness::new().await;
    let text = "x".repeat(1024 * 1024);
    for (url, payload, limit) in [
        (routes::profile("p"), json!({"revision": "1", "description": text}), 1),
        (routes::instructions("p"), json!({"revision": "1", "text": text.repeat(4)}), 4),
    ] {
        let res = h.send(Inject::put(url).payload(payload)).await;
        assert_eq!(res.status_code, 413, "{}", res.body());
        let message = format!("The request body is larger than {limit} MiB.");
        assert_eq!(res.json().unwrap(), json!({"error": {"code": "INVALID_REQUEST", "message": message}}));
    }
}

/// keeps an MCP server's Run in box switch (boxes)
#[rt::test]
async fn keeps_the_run_in_box_switch() {
    let h = Harness::new().await;
    let id = &h.profile("Box").await.id;
    let create = async |revision: &str, name: &str, run_in_box: Option<Value>| {
        let mut mcp = json!({"name": name, "transport": "stdio", "command": "srv"});
        if let Some(run_in_box) = run_in_box {
            mcp["runInBox"] = run_in_box;
        }
        h.post(routes::items(id), json!({"revision": revision, "draft": {"kind": "mcp", "agents": "all", "mcp": mcp}})).await
    };
    let in_box = create("1", "inbox", Some(json!(true))).await;
    assert_eq!(in_box.status_code, 201, "{}", in_box.body());
    let on_host = create("2", "onhost", None).await;
    assert_eq!(on_host.status_code, 201, "{}", on_host.body());
    let detail = async |res: &InjectResponse| {
        let item_id = res.json_as::<SessionProfileMutationResponse>().unwrap().item_id.unwrap();
        h.get(routes::item(id, &item_id)).await.json().unwrap()
    };
    let boxed = detail(&in_box).await;
    assert_eq!((&boxed["kind"], &boxed["mcp"]["runInBox"]), (&json!("mcp"), &json!(true)));
    let hosted = detail(&on_host).await;
    assert_eq!((&hosted["kind"], hosted["mcp"].get("runInBox")), (&json!("mcp"), None));
    let bad = create("3", "bad", Some(json!("yes"))).await;
    assert_eq!(bad.status_code, 400, "{}", bad.body());
}

/// never quotes a secret value in a refusal
#[rt::test]
async fn never_quotes_a_secret_in_a_refusal() {
    let h = Harness::new().await;
    let id = &h.profile("P").await.id;
    let mcp = json!({"name": "bad name!", "transport": "stdio", "command": "x", "env": [{"key": "K", "value": SECRET}]});
    let res = h.post(routes::items(id), json!({"revision": "1", "draft": {"kind": "mcp", "mcp": mcp}})).await;
    assert_eq!(res.status_code, 400);
    assert!(!res.body().contains(SECRET));
}

// session profile routes — imports, export, import

struct Quiet;
impl ProfileLogger for Quiet {
    fn info(&self, _message: &str) {}
    fn warn(&self, _message: &str) {}
}

/// A Global setup with one MCP server and instructions.
struct FakeGlobal;
fn unused<T>() -> Result<T> {
    Err(Error::new("not used"))
}
#[async_trait(?Send)]
impl SessionProfileGlobalConfig for FakeGlobal {
    async fn snapshot(&self, agent: SessionProfileAgentId) -> Result<AgentProfileSnapshot> {
        json::from_value(json!({
            "agent": agent,
            "installed": true,
            "revision": "r",
            "instructions": {"path": "", "exists": true, "bytes": 4, "lines": 1, "revision": "x", "warnings": []},
            "items": [{
                "id": "mcp:tok",
                "kind": "mcp",
                "name": "tok",
                "enabled": true,
                "toggleable": true,
                "editable": true,
                "deletable": true,
                "locked": false,
                "source": {"type": "user", "label": "User"},
                "revision": "r",
                "warnings": [],
            }],
            "fileErrors": [],
            "readAt": "t",
        }))
    }
    async fn read_item(&self, _agent: SessionProfileAgentId, _id: &str) -> Result<ProfileItemDetail> {
        unused()
    }
    async fn read_instructions(&self, _agent: SessionProfileAgentId) -> Result<ProfileInstructionsResponse> {
        let info = json!({"path": "", "exists": true, "bytes": 4, "lines": 1, "revision": "x", "warnings": []});
        json::from_value(json!({"text": "Hi.\n", "info": info}))
    }
    async fn export_item(&self, _agent: SessionProfileAgentId, _id: &str) -> Result<PortableItem> {
        let server = PortableMcpServer {
            name: "tok".into(),
            transport: McpTransport::Http,
            url: Some("https://x.example".into()),
            headers: Some([("Authorization".to_owned(), SECRET.to_owned())].into_iter().collect()),
            ..Default::default()
        };
        Ok(PortableItem::Mcp { server })
    }
    async fn plugin_source(&self, _agent: SessionProfileAgentId, _marketplace: &str, _plugin: &str) -> Result<PluginSourceLocation> {
        unused()
    }
}

/// The routes with imports wired, and their work dir.
async fn imports_harness() -> (Harness, String) {
    let root = temp_dir("orq-session-profile-import-routes-");
    let store = SessionProfileStore::new(SessionProfileStoreOptions { appdir: root.path().to_owned(), now: None, new_id: None });
    let work_dir = root.join("imports");
    let existing = Rc::new(|_| Box::pin(async { Ok(Default::default()) }) as _);
    let scanner = ProfileImportStore::new(ProfileImportStoreOptions::new(work_dir.clone(), existing, Rc::new(Quiet)));
    let options = SessionProfileImportsOptions::new(store.clone(), Rc::new(FakeGlobal), scanner, work_dir.clone());
    let imports = Some(SessionProfileImports::new(options));
    let service = SessionProfileService::new(SessionProfileServiceOptions { imports, ..SessionProfileServiceOptions::new(store) });
    service.init().await.unwrap();
    let app = Fastify::new(FastifyOptions::default());
    register_session_profile_routes(&app, SessionProfileRouteDeps { service, imports_dir: work_dir.clone(), workflow_references: None });
    app.ready().await.unwrap();
    (Harness { app, events: Rc::default(), _appdir: root }, work_dir)
}

fn octets(url: String, bytes: impl Into<Vec<u8>>) -> Inject {
    Inject::post(url).header("content-type", "application/octet-stream").payload(bytes.into())
}

/// imports from Global, streams uploads, exports a zip without secrets and imports it as a new profile
#[rt::test]
async fn imports_exports_and_imports_back() {
    let (h, work_dir) = imports_harness().await;
    let id = &h.profile("Routes").await.id;

    let listed = h.get(format!("{}?agent=claude", routes::import_global(id))).await;
    assert_eq!(listed.status_code, 200, "{}", listed.body());
    assert_eq!(listed.json().unwrap()["items"][0]["id"], "mcp:tok");

    let request = json!({"revision": "1", "agent": "claude", "itemIds": ["mcp:tok"], "instructions": "replace"});
    let imported = h.post(routes::import_global(id), request).await;
    assert_eq!(imported.status_code, 200, "{}", imported.body());
    assert!(!imported.body().contains(SECRET));
    let result: SessionProfileImportResponse = imported.json_as().unwrap();
    assert_eq!(result.item_ids.len(), 1);
    assert!(result.profile.has_instructions);

    let skill = b"---\nname: pack\ndescription: P\n---\n".to_vec();
    let zip = build_zip(&[ZipEntry { path: "pack/SKILL.md".into(), data: skill, mode: 0o644 }], None).unwrap();
    let scan = h.send(octets(format!("{}?name=pack.zip", routes::import_upload(id)), zip)).await;
    assert_eq!(scan.status_code, 200, "{}", scan.body());
    let left = fs::readdir(&work_dir).await.unwrap();
    assert!(!left.iter().any(|name| name.starts_with(".orq-upload-")), "the upload's temp file is gone: {left:?}");
    let ProfileImportScanResponse { import_id, candidates, .. } = scan.json_as().unwrap();
    let picks: Vec<String> = candidates.into_iter().map(|candidate| candidate.r#ref).collect();
    let taken = h.post(routes::import_scan(id, &import_id), json!({"revision": "2", "picks": picks})).await;
    assert_eq!(taken.status_code, 200, "{}", taken.body());

    let exported = h.get(routes::export_profile(id)).await;
    assert_eq!(exported.status_code, 200);
    assert_eq!(exported.header("content-type"), Some("application/zip"));
    let disposition = exported.header("content-disposition").unwrap();
    assert!(disposition.contains(r#"attachment; filename="routes.agent-profile.zip""#), "{disposition}");
    assert!(!buffer::to_latin1(&exported.raw_payload).contains(SECRET));

    let created = h.send(octets(format!("{}?name=routes.agent-profile.zip", routes::IMPORT_PROFILE), exported.raw_payload.to_vec())).await;
    assert_eq!(created.status_code, 201, "{}", created.body());
    let answer: ImportSessionProfileResponse = created.json_as().unwrap();
    assert_eq!(answer.profile.name, "Routes copy");
    let created = created.json().unwrap();
    let mut names: Vec<&str> = created["profile"]["items"].as_array().unwrap().iter().map(|item| item["name"].as_str().unwrap()).collect();
    rt::sort::sort(&mut names);
    assert_eq!(names, ["pack", "tok"]);
    assert!(answer.notes.join(" ").contains("\"tok\""));
}

/// refuses an upload before reading it, and answers 503 when imports are not wired
#[rt::test]
async fn refuses_an_upload_before_reading_it() {
    let (h, _) = imports_harness().await;
    let plugin = json!({"revision": "1", "agent": "claude", "source": {"type": "global", "itemId": "x"}, "onConflict": "keep-both"});
    let cases = vec![
        (
            "json body",
            Inject::post(format!("{}?name=a.zip", routes::import_upload("nope"))).payload(json!({"a": 1})),
            415,
            "INVALID_REQUEST",
        ),
        ("unknown profile", octets(format!("{}?name=a.zip", routes::import_upload("nope")), "x"), 404, "PROFILE_NOT_FOUND"),
        ("path as name", octets(format!("{}?name=../a.zip", routes::IMPORT_PROFILE), "x"), 400, "INVALID_REQUEST"),
        ("not a zip", octets(format!("{}?name=a.zip", routes::IMPORT_PROFILE), "x"), 400, "IMPORT_FAILED"),
        ("keep-both plugin", Inject::post(routes::plugins("p")).payload(plugin), 400, "INVALID_REQUEST"),
    ];
    refusals(&h, cases).await;
    let bare = Harness::new().await;
    let res = bare.get(routes::export_profile("p")).await;
    assert_eq!(res.status_code, 503);
    assert_eq!(refusal(&res).0, "IMPORTS_UNAVAILABLE");
}
