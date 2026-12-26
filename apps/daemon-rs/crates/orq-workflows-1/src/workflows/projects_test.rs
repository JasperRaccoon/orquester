//! The `projects` cases of apps/daemon/src/workflows/services.test.ts.
use super::*;
use orq_contracts_1::mcp::daemon_api_contract::{
    DaemonEventListener, DaemonOutcome, DaemonRefusal, HtmlPreview, HtmlPreviewRequest, HtmlRenderPublishRequest, UploadAttachmentMeta,
    UploadAttachmentResponse,
};
use orq_api_5::api_pkg::HtmlRenderReference;
use rt::events::Subscription;
use rt::stream::Readable;
use std::cell::RefCell;

type Handler = fn(DaemonMethod, &str) -> (i64, Value);

struct FakeApi {
    handler: Handler,
    calls: RefCell<Vec<(DaemonMethod, String, Option<Value>)>>,
}

#[async_trait(?Send)]
impl DaemonApi for FakeApi {
    async fn request(&self, method: DaemonMethod, path: &str, opts: DaemonRequestOptions) -> Result<DaemonResponse> {
        self.calls.borrow_mut().push((method, path.into(), opts.body));
        let (status, body) = (self.handler)(method, path);
        Ok(DaemonResponse { status, body })
    }
    async fn upload_attachment(&self, _session_id: &str, _meta: UploadAttachmentMeta, _bytes: Readable) -> Result<UploadAttachmentResponse> {
        Err(Error::new("no uploads in tests"))
    }
    fn subscribe(&self, _listener: DaemonEventListener) -> Subscription {
        Subscription::new(|| ())
    }
    async fn publish_html_render(&self, _request: HtmlRenderPublishRequest) -> Result<DaemonOutcome<HtmlRenderReference>> {
        Ok(Err(DaemonRefusal::new("UNAVAILABLE", "no pages in tests")))
    }
    async fn preview_html_render(&self, _request: HtmlPreviewRequest) -> Result<DaemonOutcome<HtmlPreview>> {
        Ok(Err(DaemonRefusal::new("UNAVAILABLE", "no pages in tests")))
    }
    fn fs_root(&self) -> String {
        "/w".into()
    }
    fn workspaces_dir(&self) -> String {
        "/w".into()
    }
}

struct FakeGit(GitStatusResponse);
#[async_trait(?Send)]
impl GitStatusReader for FakeGit {
    async fn status(&self, _cwd: &str) -> Result<GitStatusResponse> {
        Ok(self.0.clone())
    }
}
#[async_trait(?Send)]
impl ProjectGit for FakeGit {
    async fn current_branch(&self, _cwd: &str) -> Result<Option<String>> {
        Ok(Some("feature/x".into()))
    }
}

fn status(files: Value) -> GitStatusResponse {
    let status = json!({
        "isRepo": true, "branch": "main", "detached": false, "upstream": null, "ahead": 0, "behind": 0, "lastFetched": null, "files": files
    });
    rt::json::from_value(status).unwrap()
}

fn ops(api: Option<Rc<FakeApi>>, files: Value, root: &str) -> Rc<dyn ProjectOps> {
    let (workspaces_dir, fs_root) = (root.to_owned(), root.to_owned());
    create_project_ops(ProjectOpsDeps {
        api: Rc::new(move || api.clone().map(|api| api as Rc<dyn DaemonApi>)),
        git: Rc::new(FakeGit(status(files))),
        workspaces_dir: Rc::new(move || workspaces_dir.clone()),
        fs_root: Rc::new(move || fs_root.clone()),
    })
}

fn fake_api(handler: Handler) -> Rc<FakeApi> {
    Rc::new(FakeApi { handler, calls: RefCell::default() })
}

fn temp(name: &str, source: TempProjectSource) -> CreateTempProject {
    CreateTempProject { workspace: "ws".into(), name: name.into(), source }
}

/// resolveExisting accepts exactly <workspacesDir>/<ws>/<project>
#[rt::test]
async fn resolve_existing_accepts_exactly_a_project() {
    let dir = rt::testing::temp_dir("orq-wf-projects-");
    let root = rt::fs::realpath(dir.path()).await.unwrap();
    std::fs::create_dir_all(dir.join("ws/app/deep")).unwrap();
    let ops = ops(None, json!([]), &root);
    let app = ProjectContext { path: format!("{root}/ws/app"), name: "app".into(), workspace: "ws".into(), temp: false };
    assert_eq!(ops.resolve_existing(&app.path).await.unwrap(), Some(app.clone()));
    assert_eq!(ops.resolve_existing("ws/app").await.unwrap(), Some(app));
    for path in [format!("{root}/ws/app/deep"), format!("{root}/ws"), format!("{root}/ws/missing"), "/etc".into()] {
        assert_eq!(ops.resolve_existing(&path).await.unwrap(), None, "{path}");
    }
}

/// createTemp and deleteProject go through the daemon's routes
#[rt::test]
async fn create_temp_and_delete_go_through_the_routes() {
    let api = fake_api(|method, path| match path {
        _ if method == DaemonMethod::Post => (200, json!({ "name": "wf-x-1", "workspace": "ws", "path": "/w/ws/wf-x-1" })),
        _ if path.ends_with("/gone") => (404, Value::Null),
        _ if path.ends_with("/locked") => (409, json!({ "code": "BUSY", "message": "in use" })),
        _ => (204, Value::Null),
    });
    let ops = ops(Some(api.clone()), json!([]), "/w");
    let clone = TempProjectSource::Clone { url: "git@h:o/r.git".into(), r#ref: Some("v1".into()) };
    let created = ops.create_temp(temp("wf-x-1", clone)).await.unwrap();
    assert_eq!(created, ProjectContext { path: "/w/ws/wf-x-1".into(), name: "wf-x-1".into(), workspace: "ws".into(), temp: true });
    ops.create_temp(temp("wf-x-2", TempProjectSource::Empty)).await.unwrap();
    ops.delete_project("/w/ws/wf-x-1").await.unwrap();
    ops.delete_project("/w/ws/gone").await.unwrap();
    assert_eq!(ops.delete_project("/w/ws/locked").await.unwrap_err().message(), "BUSY: in use");
    assert_eq!(ops.delete_project("/elsewhere/p").await.unwrap_err().message(), "\"/elsewhere/p\" is not a project.");
    let create = "/api/workspaces/ws/projects";
    assert_eq!(
        api.calls.borrow()[..3],
        [
            (
                DaemonMethod::Post,
                create.into(),
                Some(json!({ "source": "clone", "name": "wf-x-1", "url": "git@h:o/r.git", "ref": "v1", "unattended": true }))
            ),
            (DaemonMethod::Post, create.into(), Some(json!({ "source": "empty", "name": "wf-x-2" }))),
            (DaemonMethod::Delete, "/api/workspaces/ws/projects/wf-x-1".into(), None),
        ]
    );
}

/// a refused create names the daemon's code
#[rt::test]
async fn a_refused_create_names_the_daemons_code() {
    let refusing = fake_api(|_, _| (400, json!({ "code": "NO_GIT_ACCOUNT", "message": "This workspace has no linked git account." })));
    let pathless = fake_api(|_, _| (200, json!({ "name": "n" })));
    for (api, message) in [
        (Some(refusing), "NO_GIT_ACCOUNT: This workspace has no linked git account."),
        (Some(pathless), "The daemon did not say where the project was created."),
        (None, "The daemon API is not attached yet."),
    ] {
        let error = ops(api, json!([]), "/w").create_temp(temp("n", TempProjectSource::Empty)).await.unwrap_err();
        assert_eq!(error.message(), message);
    }
}

/// gitStatusShort renders porcelain-style lines within the byte cap
#[rt::test]
async fn git_status_short_renders_porcelain_lines_within_the_cap() {
    let files = json!([
        { "path": "a.ts", "status": "modified", "staged": true, "unstaged": false },
        { "path": "b.ts", "status": "modified", "staged": false, "unstaged": true },
        { "path": "c.ts", "status": "untracked", "staged": false, "unstaged": true },
        { "path": "d.ts", "status": "renamed", "staged": true, "unstaged": false, "oldPath": "old.ts" }
    ]);
    let short = async |files: Value| ops(None, files, "/w").git_status_short("/w/ws/app", 1024).await.unwrap();
    assert_eq!(short(files).await, "M  a.ts\n M b.ts\n?? c.ts\nR  old.ts -> d.ts");
    let many = (0..500).map(|i| json!({ "path": format!("file-{i}.ts"), "status": "modified", "staged": false, "unstaged": true })).collect();
    let text = short(many).await;
    assert!(text.len() <= 1024);
    let shown = text.lines().count() - 1;
    assert!(text.ends_with(&format!("\n… ({} more)", 500 - shown)), "{text}");
    assert_eq!(short(json!([])).await, "(no changes)");
}
