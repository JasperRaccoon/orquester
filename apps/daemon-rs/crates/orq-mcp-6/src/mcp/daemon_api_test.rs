//! Port of apps/daemon/src/mcp/daemon-api.test.ts
use super::*;
use async_trait::async_trait;
use fastify::{Fastify, FastifyOptions};
use orq_agent_chat_2::agent_chat::host_client::HostUnavailableError;
use orq_api_5::api_pkg::{DesktopActionKind, DesktopActionResponse, DesktopActor};
use orq_contracts_1::mcp::daemon_api_contract::ListFilesEntryKind;
use orq_mcp_1::mcp::errors::ToolError;
use orq_mcp_2::mcp::attachments::{AttachmentInput, UploadInlineAttachmentsOptions, upload_inline_attachments};
use orq_mcp_3::mcp::fs_tools::FsDirectoryError;
use rt::abort::{AbortController, AbortSignal};
use rt::stream::ReadableOptions;
use rt::testing::temp_dir;
use rt::{Error, LocalBoxFuture, fs};
use serde_json::json;
use std::cell::{Cell, RefCell};

/// Runs the test `name` once more, alone in a process of its own: what reaches `console.error` and the open files are seen from outside
/// or without the other tests. `Some(stderr)` for the caller, `None` in that process.
fn alone(name: &str) -> Option<String> {
    const INNER: &str = "DAEMON_API_TEST_INNER";
    if std::env::var_os(INNER).is_some() {
        return None;
    }
    let name = format!("mcp::daemon_api::daemon_api_test::{name}");
    let run = std::process::Command::new(std::env::current_exe().unwrap()).args([&name, "--exact"]).env(INNER, "1").output().unwrap();
    let (stdout, stderr) = (String::from_utf8_lossy(&run.stdout), String::from_utf8_lossy(&run.stderr));
    assert!(run.status.success() && stdout.contains("1 passed"), "{stdout}\n{stderr}");
    Some(stderr.into_owned())
}

fn app() -> Fastify {
    Fastify::new(FastifyOptions::default())
}

fn options(app: &Fastify, root: &str) -> InjectDaemonApiOptions {
    InjectDaemonApiOptions::new(app, Rc::new(Broadcaster::new()), root, root)
}

/// The two roots at `/r`, nothing else.
fn plain(app: &Fastify) -> Rc<InjectDaemonApi> {
    InjectDaemonApi::new(options(app, "/r"))
}

type Upload = Rc<dyn Fn(Readable) -> LocalBoxFuture<'static, Result<UploadAttachmentResponse>>>;
type Page<T> = Rc<dyn Fn() -> Result<T>>;

/// An agent-chat service of the three operations; `upload` is told the body.
struct FakeChat {
    upload: Upload,
    publish: Page<HtmlRenderReference>,
    preview: Page<HtmlPreview>,
}
#[async_trait(?Send)]
impl ChatUploads for FakeChat {
    async fn upload_attachment(self: Rc<Self>, _session_id: &str, _query: UploadAttachmentQuery, body: Readable) -> Result<UploadAttachmentResponse> {
        (self.upload)(body).await
    }
    async fn publish_html_render(self: Rc<Self>, _input: PublishHtmlRenderInput) -> Result<HtmlRenderReference> {
        (self.publish)()
    }
    async fn preview_html_render(self: Rc<Self>, _input: HtmlPreviewRequest) -> Result<HtmlPreview> {
        (self.preview)()
    }
}

fn uploads<F: Future<Output = Result<UploadAttachmentResponse>> + 'static>(upload: impl Fn(Readable) -> F + 'static) -> Rc<dyn ChatUploads> {
    let unused = || Err(Error::new("not in this test"));
    Rc::new(FakeChat { upload: Rc::new(move |body| Box::pin(upload(body))), publish: Rc::new(unused), preview: Rc::new(move || Err(Error::new("not in this test"))) })
}

fn chat_api(agent_chat: Option<Rc<dyn ChatUploads>>) -> Rc<InjectDaemonApi> {
    InjectDaemonApi::new(InjectDaemonApiOptions { agent_chat, ..options(&app(), "/r") })
}

/// Every upload fails with `error`.
fn failing(error: Error) -> Rc<InjectDaemonApi> {
    chat_api(Some(uploads(move |_| {
        let error = error.clone();
        async move { Err(error) }
    })))
}

async fn upload(api: &InjectDaemonApi, name: &str, body: &Readable) -> UploadAttachmentResponse {
    api.upload_attachment("s1", UploadAttachmentMeta { name: name.into(), r#type: None }, body.clone()).await.unwrap()
}

fn abc() -> Readable {
    Readable::from_chunks(["abc"])
}
fn empty() -> Readable {
    Readable::from_chunks(Vec::<&str>::new())
}

fn answer(status: i64, code: &str, message: &str) -> UploadAttachmentResponse {
    UploadAttachmentResponse { status, value: json!({ "code": code, "message": message }) }
}
fn upload_failed() -> UploadAttachmentResponse {
    answer(503, "HOST_UNAVAILABLE", "The attachment upload failed.")
}
fn too_large() -> UploadAttachmentResponse {
    answer(413, "UPLOAD_TOO_LARGE", &UploadTooLargeError::new().message())
}

fn ok(body: Value) -> DaemonResponse {
    DaemonResponse { status: 200, body }
}
fn query(pairs: &[(&str, &str)]) -> DaemonRequestOptions {
    DaemonRequestOptions { query: Some(pairs.iter().map(|(name, value)| (name.to_string(), value.to_string())).collect()), ..Default::default() }
}
async fn get(api: &InjectDaemonApi, path: &str, opts: DaemonRequestOptions) -> DaemonResponse {
    api.request(DaemonMethod::Get, path, opts).await.unwrap()
}

/// request runs the app's own route with the caller's bearer and parses JSON
#[rt::test]
async fn request_runs_the_apps_own_route_with_the_callers_bearer() {
    let app = app();
    app.get("/api/echo", |req, _| async move { Ok(json!({ "auth": req.header("authorization"), "q": req.query_str("a") })) });
    app.post("/api/echo", |req, reply| async move { reply.code(201).send(json!({ "got": req.body_value() })) });
    let api = InjectDaemonApi::new(InjectDaemonApiOptions { authorization: Some("Bearer abc".into()), ..options(&app, "/r") });
    assert_eq!(get(&api, "/api/echo", query(&[("a", "1")])).await, ok(json!({ "auth": "Bearer abc", "q": "1" })));
    let posted = api.request(DaemonMethod::Post, "/api/echo", DaemonRequestOptions { body: Some(json!({ "x": 1 })), ..Default::default() }).await.unwrap();
    assert_eq!(posted, DaemonResponse { status: 201, body: json!({ "got": { "x": 1 } }) });
    app.close().await.unwrap();
}

/// request returns a non-JSON body as text and a 404 for unknown routes
#[rt::test]
async fn request_returns_a_non_json_body_as_text() {
    let app = app();
    app.get("/txt", |_, reply| async move { reply.type_("text/plain").send("plain") });
    let api = plain(&app);
    assert_eq!(get(&api, "/txt", Default::default()).await, ok(json!("plain")));
    assert_eq!(get(&api, "/nope", Default::default()).await.status, 404);
    app.close().await.unwrap();
}

/// subscribe receives every published EventMessage and unsubscribes cleanly
#[rt::test]
async fn subscribe_receives_every_event_and_unsubscribes() {
    let broadcaster = Rc::new(Broadcaster::new());
    let api = InjectDaemonApi::new(InjectDaemonApiOptions { broadcaster: broadcaster.clone(), ..options(&app(), "/r") });
    let seen = Rc::new(RefCell::new(Vec::new()));
    let told = seen.clone();
    let subscription = api.subscribe(Rc::new(move |event| {
        told.borrow_mut().push(event.r#type.clone());
        Ok(())
    }));
    broadcaster.publish("sessions", "session.updated", json!({ "id": "s1" }));
    subscription.off();
    broadcaster.publish("sessions", "session.updated", json!({ "id": "s2" }));
    assert_eq!(*seen.borrow(), ["session.updated"]);
}

/// a thrown upload is HOST_UNAVAILABLE, as a thrown daemon call is: the cause is logged, never returned, and the stream is released
#[rt::test]
async fn a_thrown_upload_is_host_unavailable_and_the_stream_is_released() {
    // The host socket gone before a byte is read.
    let gone = failing(Error::new("connect ENOENT /var/lib/orquester/daemon/agent-host.sock"));
    let unread = abc();
    assert_eq!(upload(&gone, "a.txt", &unread).await, upload_failed());
    assert!(unread.destroyed());
    // A source stream destroyed mid-upload fails the service's read the same way.
    let drains = chat_api(Some(uploads(|body| async move {
        body.collect_bytes().await?;
        Ok(UploadAttachmentResponse { status: 200, value: Value::Null })
    })));
    let broken = Readable::new(ReadableOptions::new().read(|stream, _| stream.destroy_with(Error::new("EIO: i/o error, read /home/x/secret.log"))));
    assert_eq!(upload(&drains, "b.log", &broken).await, upload_failed());

    // Past the daemon's cap the route answers 413 UPLOAD_TOO_LARGE, and so does the seam.
    assert_eq!(upload(&failing(UploadTooLargeError::new().into()), "c.bin", &empty()).await, too_large());

    // At the tool level that is a HOST_UNAVAILABLE naming the file, never an INTERNAL.
    let inputs = [AttachmentInput::Inline { name: "a.txt".into(), base64: "YQ==".into(), mime_type: None }];
    let error = upload_inline_attachments(&*gone, "s1", &inputs, UploadInlineAttachmentsOptions::default()).await.unwrap_err();
    assert_eq!(*error.downcast_ref::<ToolError>().unwrap(), ToolError::new("HOST_UNAVAILABLE", "attachments[0]: The attachment upload failed."));
}

/// a cap refusal wrapped as another error's cause is still 413 UPLOAD_TOO_LARGE, with the refusal's own message
#[rt::test]
async fn a_wrapped_cap_refusal_is_still_upload_too_large() {
    // How the host client reports a body that failed (host_client.rs `fail`), and an ES2022 wrapper: the message is the wrapper's.
    let too_large_error = || Error::from(UploadTooLargeError::new());
    let wrapped: [Error; 2] =
        [HostUnavailableError::with_cause("socket hang up", too_large_error()).into(), Error::new("the upload stream failed").with_cause(too_large_error())];
    for error in wrapped {
        let message = error.message().to_owned();
        let body = abc();
        assert_eq!(upload(&failing(error), "big.bin", &body).await, too_large(), "{message}");
        assert!(body.destroyed(), "{message}: the stream is released");
    }

    // Any other cause is still the host's failure.
    let eio = failing(HostUnavailableError::with_cause("EIO", Error::new("EIO: i/o error, read")).into());
    assert_eq!(upload(&eio, "b.log", &empty()).await, upload_failed());
}

/// request appends opts.query to a path that already carries a query string
#[rt::test]
async fn request_appends_the_query_to_one_the_path_carries() {
    let app = app();
    app.get("/api/echo", |req, _| async move {
        let text = |name: &str| req.query_str(name).map(Value::from);
        let q: serde_json::Map<String, Value> = ["a", "b", "c"].iter().filter_map(|name| Some((name.to_string(), text(name)?))).collect();
        Ok(json!({ "q": q }))
    });
    let api = plain(&app);
    assert_eq!(get(&api, "/api/echo?a=1", query(&[("b", "2 3"), ("c", "&")])).await, ok(json!({ "q": { "a": "1", "b": "2 3", "c": "&" } })));
    assert_eq!(get(&api, "/api/echo?a=1", Default::default()).await, ok(json!({ "q": { "a": "1" } })));
    app.close().await.unwrap();
}

/// the 503 upload answer (no agent chat service) releases the stream it will never read
#[rt::test]
async fn the_503_upload_answer_releases_the_stream() {
    let body = abc();
    assert_eq!(upload(&chat_api(None), "a.txt", &body).await.status, 503);
    assert!(body.destroyed());
}

/// a path attachment the seam refuses, or that fails mid-read, leaves no file open
#[rt::test]
async fn a_failed_path_attachment_leaves_no_file_open() {
    if !fs::sync::exists("/proc/self/fd") || alone("a_failed_path_attachment_leaves_no_file_open").is_some() {
        return;
    }
    let root = temp_dir("mcp-api-");
    root.write("big.log", vec![0; 1024 * 1024]);
    root.write("small.txt", "hi");
    let open_fds = || fs::sync::readdir("/proc/self/fd").unwrap().len();
    // Reads one chunk of a stream that has many more, then fails: the source is left mid-read.
    let hangs_up = uploads(|body| async move {
        if body.iter().next().await.transpose()?.is_some() {
            return Err(Error::new("socket hang up"));
        }
        Ok(UploadAttachmentResponse { status: 200, value: Value::Null })
    });
    let baseline = open_fds();
    for agent_chat in [None, Some(hangs_up)] {
        let when = if agent_chat.is_some() { "after a failure mid-read" } else { "after the 503 answer" };
        let api = InjectDaemonApi::new(InjectDaemonApiOptions { agent_chat, ..options(&app(), root.path()) });
        let inputs = ["big.log", "small.txt"].map(|path| AttachmentInput::Path { path: path.into() });
        let error = upload_inline_attachments(&*api, "s1", &inputs, UploadInlineAttachmentsOptions::default()).await.unwrap_err();
        let error = error.downcast_ref::<ToolError>().unwrap();
        assert!(error.code == "HOST_UNAVAILABLE" && error.message.starts_with("attachments[0]: "), "{error:?}");
        assert_eq!(open_fds(), baseline, "{when}");
    }
}

/// a throwing subscriber stays subscribed and cannot block delivery to other callers
#[rt::test]
async fn a_throwing_subscriber_stays_subscribed() {
    let broadcaster = Rc::new(Broadcaster::new());
    let api = InjectDaemonApi::new(InjectDaemonApiOptions { broadcaster: broadcaster.clone(), ..options(&app(), "/r") });
    let seen = Rc::new(RefCell::new(Vec::new()));
    let (first, next) = (seen.clone(), seen.clone());
    api.subscribe(Rc::new(move |event| {
        first.borrow_mut().push(format!("thrower:{}", event.r#type));
        Err(Error::new("listener bug"))
    }));
    api.subscribe(Rc::new(move |event| {
        next.borrow_mut().push(format!("next:{}", event.r#type));
        Ok(())
    }));
    broadcaster.publish("sessions", "session.updated", json!({ "id": "s1" }));
    broadcaster.publish("sessions", "session.closed", json!({ "id": "s1" }));
    assert_eq!(*seen.borrow(), ["thrower:session.updated", "next:session.updated", "thrower:session.closed", "next:session.closed"]);
}

/// visual pages answer outcomes: the publisher's and preview's messages pass, a store failure's cause and anything unexpected never do
#[rt::test]
async fn visual_pages_answer_outcomes() {
    if let Some(stderr) = alone("visual_pages_answer_outcomes") {
        let logged = stderr.lines().filter(|line| line.starts_with("[session-tools] an html")).count();
        assert_eq!(logged, 2, "the store failure and the unexpected error are logged\n{stderr}");
        return;
    }
    let reference = HtmlRenderReference {
        attachment_id: "t-0f8fad5b-d9cb-469f-a165-70867728950e-html".into(),
        title: "T".into(),
        height: 200,
        heights: None,
    };
    let next: Rc<RefCell<Result<HtmlRenderReference>>> = Rc::new(RefCell::new(Ok(reference.clone())));
    let (published, previewed) = (next.clone(), next.clone());
    let agent_chat: Rc<dyn ChatUploads> = Rc::new(FakeChat {
        upload: Rc::new(|_| Box::pin(async { Ok(UploadAttachmentResponse { status: 200, value: Value::Null }) })),
        publish: Rc::new(move || published.borrow().clone()),
        preview: Rc::new(move || Err(previewed.borrow().clone().unwrap_err())),
    });
    let api = chat_api(Some(agent_chat));
    let publish = async || {
        let request = HtmlRenderPublishRequest { thread_id: "t".into(), html: "<p>x</p>".into(), title: "T".into(), height: 200, signal: None };
        api.publish_html_render(request).await.unwrap()
    };
    let page = || HtmlPreviewRequest { thread_id: "t".into(), html: "<p>x</p>".into(), ..Default::default() };
    let refused = |code: &str, message: &str| DaemonRefusal::new(code, message);
    let publish_error = |code, message: &str| Err(HtmlRenderPublishError::new(code, message).into());

    assert_eq!(publish().await, Ok(reference));
    drop(next.replace(publish_error(HtmlRenderPublishErrorCode::ImagesNotFound, "These local images could not be read: /w/a.png.")));
    assert_eq!(publish().await, Err(refused("INVALID_ARGUMENT", "These local images could not be read: /w/a.png.")));
    let store_failed = "The page could not be saved: EIO /var/lib/orquester/daemon/agent/threads/t";
    drop(next.replace(publish_error(HtmlRenderPublishErrorCode::StoreFailed, store_failed)));
    assert_eq!(publish().await, Err(refused("UNAVAILABLE", "The page could not be saved. Try again in a few seconds.")));
    drop(next.replace(publish_error(HtmlRenderPublishErrorCode::Cancelled, "The call was cancelled.")));
    assert_eq!(publish().await, Err(refused("CANCELLED", "The call was cancelled.")));
    for (code, expected) in [
        (HtmlPreviewErrorCode::Timeout, "TIMEOUT"),
        (HtmlPreviewErrorCode::Cancelled, "CANCELLED"),
        (HtmlPreviewErrorCode::BrowserUnavailable, "UNAVAILABLE"),
        (HtmlPreviewErrorCode::BrowserFailed, "UNAVAILABLE"),
    ] {
        drop(next.replace(Err(HtmlPreviewError::new(code, format!("preview {code}")).into())));
        assert_eq!(api.preview_html_render(page()).await.unwrap(), Err(refused(expected, &format!("preview {code}"))));
    }
    drop(next.replace(Err(Error::new("ENOENT: /secret/path"))));
    assert_eq!(api.preview_html_render(page()).await.unwrap(), Err(refused("INTERNAL", "The page could not be rendered.")));

    let restarting = chat_api(None);
    assert_eq!(restarting.preview_html_render(page()).await.unwrap(), Err(refused("HOST_UNAVAILABLE", "The agent host is restarting.")));
}

/// listDirectory / readFileRange read through FsTools under the LIVE fsRoot, inside the sandbox only; withPrincipal forwards them
#[rt::test]
async fn files_are_read_under_the_live_fs_root() {
    let (first, second) = (temp_dir("orq-api-fs-a-"), temp_dir("orq-api-fs-b-"));
    fs::sync::mkdir(&first.join("dir"), Default::default()).unwrap();
    first.write("a.txt", "first root");
    let second_file = second.write("a.txt", "second root");
    let root = Rc::new(RefCell::new(first.path().to_owned()));
    let live = || {
        let root = root.clone();
        LivePath::live(move || root.borrow().clone())
    };
    let app = app();
    let api = InjectDaemonApi::new(InjectDaemonApiOptions::new(&app, Rc::new(Broadcaster::new()), live(), live()));
    let bound = with_principal(api.clone(), CallerPrincipal::External { credential_id: Some("cred_x".into()) }).optional();
    let window = ReadFileWindowOptions { offset: Some(0), max_bytes: Some(100) };
    assert_eq!(bound.read_file_range.unwrap()("a.txt".into(), window).await.unwrap().text, "first root");
    let entries = bound.list_directory.unwrap()(".".into()).await.unwrap().entries;
    let entries: Vec<_> = entries.iter().map(|entry| (entry.name.as_str(), entry.kind)).collect();
    assert_eq!(entries, [("a.txt", ListFilesEntryKind::File), ("dir", ListFilesEntryKind::Dir)]);
    assert!(api.read_file_range("dir", Default::default()).await.unwrap_err().is::<FsDirectoryError>());
    let outside = api.read_file_range(&second_file, Default::default()).await.unwrap_err();
    assert!(outside.message().contains("outside the sandbox"), "{outside}");
    root.replace(second.path().to_owned());
    assert_eq!(api.read_file_range("a.txt", Default::default()).await.unwrap().text, "second root", "a config change moves the root in place");
    app.close().await.unwrap();
}

/// The boxes of the `boxes_of_chat` test: `/w/boxed` is the project box's.
struct Boxes(Vec<Rc<StoredBox>>);
#[async_trait(?Send)]
impl BoxRegistry for Boxes {
    fn list(&self) -> Vec<Rc<StoredBox>> {
        self.0.clone()
    }
    fn get(&self, box_id: &str) -> Option<Rc<StoredBox>> {
        self.0.iter().find(|stored| stored.id == box_id).cloned()
    }
    fn summary(&self, _box_id: &str) -> Option<BoxSummary> {
        None
    }
    fn locate(&self, path: &str) -> ProjectLocation {
        if !path.starts_with("/w/boxed") {
            return ProjectLocation::Host;
        }
        ProjectLocation::Box { box_id: "project-box".into(), record: self.0[0].clone(), connection: None }
    }
    async fn require_connected(&self, _path: &str) -> Result<Option<Rc<dyn orq_boxes_1::boxes::contracts::BoxConnection>>> {
        Ok(None)
    }
    fn on_change(&self, _listener: Rc<dyn Fn(&str)>) -> Subscription {
        Subscription::new(|| {})
    }
}

/// boxesOfChat: a chat's project box and the temporary boxes it owns, gone ones left out; an account counts as in use only by a session
/// there
#[rt::test]
async fn boxes_of_chat_are_its_project_box_and_the_temporary_ones_it_owns() {
    let stored = |id: &str, purpose: &str, thread_id: Option<&str>, state: &str, name: &str| {
        Rc::new(StoredBox {
            id: id.into(),
            purpose: purpose.into(),
            thread_id: thread_id.map(|id| Some(id.into())),
            state: state.into(),
            name: name.into(),
            ..Default::default()
        })
    };
    let registry: Rc<dyn BoxRegistry> = Rc::new(Boxes(vec![
        stored("project-box", "project", None, "ready", "p"),
        stored("owned", "temporary", Some("me"), "ready", "o"),
        stored("gone", "temporary", Some("me"), "destroyed", "g"),
        stored("other", "temporary", Some("them"), "ready", "x"),
    ]));
    let read: Rc<dyn Fn() -> Option<Rc<dyn BoxRegistry>>> = Rc::new(move || Some(registry.clone()));
    let session =
        |id: &str, project_path: &str, account_id: &str| TokenBrokerSession { id: id.into(), project_path: project_path.into(), account_id: Some(account_id.into()) };
    let sessions = vec![session("peer", "/w/boxed", "in-use"), session("me", "/w/host", "mine")];
    let api = InjectDaemonApi::new(InjectDaemonApiOptions {
        box_registry: Some(read.clone()),
        box_sessions: Some(Rc::new(move || sessions.clone())),
        ..options(&app(), "/r")
    });
    let target = |project_path: &str, thread_id: Option<&str>| DaemonChatBoxTarget { project_path: project_path.into(), thread_id: thread_id.map(Into::into) };
    assert!(api.boxes_of_chat(&target("/w/host", None)).is_empty());
    let boxed = api.boxes_of_chat(&target("/w/boxed", None));
    assert!((boxed[0].uses_account)("in-use"));
    assert!(!(boxed[0].uses_account)("mine"));
    let owned = api.boxes_of_chat(&target("/w/host", Some("me")));
    assert_eq!(owned.iter().map(|entry| entry.box_id.as_str()).collect::<Vec<_>>(), ["owned"]);
    assert!((owned[0].uses_account)("mine"));
    assert!(!(owned[0].uses_account)("in-use"));
    // No session source: nothing is in use, so a card opens.
    let blind = InjectDaemonApi::new(InjectDaemonApiOptions { box_registry: Some(read), ..options(&app(), "/r") });
    assert!(!(blind.boxes_of_chat(&target("/w/boxed", None))[0].uses_account)("in-use"));
}

/// desktopAction runs the action with the call's signal and answers a refusal as the action route does
#[rt::test]
async fn desktop_action_runs_with_the_calls_signal_and_answers_a_refusal() {
    #[derive(Default)]
    struct Refusing {
        given: RefCell<Option<AbortSignal>>,
        calls: Cell<u32>,
    }
    #[async_trait(?Send)]
    impl DesktopActionPort for Refusing {
        async fn run_action(&self, _desktop_id: &str, _request: Value, signal: Option<AbortSignal>) -> Result<DesktopActionResponse> {
            self.given.replace(signal);
            self.calls.set(self.calls.get() + 1);
            Err(DesktopError::new(409, "DESKTOP_CONTROLLED_BY_USER", "The user has control of this desktop.").into())
        }
    }
    let port = Rc::new(Refusing::default());
    let desktops = port.clone();
    let api = InjectDaemonApi::new(InjectDaemonApiOptions { desktops: Some(Rc::new(move || desktops.clone())), ..options(&app(), "/r") });
    let call = AbortController::new();
    let bound = with_principal(api, CallerPrincipal::External { credential_id: None }).optional();
    let request = DesktopActionRequest {
        text: Some("hi".into()),
        ..DesktopActionRequest::new(DesktopActionKind::Type, DesktopActor::External { label: "MCP client".into() })
    };
    let opts = DaemonOperationOptions { principal: None, signal: Some(call.signal()) };
    let answer = bound.desktop_action.unwrap()("dt-1".into(), request, opts).await.unwrap();
    let refusal = json!({ "code": "DESKTOP_CONTROLLED_BY_USER", "message": "The user has control of this desktop." });
    assert_eq!(answer, DaemonResponse { status: 409, body: refusal });
    assert_eq!(port.calls.get(), 1);
    let given = port.given.take().unwrap();
    assert!(!given.aborted());
    call.abort();
    assert!(given.aborted(), "the call's own signal");
}
