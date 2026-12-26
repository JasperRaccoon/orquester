//! Port of apps/daemon/src/mcp/tools/visuals.test.ts
//!
//! The `visuals` family (unified MCP design 2026-10-15 §4 rows 42–43; design 2026-10-14 §2.1) run through THE executor as a chat caller:
//! what it may send and what it gets back. Advertised metadata and byte budgets live in the catalog's registry test.
use crate::assert_matches_re;
use crate::support::*;
use mcp_sdk::types::{CallToolResult, ContentBlock};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    HTML_RENDER_MAX_HTML_CHARS, HtmlRenderAppearance, HtmlRenderReference, IMAGE_CAPTION_MAX_LENGTH, IMAGE_TITLE_MAX_LENGTH, IMAGE_TOOL_MAX_IMAGES,
    ImageToolReference, RuntimeMode, bound_session_tool_data, image_tool_reference_of_activity_payload, session_tool_marked_data,
};
use orq_contracts_1::mcp::daemon_api_contract::{
    ChatImageRoots, DaemonApi, DaemonRefusal, HtmlConsoleLevel, HtmlConsoleMessage, HtmlPreview, HtmlScreenshot, HtmlScreenshotMimeType, UploadAttachmentMeta,
};
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_mcp_7::mcp::executor::{CallEnv, ToolCall, execute_tool_call};
use orq_mcp_catalog_1::mcp::catalog::contract::ThreadCaller;
use rt::abort::AbortController;
use rt::fs::{MkdirOptions, sync};
use rt::{base64, json};
use serde_json::{Value, json};
use std::rc::Rc;

const THREAD: &str = "thread-1";

fn reference() -> HtmlRenderReference {
    HtmlRenderReference {
        attachment_id: "thread_1-0f8fad5b-d9cb-469f-a165-70867728950e-html".into(),
        title: "Chart".into(),
        height: 420,
        heights: Some(vec![(320, 610), (728, 420)]),
    }
}

fn chat_caller() -> ThreadCaller {
    ThreadCaller {
        thread_id: THREAD.into(),
        title: "Charts".into(),
        cwd: "/w/ws/p".into(),
        runtime_mode: RuntimeMode::ApprovalRequired,
        ..chat_of("")
    }
}

async fn call(api: &Rc<FakeDaemonApi>, name: &str, args: Value) -> CallToolResult {
    call_as(api, name, args, chat_caller()).await
}
async fn call_as(api: &Rc<FakeDaemonApi>, name: &str, args: Value, caller: ThreadCaller) -> CallToolResult {
    execute(&approvals(None), api, caller, name, args).await
}
async fn call_with(api: &Rc<FakeDaemonApi>, name: &str, args: Value, controller: &AbortController) -> CallToolResult {
    let env = CallEnv { caller: chat_caller().into(), api: api.clone() as Rc<dyn DaemonApi>, signal: controller.signal(), principal: None };
    execute_tool_call(&approvals(None), ToolCall::new(name, args), env).await
}

/// The image row a chat shows for a completed call: its result as a Claude row, marked and slimmed as ingestion does.
fn image_row_ref(tool: &str, result: &CallToolResult) -> Option<ImageToolReference> {
    let row = json!({
        "toolName": format!("mcp__orquester__{tool}"),
        "result": { "type": "tool_result", "content": [{ "type": "text", "text": json::stringify(&body(result)) }] },
    });
    let data = session_tool_marked_data(&row, &[tool.to_owned()].into());
    image_tool_reference_of_activity_payload(&json!({ "itemType": "mcp_tool_call", "status": "completed", "data": *bound_session_tool_data(&data) }))
}

/// A page's preview, `data` its screenshot.
fn preview(data: &str, mime_type: HtmlScreenshotMimeType, width: i64) -> HtmlPreview {
    HtmlPreview {
        screenshot: HtmlScreenshot { data: data.into(), mime_type, width: 1, height: 1 },
        width,
        content_height: 1,
        captured_height: 1,
        console_messages: vec![],
        missing_images: None,
        images_outside_project: None,
    }
}

/// visuals argument bounds: what each tool refuses, naming the field
#[rt::test]
async fn refuses_arguments_out_of_bounds() {
    let page = "<p>hi</p>";
    let refused_calls = [
        ("html_preview", json!({ "html": "" }), "html"),
        ("html_preview", json!({ "html": "x".repeat(HTML_RENDER_MAX_HTML_CHARS + 1) }), "html"),
        ("html_preview", json!({ "html": page, "width": 239 }), "width"),
        ("html_preview", json!({ "html": page, "width": 1601 }), "width"),
        ("html_preview", json!({ "html": page, "width": 400.5 }), "width"),
        ("html_preview", json!({ "html": page, "appearance": "sepia" }), "appearance"),
        ("html_preview", json!({ "html": page, "threadId": "someone-else" }), "threadId"),
        ("html_render", json!({ "html": page, "title": "", "height": 200 }), "title"),
        ("html_render", json!({ "html": page, "title": "t".repeat(201), "height": 200 }), "title"),
        ("html_render", json!({ "html": page, "title": "T", "height": 79 }), "height"),
        ("html_render", json!({ "html": page, "title": "T", "height": 2001 }), "height"),
        ("html_render", json!({ "html": page, "title": "T" }), "height"),
        ("html_render", json!({ "html": page, "height": 300 }), "title"),
        ("html_render", json!({ "html": page, "title": "T", "height": 300, "threadId": "someone-else" }), "threadId"),
    ];
    for (name, args, field) in refused_calls {
        let api = FakeDaemonApi::new();
        let message = refused(&call(&api, name, args).await, "INVALID_ARGUMENT");
        assert!(message.contains(field), "{name}: {message}");
        assert_eq!(api.previews.borrow().len() + api.publishes.borrow().len(), 0);
    }
}

/// visuals argument bounds: accepts the bounds themselves
#[rt::test]
async fn accepts_the_bounds_themselves() {
    let api = FakeDaemonApi::new()
        .on_publish_html(|_| Ok(reference()))
        .on_preview_html(|request| Ok(preview("AAAA", HtmlScreenshotMimeType::Png, request.width.unwrap_or(1))));
    for (name, args) in [
        ("html_preview", json!({ "html": "x".repeat(HTML_RENDER_MAX_HTML_CHARS), "width": 240, "appearance": "light" })),
        ("html_preview", json!({ "html": "x", "width": 1600 })),
        ("html_render", json!({ "html": "x", "title": "t".repeat(200), "height": 80 })),
        ("html_render", json!({ "html": "x", "title": "T", "height": 2000 })),
    ] {
        ok(&call(&api, name, args).await);
    }
}

/// html_render: publishes into the CALLING chat and answers the reference and the message, as text and structured
#[rt::test]
async fn html_render_publishes_into_the_calling_chat() {
    let api = FakeDaemonApi::new().on_publish_html(|_| Ok(reference()));
    let controller = AbortController::new();
    let result = call_with(&api, "html_render", json!({ "html": "<p>chart</p>", "title": "Chart", "height": 420 }), &controller).await;
    let expected = ok(&result);
    let request = {
        let publishes = api.publishes.borrow();
        assert_eq!(publishes.len(), 1);
        publishes[0].clone()
    };
    assert_eq!((request.thread_id.as_str(), request.html.as_str(), request.title.as_str(), request.height), (THREAD, "<p>chart</p>", "Chart", 420));
    // The call's own signal: aborting it reaches the publisher.
    let signal = request.signal.expect("a signal");
    assert!(!signal.aborted());
    controller.abort();
    assert!(signal.aborted());
    assert_eq!(expected["htmlRender"], json::to_value(&reference()));
    assert!(expected["message"].is_string());
    assert_eq!(result.content.len(), 1);
    assert_eq!(json::parse(&block_text(&result, 0)).unwrap(), expected);
}

/// html_render: answers a refusal as an error result with the publisher's own message
#[rt::test]
async fn html_render_answers_the_publishers_refusal() {
    let told = "These local images could not be read: /p/x.png. Use absolute paths to existing image files, or remove them.";
    let api = FakeDaemonApi::new().on_publish_html(move |_| Err(DaemonRefusal::new("INVALID_ARGUMENT", told)));
    let result = call(&api, "html_render", json!({ "html": "<img src='/p/x.png'>", "title": "T", "height": 200 })).await;
    assert_matches_re!(refused(&result, "INVALID_ARGUMENT"), r"could not be read: \/p\/x\.png");
}

/// html_render: works while the chat plans, in every permission mode, and for a workflow-owned chat
#[rt::test]
async fn html_render_works_in_every_mode() {
    for caller in [
        ThreadCaller { planning: true, ..chat_caller() },
        ThreadCaller { runtime_mode: RuntimeMode::FullAccess, ..chat_caller() },
        ThreadCaller { workflow_owned: true, ..chat_caller() },
    ] {
        let api = FakeDaemonApi::new().on_publish_html(|_| Ok(reference()));
        ok(&call_as(&api, "html_render", json!({ "html": "<p>x</p>", "title": "T", "height": 200 }), caller).await);
    }
}

/// html_render: is no external tool
#[rt::test]
async fn html_render_is_no_external_tool() {
    let api = FakeDaemonApi::new();
    let args = json!({ "html": "<p>x</p>", "title": "T", "height": 200 });
    refused(&execute(&approvals(None), &api, EXTERNAL, "html_render", args).await, "TOOL_NOT_FOUND");
    assert!(api.publishes.borrow().is_empty());
}

/// html_preview: answers the screenshot as MCP image content first (its own type), then the measurements as JSON
#[rt::test]
async fn html_preview_answers_the_screenshot_first() {
    let api = FakeDaemonApi::new().on_preview_html(|_| {
        Ok(HtmlPreview {
            screenshot: HtmlScreenshot { data: "/9j/4AAQ".into(), mime_type: HtmlScreenshotMimeType::Jpeg, width: 195, height: 450 },
            width: 390,
            content_height: 900,
            captured_height: 900,
            console_messages: vec![HtmlConsoleMessage { level: HtmlConsoleLevel::Log, text: "ok".into() }],
            missing_images: Some(vec!["/p/gone.png".into()]),
            images_outside_project: None,
        })
    });
    let caller = ThreadCaller { planning: true, ..chat_caller() };
    let result = call_as(&api, "html_preview", json!({ "html": "<p>x</p>", "width": 390, "appearance": "light" }), caller).await;
    let answer = ok(&result);
    let request = api.previews.borrow()[0].clone();
    assert_eq!((request.thread_id.as_str(), request.width, request.appearance), (THREAD, Some(390), Some(HtmlRenderAppearance::Light)));
    assert_eq!(json::to_value(&result.content[0]), json!({ "type": "image", "data": "/9j/4AAQ", "mimeType": "image/jpeg" }));
    let expected = json!({
        "screenshot": { "mimeType": "image/jpeg", "width": 195, "height": 450 },
        "width": 390,
        "contentHeight": 900,
        "capturedHeight": 900,
        "consoleMessages": [{ "level": "log", "text": "ok" }],
        "missingImages": ["/p/gone.png"],
    });
    assert_eq!(answer, expected);
    assert_eq!(json::parse(&block_text(&result, 1)).unwrap(), expected);
}

/// html_preview: leaves width and appearance to the daemon's defaults when the agent omits them
#[rt::test]
async fn html_preview_leaves_the_defaults_to_the_daemon() {
    let api = FakeDaemonApi::new().on_preview_html(|_| Err(DaemonRefusal::new("UNAVAILABLE", "no browser")));
    call(&api, "html_preview", json!({ "html": "<p>x</p>" })).await;
    let request = api.previews.borrow()[0].clone();
    assert_eq!((request.width, request.appearance), (None, None));
}

/// html_preview: answers no browser, a timeout, or a cancellation as an error result
#[rt::test]
async fn html_preview_answers_failures_as_error_results() {
    for (code, message) in [
        ("UNAVAILABLE", "Orquester has no Chromium-family browser on this machine yet"),
        ("TIMEOUT", "The page did not finish loading within 20 seconds."),
    ] {
        let api = FakeDaemonApi::new().on_preview_html(move |_| Err(DaemonRefusal::new(code, message)));
        let result = call(&api, "html_preview", json!({ "html": "<p>x</p>" })).await;
        assert!(is_error(&result));
        assert_eq!(body(&result), json!({ "code": code, "message": message }));
    }
    let api = FakeDaemonApi::new().on_preview_html(|_| Ok(preview("A", HtmlScreenshotMimeType::Png, 1)));
    let aborted = AbortController::new();
    aborted.abort();
    refused(&call_with(&api, "html_preview", json!({ "html": "<p>x</p>" }), &aborted).await, "CANCELLED");
    assert!(api.previews.borrow().is_empty());
}

fn png() -> Vec<u8> {
    let mut bytes = vec![0; 33];
    bytes[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
    bytes[12..16].copy_from_slice(b"IHDR");
    bytes[16..20].copy_from_slice(&320_u32.to_be_bytes());
    bytes[20..24].copy_from_slice(&200_u32.to_be_bytes());
    bytes
}

struct Sandbox {
    root: Root,
    api: Rc<FakeDaemonApi>,
}
impl Sandbox {
    fn new() -> Self {
        let root = Root::new("show-image-", &["workspaces/acme/app", "threads/thread-1/attachments"]);
        let api = FakeDaemonApi::new();
        api.set_roots(&root.join("workspaces"));
        let attachments = root.join("threads/thread-1/attachments");
        root.write("threads/thread-1/attachments/thread-1-kept.png", png());
        let stored = format!("{attachments}/thread-1-kept.png");
        {
            let mut optional = api.optional.borrow_mut();
            optional.chat_image_roots =
                Some(Rc::new(move |_| ChatImageRoots { attachments_dir: attachments.clone(), temp_dirs: vec![], app_dir: None }));
            optional.chat_attachment_path = Some(Rc::new(move |_, id| {
                let found = (id == "thread-1-kept-png").then(|| stored.clone());
                Box::pin(async move { Ok(found) })
            }));
        }
        Self { root, api }
    }
    fn ws(&self, relative: &str) -> String {
        self.root.join(&format!("workspaces/{relative}"))
    }
    /// A chat of the project acme/app, at the workspaces root.
    fn in_project(&self) -> ThreadCaller {
        ThreadCaller { project_path: self.ws("acme/app"), workspace: "acme".into(), cwd: self.root.join("workspaces"), ..chat_caller() }
    }
    async fn show(&self, args: Value) -> CallToolResult {
        call_as(&self.api, "show_image", args, self.in_project()).await
    }
}

/// show_image: copies each image into the CALLING chat and answers the image row's reference and Markdown, never the bytes
#[rt::test]
async fn show_image_copies_into_the_calling_chat() {
    let s = Sandbox::new();
    s.root.write("workspaces/acme/app/logo.png", png());
    let images = json!([{ "path": "acme/app/logo.png", "caption": "the new logo" }, { "ref": "attachment:thread-1-kept-png" }]);
    let result = s.show(json!({ "title": "Logo", "images": images })).await;
    let answer = ok(&result);
    {
        // The project file is stored as this chat's attachment; one already stored here is shown as it is, not copied.
        let uploads = s.api.uploads.borrow();
        assert_eq!(uploads.len(), 1);
        assert_eq!(uploads[0].session_id, THREAD);
        assert_eq!(uploads[0].meta, UploadAttachmentMeta { name: "logo.png".into(), r#type: Some("image/png".into()) });
        assert_eq!(&uploads[0].bytes[..], &png()[..]);
    }
    let uploaded = format!("{THREAD}-att-1");
    let shown = json!([
        { "attachmentId": uploaded, "mimeType": "image/png", "width": 320, "height": 200, "caption": "the new logo", "path": s.ws("acme/app/logo.png") },
        { "attachmentId": "thread-1-kept-png", "mimeType": "image/png", "width": 320, "height": 200 },
    ]);
    assert_eq!(answer["imageRef"], json!({ "title": "Logo", "images": shown }));
    let markdown = json!([
        { "attachmentId": uploaded, "markdown": format!("![the new logo](attachment:{uploaded})") },
        { "attachmentId": "thread-1-kept-png", "markdown": "![image](attachment:thread-1-kept-png)" },
    ]);
    assert_eq!(answer["images"], markdown);
    assert_eq!(answer["shown"], 2);
    assert!(result.content.iter().all(|block| matches!(block, ContentBlock::Text(_))), "no image content goes back to the model");
    assert!(!json::stringify(&result).contains(&base64::encode(png())), "no bytes are echoed");
}

/// show_image: six images with long captions and paths still make an image row: what gives way is text, then paths, never an image
#[rt::test]
async fn show_image_with_long_texts_still_makes_a_row() {
    let s = Sandbox::new();
    let dir = format!("acme/app/{}/{}/{}", "画像".repeat(40), "撮影".repeat(40), "保存".repeat(40));
    sync::mkdir(&s.ws(&dir), MkdirOptions::RECURSIVE).unwrap();
    s.root.write(&format!("workspaces/{dir}/shot.png"), png());
    let image = json!({ "path": s.ws(&format!("{dir}/shot.png")), "caption": "猫".repeat(IMAGE_CAPTION_MAX_LENGTH) });
    let result = s.show(json!({ "title": "題".repeat(IMAGE_TITLE_MAX_LENGTH), "images": vec![image; IMAGE_TOOL_MAX_IMAGES] })).await;
    ok(&result);
    let row = image_row_ref("show_image", &result).expect("an image row");
    let ids: Vec<_> = row.images.into_iter().map(|image| image.attachment_id).collect();
    assert_eq!(ids, (1..=s.api.uploads.borrow().len()).map(|nth| format!("{THREAD}-att-{nth}")).collect::<Vec<_>>());
    assert_eq!(ids.len(), IMAGE_TOOL_MAX_IMAGES);
}

/// show_image: stores nothing when any image is refused
#[rt::test]
async fn show_image_stores_nothing_when_one_is_refused() {
    let s = Sandbox::new();
    s.root.write("workspaces/acme/app/logo.png", png());
    s.root.write("workspaces/acme/app/readme.png", "# not an image");
    let result = s.show(json!({ "images": [{ "path": "acme/app/logo.png" }, { "path": "acme/app/readme.png" }] })).await;
    assert_matches_re!(refused(&result, "INVALID_ARGUMENT"), r"^images\[1\]: not a PNG, JPEG, WebP or GIF image");
    assert!(s.api.uploads.borrow().is_empty());
}

/// show_image: an image in another project is shown without an approval card, in a workflow's chat too
#[rt::test]
async fn show_image_of_another_project_needs_no_card() {
    let s = Sandbox::new();
    sync::mkdir(&s.ws("acme/other"), MkdirOptions::RECURSIVE).unwrap();
    s.root.write("workspaces/acme/other/shot.png", png());
    for caller in [s.in_project(), ThreadCaller { workflow_owned: true, ..s.in_project() }] {
        ok(&call_as(&s.api, "show_image", json!({ "images": [{ "path": s.ws("acme/other/shot.png") }] }), caller).await);
    }
    assert_eq!(s.api.uploads.borrow().len(), 2);
}

/// show_image: is no external tool
#[rt::test]
async fn show_image_is_no_external_tool() {
    let api = FakeDaemonApi::new();
    refused(&execute(&approvals(None), &api, EXTERNAL, "show_image", json!({ "images": [{ "ref": "recent:1" }] })).await, "TOOL_NOT_FOUND");
}
