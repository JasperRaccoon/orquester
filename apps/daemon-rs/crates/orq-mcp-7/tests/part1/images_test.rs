//! Port of apps/daemon/src/mcp/tools/images.test.ts
//!
//! `generate_image` (GPT Image design 2026-11-10 §6) through the catalog executor and the real chat-images module: references resolved in the
//! calling chat and sent as bytes, the made image stored in that chat and answered as the image itself plus its image row's reference; a
//! refused reference sends nothing upstream.
use crate::assert_matches_re;
use crate::support::*;
use mcp_sdk::types::{CallToolResult, ContentBlock};
use orq_api_5::api_pkg::ChatImageMimeType;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    RuntimeMode, bound_session_tool_data, image_tool_reference_of_activity_payload, session_tool_marked_data,
};
use orq_contracts_1::mcp::daemon_api_contract::{
    ChatImageRoots, GptImageToolImage, GptImageToolInput, GptImageToolResult, UploadAttachmentResponse,
};
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_mcp_catalog_1::mcp::catalog::contract::ThreadCaller;
use rt::stream::Bytes;
use rt::{json, str16};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;

const THREAD: &str = "thread-1";

fn png(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = vec![0; 33];
    bytes[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
    bytes[12..16].copy_from_slice(b"IHDR");
    bytes[16..20].copy_from_slice(&width.to_be_bytes());
    bytes[20..24].copy_from_slice(&height.to_be_bytes());
    bytes
}

fn caller() -> ThreadCaller {
    ThreadCaller {
        thread_id: THREAD.into(),
        title: "Icons".into(),
        cwd: "/w/ws/p".into(),
        runtime_mode: RuntimeMode::ApprovalRequired,
        ..chat_of("")
    }
}

/// The attachments an image row a chat shows for a completed call names: its result as a Claude row, marked and slimmed as ingestion does.
fn image_row_attachments(tool: &str, result: &CallToolResult) -> Option<Vec<String>> {
    let row = json!({
        "toolName": format!("mcp__orquester__{tool}"),
        "result": { "type": "tool_result", "content": [{ "type": "text", "text": json::stringify(&body(result)) }] },
    });
    let registered = [tool.to_owned()].into();
    let data = session_tool_marked_data(&row, &registered);
    let payload = json!({ "itemType": "mcp_tool_call", "status": "completed", "data": *bound_session_tool_data(&data) });
    let reference = image_tool_reference_of_activity_payload(&payload)?;
    Some(reference.images.into_iter().map(|image| image.attachment_id).collect())
}

struct Setup {
    root: Root,
    api: Rc<FakeDaemonApi>,
    sent: Rc<RefCell<Vec<GptImageToolInput>>>,
}
impl Setup {
    fn new(made: GptImageToolResult) -> Self {
        let root = Root::new("generate-image-", &["workspaces/acme/app", "threads/thread-1/attachments"]);
        root.write("threads/thread-1/attachments/thread-1-icon.png", png(64, 64));
        let attachments = root.join("threads/thread-1/attachments");
        let pasted = format!("{attachments}/thread-1-icon.png");
        let api = FakeDaemonApi::new();
        api.set_roots(&root.join("workspaces"));
        let sent: Rc<RefCell<Vec<GptImageToolInput>>> = Rc::default();
        {
            let sent = sent.clone();
            let mut optional = api.optional.borrow_mut();
            optional.chat_image_roots =
                Some(Rc::new(move |_| ChatImageRoots { attachments_dir: attachments.clone(), temp_dirs: vec![], app_dir: None }));
            optional.chat_attachment_path = Some(Rc::new(move |_, id| {
                let found = (id == "thread-1-icon-png").then(|| pasted.clone());
                Box::pin(async move { Ok(found) })
            }));
            optional.generate_image = Some(Rc::new(move |input, _| {
                sent.borrow_mut().push(input);
                let made = made.clone();
                Box::pin(async move { Ok(Ok(made)) })
            }));
        }
        Self { root, api, sent }
    }
    /// A chat of the project acme/app, working at its root.
    fn in_project(&self) -> ThreadCaller {
        let project = self.root.join("workspaces/acme/app");
        ThreadCaller { project_path: project.clone(), workspace: "acme".into(), cwd: project, ..caller() }
    }
    async fn call(&self, args: Value) -> CallToolResult {
        self.call_as(args, caller()).await
    }
    async fn call_as(&self, args: Value, who: ThreadCaller) -> CallToolResult {
        execute(&approvals(None), &self.api, who, "generate_image", args).await
    }
}

fn made() -> GptImageToolResult {
    GptImageToolResult {
        bytes: Bytes::from(png(1024, 1024)),
        mime_type: ChatImageMimeType::Png,
        name: "liquid-glass-icon.png".into(),
        width: Some(1024),
        height: Some(1024),
        transparent: true,
        revised_prompt: None,
        account: "Work Plus".into(),
        path: None,
        relative_path: None,
        note: None,
    }
}

/// edits the chat's image: sends its bytes, stores the result in the calling chat, answers the image then its row
#[rt::test]
async fn edits_the_chats_image() {
    let s = Setup::new(made());
    let prompt = "Turn this icon into a liquid glass style";
    let result = s.call(json!({ "prompt": prompt, "images": ["attachment:thread-1-icon-png"], "transparent": true })).await;
    let answer = ok(&result);
    {
        let sent = s.sent.borrow();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].images, [GptImageToolImage { bytes: Bytes::from(png(64, 64)), mime_type: ChatImageMimeType::Png }]);
        assert!(sent[0].transparent);
    }
    let stored: Vec<_> = s.api.uploads.borrow().iter().map(|upload| (upload.session_id.clone(), upload.meta.name.clone())).collect();
    assert_eq!(stored, [(THREAD.to_owned(), "liquid-glass-icon.png".to_owned())]);

    assert!(matches!(result.content[0], ContentBlock::Image(_)), "the model sees the image first");
    let attachment_id = format!("{THREAD}-att-1");
    let image = json!({ "attachmentId": attachment_id, "mimeType": "image/png", "width": 1024, "height": 1024, "caption": prompt });
    assert_eq!(answer["imageRef"], json!({ "images": [image] }));
    assert_eq!(answer["markdown"], format!("![{prompt}](attachment:{attachment_id})"));
    assert_eq!(answer["account"], "Work Plus");
}

/// a reference image in another project needs no approval card, in a workflow's chat too
#[rt::test]
async fn a_reference_in_another_project_needs_no_card() {
    let s = Setup::new(made());
    rt::fs::sync::mkdir(&s.root.join("workspaces/acme/other"), rt::fs::MkdirOptions::RECURSIVE).unwrap();
    s.root.write("workspaces/acme/other/logo.png", png(64, 64));
    for who in [s.in_project(), ThreadCaller { workflow_owned: true, ..s.in_project() }] {
        ok(&s.call_as(json!({ "prompt": "restyle", "images": ["../other/logo.png"] }), who).await);
    }
    assert_eq!(s.sent.borrow().iter().map(|input| input.images.len()).collect::<Vec<_>>(), [1, 1]);
}

/// a long prompt, revised prompt and project path still make an image row
#[rt::test]
async fn long_texts_still_make_an_image_row() {
    let path = format!("/w/ws/p/{}/画像.png", "生成".repeat(150));
    let relative_path = str16::slice(&path, 9, i64::MAX).to_string();
    let made = GptImageToolResult {
        revised_prompt: Some("液体ガラス".repeat(240)),
        path: Some(path),
        relative_path: Some(relative_path),
        ..made()
    };
    let s = Setup::new(made);
    let result = s.call(json!({ "prompt": "リキッドグラス風のアイコン".repeat(100) })).await;
    ok(&result);
    assert_eq!(image_row_attachments("generate_image", &result), Some(vec![format!("{THREAD}-att-1")]));
}

/// an image saved in the project that the chat could not store says where it is, so a retry does not make another
#[rt::test]
async fn a_saved_image_the_chat_could_not_store() {
    let s = Setup::new(GptImageToolResult {
        path: Some("/w/ws/p/assets/icon.png".into()),
        relative_path: Some("assets/icon.png".into()),
        ..made()
    });
    s.api.on_upload(|_, _, _| UploadAttachmentResponse {
        status: 503,
        value: json!({ "code": "HOST_UNAVAILABLE", "message": "The agent host is restarting." }),
    });
    let result = s.call(json!({ "prompt": "an icon", "save_as": "assets/" })).await;
    assert!(is_error(&result));
    assert_matches_re!(message(&result), r"saved in the project as assets\/icon\.png");
}

/// sends nothing upstream when a reference is refused
#[rt::test]
async fn a_refused_reference_sends_nothing() {
    let s = Setup::new(made());
    s.root.write("workspaces/acme/app/notes.png", "not an image");
    let result = s.call_as(json!({ "prompt": "restyle", "images": ["notes.png"] }), s.in_project()).await;
    assert!(is_error(&result));
    assert_matches_re!(message(&result), r"^images\[0\]: not a PNG, JPEG, WebP or GIF image");
    assert!(s.sent.borrow().is_empty());
    assert!(s.api.uploads.borrow().is_empty());
}
