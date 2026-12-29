//! Port of apps/daemon/src/agent-profile/routes.test.ts
use super::*;
use crate::agent_profile::service::{AgentInstallInfo, AgentProfileServiceOptions};
use fastify::{FastifyOptions, Inject, InjectPayload, InjectResponse};
use indexmap::IndexMap;
use orq_agent_profile_1::agent_profile::convert::ProfileConverter;
use orq_agent_profile_infra_1::agent_profile::testing::fake_item;
use orq_api_5::api_pkg::{AgentProfileAgentId::Claude, HookView, agent_profile_routes as routes};
use rt::testing::{TempDir, temp_dir};
use serde_json::json;
use std::cell::RefCell;

/// The recorded service: each call is `[method, ...args]`.
#[derive(Default)]
struct Service {
    calls: RefCell<Vec<Value>>,
    /// The next service call fails with this.
    failure: RefCell<Option<rt::Error>>,
    scan_upload_error: Option<AgentProfileError>,
    /// What `scan_upload` saw in its file while it ran: `(path, bytes)`.
    uploaded: RefCell<Vec<(String, String)>>,
}
impl Service {
    fn record<T>(&self, call: Value, result: T) -> rt::Result<T> {
        self.calls.borrow_mut().push(call);
        self.failure.take().map_or(Ok(result), Err)
    }
    fn call(&self, method: &str) -> Option<Value> {
        self.calls.borrow().iter().find(|call| call[0] == method).cloned()
    }
}

fn snapshot_response() -> AgentProfileSnapshot {
    let instructions = orq_api_5::api_pkg::ProfileInstructionsInfo { path: "/p".into(), ..Default::default() };
    let read_at = "2026-09-28T12:00:00.000Z".into();
    AgentProfileSnapshot { agent: Claude, installed: true, revision: "rev".into(), instructions, read_at, ..Default::default() }
}

fn mutation() -> ProfileMutationResponse {
    ProfileMutationResponse { snapshot: snapshot_response(), item_ids: vec!["x".into()], notes: Vec::new() }
}

fn scan(import_id: &str) -> ProfileImportScanResponse {
    ProfileImportScanResponse { import_id: import_id.into(), ..Default::default() }
}

#[async_trait(?Send)]
impl AgentProfileRouteService for Service {
    async fn overview(&self) -> rt::Result<AgentProfileOverviewResponse> {
        self.record(json!(["overview"]), AgentProfileOverviewResponse::default())
    }
    async fn snapshot(&self, agent: AgentProfileAgentId) -> rt::Result<AgentProfileSnapshot> {
        self.record(json!(["snapshot", agent]), snapshot_response())
    }
    async fn read_item(&self, agent: AgentProfileAgentId, id: &str) -> rt::Result<ProfileItemDetail> {
        let hook = HookView { event: "Stop".into(), command: "t".into(), ..Default::default() };
        self.record(json!(["readItem", agent, id]), ProfileItemDetail::Hook { item: fake_item(ProfileItemKind::Hook, "h"), hook })
    }
    async fn create(&self, agent: AgentProfileAgentId, draft: ProfileItemDraft, on_conflict: ProfileConflictPolicy) -> rt::Result<ProfileMutationResponse> {
        self.record(json!(["create", agent, draft, on_conflict]), mutation())
    }
    async fn create_from_import(
        &self,
        agent: AgentProfileAgentId,
        import_id: &str,
        picks: &[String],
        on_conflict: ProfileConflictPolicy,
    ) -> rt::Result<ProfileMutationResponse> {
        self.record(json!(["createFromImport", agent, import_id, picks, on_conflict]), mutation())
    }
    async fn update(&self, agent: AgentProfileAgentId, id: &str, revision: &str, draft: ProfileItemDraft) -> rt::Result<ProfileMutationResponse> {
        self.record(json!(["update", agent, id, revision, draft]), mutation())
    }
    async fn set_enabled(&self, agent: AgentProfileAgentId, id: &str, revision: &str, enabled: bool) -> rt::Result<ProfileMutationResponse> {
        self.record(json!(["setEnabled", agent, id, revision, enabled]), mutation())
    }
    async fn remove(&self, agent: AgentProfileAgentId, id: &str, revision: &str) -> rt::Result<ProfileMutationResponse> {
        self.record(json!(["remove", agent, id, revision]), mutation())
    }
    async fn trust(&self, agent: AgentProfileAgentId, id: &str, revision: &str) -> rt::Result<ProfileMutationResponse> {
        self.record(json!(["trust", agent, id, revision]), mutation())
    }
    async fn copy(
        &self,
        from_agent: AgentProfileAgentId,
        id: &str,
        to_agent: AgentProfileAgentId,
        on_conflict: ProfileConflictPolicy,
    ) -> rt::Result<ProfileMutationResponse> {
        self.record(json!(["copy", from_agent, id, to_agent, on_conflict]), mutation())
    }
    async fn read_instructions(&self, agent: AgentProfileAgentId) -> rt::Result<ProfileInstructionsResponse> {
        let response = ProfileInstructionsResponse { text: "hi".into(), info: snapshot_response().instructions };
        self.record(json!(["readInstructions", agent]), response)
    }
    async fn write_instructions(&self, agent: AgentProfileAgentId, text: &str, revision: &str) -> rt::Result<ProfileMutationResponse> {
        self.record(json!(["writeInstructions", agent, text, revision]), mutation())
    }
    async fn migrate_legacy_instructions(&self, agent: AgentProfileAgentId, revision: &str) -> rt::Result<ProfileMutationResponse> {
        self.record(json!(["migrateLegacyInstructions", agent, revision]), mutation())
    }
    async fn scan_git(&self, agent: AgentProfileAgentId, url: &str) -> rt::Result<ProfileImportScanResponse> {
        self.record(json!(["scanGit", agent, url]), scan("g"))
    }
    async fn scan_upload(&self, agent: AgentProfileAgentId, name: &str, file_path: &str) -> rt::Result<ProfileImportScanResponse> {
        self.record(json!(["scanUpload", agent, name, file_path]), ())?;
        let bytes = rt::fs::read_file_to_string(file_path).await?;
        self.uploaded.borrow_mut().push((file_path.to_owned(), bytes));
        self.scan_upload_error.clone().map_or_else(|| Ok(scan("u")), |error| Err(error.into()))
    }
    fn assert_can_scan_upload(&self, agent: AgentProfileAgentId) -> rt::Result<()> {
        self.record(json!(["assertCanScanUpload", agent]), ())
    }
    async fn list_marketplace_plugins(&self, agent: AgentProfileAgentId, marketplace: &str) -> rt::Result<Vec<MarketplacePluginEntry>> {
        let plugins = vec![MarketplacePluginEntry { name: "p".into(), installed: true, ..Default::default() }];
        self.record(json!(["listMarketplacePlugins", agent, marketplace]), plugins)
    }
}

struct Harness {
    app: Fastify,
    service: Rc<Service>,
    imports_dir: String,
    /// The imports dir's entries as each response was being sent (an `on_send` hook): a temp file must be gone BEFORE the answer.
    imports_at_send: Rc<RefCell<Vec<Vec<String>>>>,
    _root: TempDir,
}
impl Harness {
    async fn new(scan_upload_error: Option<AgentProfileError>) -> Self {
        let root = temp_dir("orq-profile-routes-");
        let imports_dir = root.join("tmp/agent-profile-imports");
        let service = Rc::new(Service { scan_upload_error, ..Default::default() });
        let app = Fastify::new(FastifyOptions::default());
        let imports_at_send = Rc::new(RefCell::new(Vec::new()));
        let (seen, dir) = (imports_at_send.clone(), imports_dir.clone());
        app.on_send(move |_, _, _| {
            let (seen, dir) = (seen.clone(), dir.clone());
            async move {
                let entries = rt::fs::readdir(&dir).await.unwrap_or_default();
                seen.borrow_mut().push(entries);
                Ok(())
            }
        });
        let installed = Rc::new(|_| AgentInstallInfo { installed: true, version: None });
        let converter: ProfileConverter = Rc::new(|_, _, _| unreachable!("nothing is converted"));
        let previews = AgentProfileService::new(AgentProfileServiceOptions::new(IndexMap::new(), installed, converter));
        let deps = AgentProfileRouteDeps { service: service.clone(), previews, imports_dir: imports_dir.clone() };
        register_agent_profile_routes(&app, deps);
        app.ready().await.unwrap();
        Self { app, service, imports_dir, imports_at_send, _root: root }
    }
    async fn send(&self, request: Inject) -> InjectResponse {
        self.app.inject(request).await.unwrap()
    }
    fn fail_with(&self, error: impl Into<rt::Error>) {
        self.service.failure.replace(Some(error.into()));
    }
    fn calls(&self) -> Vec<Value> {
        self.service.calls.borrow().clone()
    }
    async fn close(self) {
        self.app.close().await.unwrap();
    }
}

fn error_of(response: &InjectResponse) -> AgentProfileErrorDetail {
    let body = response.json_as::<AgentProfileErrorBody>();
    body.unwrap_or_else(|_| panic!("expected an error body, got {}", response.body())).error
}

fn expect_error(response: &InjectResponse, status: i64, code: AgentProfileErrorCode) -> String {
    assert_eq!(response.status_code, status, "{}", response.body());
    let error = error_of(response);
    assert_eq!(error.code, code, "{}", error.message);
    error.message
}

/// HTTP item routes decode nested command IDs as a single identifier
#[rt::test]
async fn item_ids_decode_as_one_identifier() {
    let h = Harness::new(None).await;
    let response = h.send(Inject::get("/api/agent-profile/claude/items/command%3Agit%2Fpr")).await;
    assert_eq!(response.status_code, 200, "{}", response.body());
    assert_eq!(h.service.call("readItem"), Some(json!(["readItem", "claude", "command:git/pr"])));
    h.close().await;
}

/// HTTP instruction writes preserve an empty initial revision and multiline text
#[rt::test]
async fn instruction_writes_keep_text_and_an_empty_revision() {
    let h = Harness::new(None).await;
    let text = "# Instructions\nKeep this line.\n";
    let request = Inject::put("/api/agent-profile/grok/instructions").payload(json!({ "text": text, "revision": "" }));
    let response = h.send(request).await;
    assert_eq!(response.status_code, 200, "{}", response.body());
    assert_eq!(h.service.call("writeInstructions"), Some(json!(["writeInstructions", "grok", text, ""])));
    h.close().await;
}

/// validation: precise 400s, and nothing reaches the service
#[rt::test]
async fn validation_refuses_before_the_service() {
    let h = Harness::new(None).await;
    let drafts = [
        json!([]),
        json!({}),
        json!({ "draft": { "kind": "skill" }, "import": { "importId": "i", "picks": ["a"] } }),
        json!({ "draft": { "kind": "agent" } }),
        json!({ "draft": { "kind": "mcp", "mcp": { "name": "x", "transport": "stdio", "command": "c" } }, "onConflict": "merge" }),
        json!({ "draft": { "kind": "mcp", "mcp": { "name": "x", "transport": "ws" } } }),
        json!({ "draft": { "kind": "mcp", "mcp": { "name": "x", "transport": "stdio" } } }),
        json!({ "draft": { "kind": "mcp", "mcp": { "name": "x", "transport": "http", "url": "https://x", "env": [] } } }),
        json!({ "draft": { "kind": "mcp", "mcp": { "name": "x", "transport": "stdio", "command": "c", "url": "https://x" } } }),
        json!({ "draft": { "kind": "mcp", "mcp": { "name": "x", "transport": "stdio", "command": "c", "env": [{ "key": "A" }] } } }),
        json!({ "draft": { "kind": "mcp", "mcp": { "name": "x", "transport": "stdio", "command": "c", "env": [{ "key": "A", "keep": false }] } } }),
        json!({ "draft": { "kind": "mcp", "mcp": {
            "name": "x", "transport": "stdio", "command": "c", "env": [{ "key": "A", "value": "v" }, { "key": "A", "keep": true }]
        } } }),
        json!({ "draft": { "kind": "hook", "hook": { "event": "Stop", "command": "x", "timeoutSec": -1 } } }),
        json!({ "draft": { "kind": "skill", "document": { "name": "a", "frontmatter": [], "body": "" } } }),
        json!({ "draft": { "kind": "skill", "document": { "name": "a\nb", "body": "" } } }),
        json!({ "draft": { "kind": "plugin", "plugin": { "plugin": "p", "marketplace": "m", "spec": "s" } } }),
        json!({ "draft": { "kind": "marketplace", "marketplace": { "source": { "type": "github", "repo": "not a repo" } } } }),
        json!({ "import": { "importId": "i", "picks": [] } }),
    ];
    let mut bad: Vec<Inject> = drafts.into_iter().map(|payload| Inject::post(routes::items(Claude)).payload(payload)).collect();
    let mcp = json!({ "draft": { "kind": "mcp", "mcp": { "name": "x", "transport": "stdio", "command": "c" } } });
    bad.extend([
        Inject::put(routes::item(Claude, "mcp:x")).payload(mcp),
        Inject::delete(routes::item(Claude, "mcp:x")),
        Inject::post(routes::item_enabled(Claude, "mcp:x")).payload(json!({ "revision": "r", "enabled": "no" })),
        Inject::post(routes::item_trust(AgentProfileAgentId::Codex, "hook:x")).payload(json!({ "revision": 3 })),
        Inject::post(routes::item_copy(Claude, "skill:x")).payload(json!({ "toAgent": "gemini" })),
        Inject::put(routes::instructions(Claude)).payload(json!({ "text": "x" })),
        Inject::post(routes::import_git(Claude)).payload(json!({ "url": "  " })),
    ]);
    assert_eq!(bad.len(), 25);
    for request in bad {
        expect_error(&h.send(request).await, 400, AgentProfileErrorCode::InvalidRequest);
    }
    assert_eq!(h.calls(), Vec::<Value>::new());
    h.close().await;
}

/// validation: an unknown agent in the path is 404 UNKNOWN_AGENT
#[rt::test]
async fn an_unknown_agent_is_404() {
    let h = Harness::new(None).await;
    for url in ["/api/agent-profile/gemini", "/api/agent-profile/gemini/items", "/api/agent-profile/gemini/instructions"] {
        let method = if url.ends_with("/items") { "POST" } else { "GET" };
        expect_error(&h.send(Inject::new(method, url).payload(json!({}))).await, 404, AgentProfileErrorCode::UnknownAgent);
    }
    assert_eq!(h.calls(), Vec::<Value>::new());
    h.close().await;
}

/// validation: no refusal quotes a secret value, a git URL or an unparsable body
#[rt::test]
async fn no_refusal_quotes_a_secret() {
    let h = Harness::new(None).await;
    let secret = "sk-live-TOPSECRET";
    let env = |entry: Value| {
        let mcp = json!({ "name": "x", "transport": "stdio", "command": "c", "env": [entry] });
        Inject::post(routes::items(Claude)).payload(json!({ "draft": { "kind": "mcp", "mcp": mcp } }))
    };
    let unparsable = format!(r#"{{"draft": {{"kind": "mcp", "mcp": {{"env": [{{"key": "T", "value": {secret}}}]}}}}}}"#);
    let long_url = format!("https://user:{secret}@example.com/{}", "x".repeat(5000));
    for request in [
        env(json!({ "key": "T", "value": secret, "keep": true })),
        env(json!({ "key": "T", "value": 42 })),
        Inject::post(routes::import_git(Claude)).payload(json!({ "url": long_url })),
        Inject::post(routes::items(Claude)).header("content-type", "application/json").payload(unparsable),
    ] {
        let response = h.send(request).await;
        expect_error(&response, 400, AgentProfileErrorCode::InvalidRequest);
        assert!(!response.body().contains(secret), "{}", response.body());
    }
    assert_eq!(h.calls(), Vec::<Value>::new());
    h.close().await;
}

/// a JSON body over the route limit is 413 in the module's error shape
#[rt::test]
async fn a_body_over_the_limit_is_413() {
    let h = Harness::new(None).await;
    let body = json!({ "text": "x".repeat(4 * 1024 * 1024 + 10), "revision": "" });
    let response = h.send(Inject::put(routes::instructions(Claude)).payload(body)).await;
    let message = expect_error(&response, 413, AgentProfileErrorCode::InvalidRequest);
    assert!(message.contains("larger than 4 MiB"), "{message}");
    let small = h.send(Inject::post(routes::import_git(Claude)).payload(json!({"url": "x".repeat(1024 * 1024)}))).await;
    let message = expect_error(&small, 413, AgentProfileErrorCode::InvalidRequest);
    assert!(message.contains("larger than 1 MiB"), "{message}");
    h.close().await;
}

/// an AgentProfileError answers its own status and code; anything else is a generic 500
#[rt::test]
async fn error_mapping() {
    use AgentProfileErrorCode as Code;
    let h = Harness::new(None).await;
    h.fail_with(profile_errors::conflict());
    let enable = Inject::post(routes::item_enabled(Claude, "mcp:x")).payload(json!({ "revision": "r", "enabled": true }));
    expect_error(&h.send(enable).await, 409, Code::ProfileConflict);
    h.fail_with(profile_errors::locked("agent-hook"));
    let remove = Inject::delete(format!("{}?revision=r", routes::item(Claude, "hook:x")));
    expect_error(&h.send(remove).await, 403, Code::ItemLocked);
    h.fail_with(profile_errors::cli_failed("claude plugin install", "exit 1"));
    expect_error(&h.send(Inject::get(routes::snapshot(Claude))).await, 502, Code::AgentCliFailed);
    h.fail_with(AgentProfileError::new(503, Code::AgentProfileError, "Imports are not available yet."));
    let git = Inject::post(routes::import_git(Claude)).payload(json!({ "url": "https://x" }));
    expect_error(&h.send(git).await, 503, Code::AgentProfileError);
    h.fail_with(rt::Error::new("ENOENT /home/daemon/.claude.json token=abc"));
    let message = expect_error(&h.send(Inject::get(routes::OVERVIEW)).await, 500, Code::AgentProfileError);
    assert!(!message.contains("token=abc"));
    h.close().await;
}

/// upload: the octet-stream body is streamed to a temp file under the imports dir, scanned, then removed
#[rt::test]
async fn an_upload_is_scanned_then_removed() {
    let h = Harness::new(None).await;
    let url = format!("{}?name=my-skill.zip", routes::import_upload(AgentProfileAgentId::Opencode));
    let request = Inject::post(url).header("content-type", "application/octet-stream").payload(b"PK fake zip bytes".to_vec());
    let response = h.send(request).await;
    assert_eq!(response.status_code, 200, "{}", response.body());
    assert_eq!(response.json().unwrap(), json!({ "importId": "u", "candidates": [], "notes": [] }));
    let (path, bytes) = h.service.uploaded.borrow()[0].clone();
    assert_eq!(bytes, "PK fake zip bytes");
    assert!(path.starts_with(&h.imports_dir), "streamed under agent_profile_imports_dir");
    assert!(rt::fs::readdir(&h.imports_dir).await.unwrap().is_empty(), "the temp file is gone after the scan");
    assert_eq!(*h.imports_at_send.borrow(), [Vec::<String>::new()], "and before the answer");
    h.close().await;
}

/// upload: the temp file is removed when the scan fails too
#[rt::test]
async fn an_upload_is_removed_when_its_scan_fails() {
    let h = Harness::new(Some(profile_errors::import_failed("The zip holds no SKILL.md."))).await;
    let text = "---\nname: x\n---\n";
    let url = format!("{}?name=x.md", routes::import_upload(Claude));
    let response = h.send(Inject::post(url).header("content-type", "application/octet-stream").payload(text)).await;
    expect_error(&response, 400, AgentProfileErrorCode::ImportFailed);
    assert_eq!(h.service.uploaded.borrow()[0].1, text, "the scan saw the whole body");
    // Deleted BEFORE the answer is sent, not after: a client acting on the answer must never find the temp file.
    assert_eq!(*h.imports_at_send.borrow(), [Vec::<String>::new()]);
    assert!(rt::fs::readdir(&h.imports_dir).await.unwrap().is_empty());
    h.close().await;
}

/// upload refusals before the body is read answer Connection: close and never reach the scan
#[rt::test]
async fn upload_refusals_before_the_body() {
    use AgentProfileErrorCode as Code;
    let h = Harness::new(None).await;
    let upload = |query: &str, content_type: &str, payload: &'static str| {
        let url = format!("{}{query}", routes::import_upload(Claude));
        Inject::post(url).header("content-type", content_type).payload(InjectPayload::from(payload))
    };
    let octet = "application/octet-stream";

    let missing_name = h.send(upload("", octet, "x")).await;
    expect_error(&missing_name, 400, Code::InvalidRequest);
    assert_eq!(missing_name.header("connection"), Some("close"));

    expect_error(&h.send(upload("?name=../x.zip", octet, "x")).await, 400, Code::InvalidRequest);
    expect_error(&h.send(upload("?name=a%2Fb.zip", octet, "x")).await, 400, Code::InvalidRequest);
    expect_error(&h.send(upload("?name=x.zip", "application/json", "{}")).await, 415, Code::InvalidRequest);

    h.fail_with(AgentProfileError::new(503, Code::AgentProfileError, "Imports are not available yet."));
    let unavailable = h.send(upload("?name=x.zip", octet, "x")).await;
    expect_error(&unavailable, 503, Code::AgentProfileError);
    assert_eq!(unavailable.header("connection"), Some("close"));

    let oversize = upload("?name=x.zip", octet, "tiny").header("content-length", (MAX_UPLOAD_BYTES + 1).to_string());
    let oversize = h.send(oversize).await;
    expect_error(&oversize, 413, Code::UploadTooLarge);
    assert_eq!(oversize.header("connection"), Some("close"));

    let unknown = Inject::post("/api/agent-profile/gemini/imports/upload?name=x.zip").header("content-type", octet).payload("x");
    expect_error(&h.send(unknown).await, 404, Code::UnknownAgent);

    assert_eq!(h.service.call("scanUpload"), None);
    assert!(h.service.uploaded.borrow().is_empty());
    h.close().await;
}

/// only the upload route accepts an octet-stream body
#[rt::test]
async fn only_the_upload_accepts_octet_stream() {
    let h = Harness::new(None).await;
    let request = Inject::post(routes::items(Claude)).header("content-type", "application/octet-stream").payload(b"bytes".to_vec());
    expect_error(&h.send(request).await, 415, AgentProfileErrorCode::InvalidRequest);
    assert_eq!(h.calls(), Vec::<Value>::new());
    h.close().await;
}
