//! Port of apps/daemon/src/mcp/chat-images.test.ts
//!
//! The chat image resolver: where an image may be read from, what counts as an image, and which image
//! `recent:N` names. `show_image` itself is tested through the executor in `tools/visuals_test.rs`.
use super::{ChatImageInput, ResolvedChatImage, resolve_chat_images};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    ChatImageMimeType, MAX_TURN_IMAGE_BYTES, RuntimeMode, SniffedChatImage, agent_chat_routes, bound_session_tool_data,
    session_tool_marked_data, sniff_chat_image,
};
use orq_config_3::config_pkg::AgentAdapterId;
use orq_contracts_1::mcp::daemon_api_contract::{BoxChatFile, ChatImageRoots, DaemonMethod, DaemonRefusal, DaemonResponse};
use orq_mcp_1::mcp::errors::ToolError;
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_mcp_catalog_1::mcp::catalog::contract::{ThreadCaller, ToolCaller};
use rt::fs::{MkdirOptions, sync};
use rt::path::join;
use rt::testing::{TempDir, temp_dir};
use rt::{Regex, Result};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

const THREAD: &str = "t1";

fn put(bytes: &mut [u8], at: usize, data: &[u8]) {
    bytes[at..at + data.len()].copy_from_slice(data);
}

fn png(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = vec![0; 33];
    put(&mut bytes, 0, b"\x89PNG\r\n\x1a\n");
    put(&mut bytes, 8, &13_u32.to_be_bytes());
    put(&mut bytes, 12, b"IHDR");
    put(&mut bytes, 16, &width.to_be_bytes());
    put(&mut bytes, 20, &height.to_be_bytes());
    bytes
}

fn jpeg(width: u16, height: u16) -> Vec<u8> {
    // SOI, an APP0 segment to step over, then SOF0 (length 17: precision, height, width, …).
    let mut sof = vec![0; 19];
    put(&mut sof, 0, &0xffc0_u16.to_be_bytes());
    put(&mut sof, 2, &17_u16.to_be_bytes());
    sof[4] = 8;
    put(&mut sof, 5, &height.to_be_bytes());
    put(&mut sof, 7, &width.to_be_bytes());
    [&[0xff, 0xd8, 0xff, 0xe0, 0x00, 0x06, 0x4a, 0x46, 0x49, 0x46][..], &sof].concat()
}

fn webp(chunk: &str, width: u32, height: u32) -> Vec<u8> {
    let mut bytes = vec![0; 40];
    put(&mut bytes, 0, b"RIFF");
    put(&mut bytes, 4, &32_u32.to_le_bytes());
    put(&mut bytes, 8, b"WEBP");
    put(&mut bytes, 12, chunk.as_bytes());
    match chunk {
        "VP8 " => {
            put(&mut bytes, 23, &[0x9d, 0x01, 0x2a]);
            put(&mut bytes, 26, &(width as u16).to_le_bytes());
            put(&mut bytes, 28, &(height as u16).to_le_bytes());
        }
        "VP8L" => {
            bytes[20] = 0x2f;
            put(&mut bytes, 21, &((width - 1) | ((height - 1) << 14)).to_le_bytes());
        }
        _ => {
            put(&mut bytes, 24, &(width - 1).to_le_bytes()[..3]);
            put(&mut bytes, 27, &(height - 1).to_le_bytes()[..3]);
        }
    }
    bytes
}

fn gif(width: u16, height: u16) -> Vec<u8> {
    let mut bytes = vec![0; 13];
    put(&mut bytes, 0, b"GIF89a");
    put(&mut bytes, 6, &width.to_le_bytes());
    put(&mut bytes, 8, &height.to_le_bytes());
    bytes
}

/// sniffChatImage tells the four types and their pixel sizes by content alone
#[test]
fn sniff_chat_image_tells_the_four_types_and_their_sizes() {
    let sniffed = |mime_type, width, height| Some(SniffedChatImage { mime_type, width: Some(width), height: Some(height) });
    assert_eq!(sniff_chat_image(&png(640, 480)), sniffed(ChatImageMimeType::Png, 640, 480));
    assert_eq!(sniff_chat_image(&jpeg(1920, 1080)), sniffed(ChatImageMimeType::Jpeg, 1920, 1080));
    assert_eq!(sniff_chat_image(&webp("VP8 ", 300, 200)), sniffed(ChatImageMimeType::Webp, 300, 200));
    assert_eq!(sniff_chat_image(&webp("VP8L", 1024, 768)), sniffed(ChatImageMimeType::Webp, 1024, 768));
    assert_eq!(sniff_chat_image(&webp("VP8X", 5000, 4000)), sniffed(ChatImageMimeType::Webp, 5000, 4000));
    assert_eq!(sniff_chat_image(&gif(16, 32)), sniffed(ChatImageMimeType::Gif, 16, 32));
    assert_eq!(sniff_chat_image(b"<svg xmlns='http://www.w3.org/2000/svg'/>"), None);
    assert_eq!(sniff_chat_image(b"%PDF-1.7"), None);
}

fn chat_caller() -> ThreadCaller {
    ThreadCaller {
        thread_id: THREAD.into(),
        title: "Chat".into(),
        project_path: String::new(),
        workspace: String::new(),
        cwd: "/".into(),
        box_paths: None,
        project_box_id: None,
        agent_id: AgentAdapterId::Claude,
        call_id: "call-1".into(),
        runtime_mode: RuntimeMode::ApprovalRequired,
        planning: false,
        workflow_owned: false,
        exchange: None,
        delivered: None,
    }
}

struct Layout {
    _dir: TempDir,
    root: String,
    ws: String,
    threads: String,
    own: String,
    other: String,
    temp: String,
    elsewhere: String,
    api: Rc<FakeDaemonApi>,
    attachments: Rc<RefCell<HashMap<String, String>>>,
}

fn write(dir: &str, name: &str, data: impl AsRef<[u8]>) -> String {
    let path = join(&[dir, name]);
    sync::write_file(&path, data).unwrap();
    path
}

/// An appdir-like layout: workspaces, the agent threads' attachments, a temp folder, and somewhere else.
fn layout() -> Layout {
    let dir = temp_dir("chat-images-");
    let root = sync::realpath(dir.path()).unwrap();
    let ws = join(&[&root, "workspaces"]);
    let threads = join(&[&root, "daemon", "agent", "threads"]);
    let own = join(&[&threads, THREAD, "attachments"]);
    let other = join(&[&threads, "t2", "attachments"]);
    let temp = join(&[&root, "tmp"]);
    let elsewhere = join(&[&root, "elsewhere"]);
    for dir in [&join(&[&ws, "acme", "app"]), &own, &other, &temp, &elsewhere] {
        sync::mkdir(dir, MkdirOptions::RECURSIVE).unwrap();
    }
    let api = FakeDaemonApi::new();
    api.set_roots(&ws);
    let attachments: Rc<RefCell<HashMap<String, String>>> = Rc::default();
    let stored = attachments.clone();
    // As the host resolves: an id names its thread's file, or nothing.
    api.optional.borrow_mut().chat_attachment_path = Some(Rc::new(move |thread_id, id| {
        let path = stored.borrow().get(&id).filter(|_| id.starts_with(&format!("{thread_id}-"))).cloned();
        Box::pin(async move { Ok(path) })
    }));
    let layout = Layout { _dir: dir, root, ws, threads, own, other, temp: temp.clone(), elsewhere, api, attachments };
    layout.image_roots(temp);
    layout
}

impl Layout {
    /// `chatImageRoots`: a thread's own attachments, `temp_dir`, and the appdir.
    fn image_roots(&self, temp_dir: String) {
        let (threads, root) = (self.threads.clone(), self.root.clone());
        self.api.optional.borrow_mut().chat_image_roots = Some(Rc::new(move |thread_id| ChatImageRoots {
            attachments_dir: join(&[&threads, thread_id, "attachments"]),
            temp_dirs: vec![temp_dir.clone()],
            app_dir: Some(root.clone()),
        }));
    }
}

async fn resolve_as(api: &FakeDaemonApi, caller: ThreadCaller, inputs: &[ChatImageInput]) -> Result<Vec<ResolvedChatImage>> {
    resolve_chat_images(api, &ToolCaller::from(caller), inputs, "images").await
}

async fn resolve_path(api: &FakeDaemonApi, caller: ThreadCaller, path: &str) -> Result<Vec<ResolvedChatImage>> {
    resolve_as(api, caller, &[ChatImageInput::from_path(path)]).await
}

async fn resolve_ref(api: &FakeDaemonApi, r#ref: &str) -> Result<Vec<ResolvedChatImage>> {
    resolve_as(api, chat_caller(), &[ChatImageInput::from_ref(r#ref)]).await
}

fn refused(result: Result<Vec<ResolvedChatImage>>, code: &str, message: &str, what: &str) {
    let error = result.expect_err(what);
    let error = error.downcast_ref::<ToolError>().unwrap_or_else(|| panic!("{what}: {error:?}"));
    assert_eq!(error.code, code, "{what}");
    assert!(Regex::new(message, "").unwrap().test(&error.message), "{what}: {:?} is not {message}", error.message);
}

/// paths: the workspaces, this chat's own attachments and the temp folders are readable; nothing else is
#[rt::test]
async fn paths_only_the_workspaces_own_attachments_and_temp_folders_are_readable() {
    let s = layout();
    let app = join(&[&s.ws, "acme", "app"]);
    let logo = write(&app, "logo.png", png(64, 64));
    let pasted = write(&s.own, "pasted.webp", webp("VP8L", 10, 10));
    let screenshot = write(&s.temp, "screenshot.jpeg", jpeg(800, 600));
    let secret = write(&s.elsewhere, "secret.png", png(1, 1));
    let foreign = write(&s.other, "t2-x.png", png(1, 1));
    let escape = join(&[&app, "escape.png"]);
    sync::symlink(&secret, &escape).unwrap();
    // A relative path is taken from the chat's working directory, as read_file takes it.
    let resolve = async |paths: &[&str]| {
        let inputs: Vec<_> = paths.iter().map(|path| ChatImageInput::from_path(*path)).collect();
        resolve_as(&s.api, ThreadCaller { cwd: app.clone(), ..chat_caller() }, &inputs).await
    };

    let images = resolve(&["logo.png", &pasted, &screenshot]).await.unwrap();
    let seen: Vec<_> = images.iter().map(|i| (i.name.as_str(), i.mime_type, i.width, i.height, i.path.as_deref())).collect();
    assert_eq!(
        seen,
        [
            ("logo.png", ChatImageMimeType::Png, Some(64), Some(64), Some(logo.as_str())),
            ("pasted.webp", ChatImageMimeType::Webp, Some(10), Some(10), None),
            ("screenshot.jpg", ChatImageMimeType::Jpeg, Some(800), Some(600), None),
        ]
    );
    assert_eq!(images[0].bytes, png(64, 64));

    refused(resolve(&[&logo, &secret]).await, "PATH_NOT_ALLOWED", r"^images\[1\]: path is not allowed", "elsewhere");
    refused(resolve(&[&escape]).await, "PATH_NOT_ALLOWED", r"^images\[0\]: ", "a symlink out, after realpath");
    refused(resolve(&[&foreign]).await, "PATH_NOT_ALLOWED", r"^images\[0\]: ", "another chat's attachments");
    refused(resolve(&[&join(&[&s.temp, "gone.png"])]).await, "INVALID_ARGUMENT", r"^images\[0\]: file not found", "gone");
    refused(resolve(&[&join(&[&s.elsewhere, "gone.png"])]).await, "PATH_NOT_ALLOWED", r"^images\[0\]: ", "no probing outside");
}

/// a chat's temp folder set above the appdir still never reaches another chat's attachments
#[rt::test]
async fn a_temp_folder_above_the_appdir_never_reaches_another_chats_attachments() {
    let s = layout();
    s.image_roots(s.root.clone());
    let foreign = write(&s.other, "t2-x.png", png(1, 1));
    let own = write(&s.own, "t1-y.png", png(2, 2));
    refused(resolve_path(&s.api, chat_caller(), &foreign).await, "PATH_NOT_ALLOWED", r"^images\[0\]: ", "another chat's");
    assert_eq!(resolve_path(&s.api, chat_caller(), &own).await.unwrap()[0].width, Some(2));
}

/// before this chat has an attachments folder, another chat's attachments and the pending uploads stay out of reach
#[rt::test]
async fn without_an_attachments_folder_other_attachments_and_pending_uploads_stay_out_of_reach() {
    let s = layout();
    // A chat whose attachments folder was never made, its temp folder set above the appdir.
    s.image_roots(s.root.clone());
    let pending = join(&[&s.root, "daemon", "agent", "pending-attachments"]);
    sync::mkdir(&pending, MkdirOptions::RECURSIVE).unwrap();
    let foreign = write(&s.other, "t2-x.png", png(1, 1));
    let upload = write(&pending, "pending-y.png", png(1, 1));
    let caller = ThreadCaller { thread_id: "t9".into(), ..chat_caller() };
    refused(resolve_path(&s.api, caller.clone(), &foreign).await, "PATH_NOT_ALLOWED", r"^images\[0\]: ", "another chat's");
    refused(resolve_path(&s.api, caller, &upload).await, "PATH_NOT_ALLOWED", r"^images\[0\]: ", "a pending upload");
}

/// an image is one by its bytes and its size: a renamed text file and an oversized image are refused
#[rt::test]
async fn a_renamed_text_file_and_an_oversized_image_are_refused() {
    let s = layout();
    let notes = write(&s.temp, "notes.png", "just text");
    let big = write(&s.temp, "huge.png", png(10, 10));
    sync::truncate(&big, MAX_TURN_IMAGE_BYTES + 1).unwrap();
    let renamed = resolve_chat_images(&*s.api, &chat_caller().into(), &[ChatImageInput::from_path(&notes)], "refs").await;
    refused(renamed, "INVALID_ARGUMENT", r"^refs\[0\]: not a PNG, JPEG, WebP or GIF image", "text");
    refused(resolve_path(&s.api, chat_caller(), &big).await, "INVALID_ARGUMENT", "10 MiB", "oversized");
}

/// attachment:<id> reads only this chat's own stored attachments
#[rt::test]
async fn attachment_refs_read_only_this_chats_own_attachments() {
    let s = layout();
    let stored = [
        ("t1-a-gif", write(&s.own, "t1-a.gif", gif(3, 4))),
        ("t2-b-png", write(&s.other, "t2-b.png", png(1, 1))),
        // A host that resolves an id outside the thread's own directory (its shared pending uploads) is not followed there.
        ("t1-pending-png", write(&s.root, "pending.png", png(1, 1))),
    ];
    s.attachments.borrow_mut().extend(stored.map(|(id, path)| (id.to_owned(), path)));

    let images = resolve_ref(&s.api, "attachment:t1-a-gif").await.unwrap();
    let image = &images[0];
    assert_eq!((image.attachment_id.as_deref(), image.mime_type, image.width), (Some("t1-a-gif"), ChatImageMimeType::Gif, Some(3)));
    refused(resolve_ref(&s.api, "attachment:t2-b-png").await, "INVALID_ARGUMENT", "no attachment", "another chat's");
    refused(resolve_ref(&s.api, "attachment:t1-pending-png").await, "INVALID_ARGUMENT", "no attachment", "pending");
}

fn message(id: &str, attachments: &[(&str, &str)]) -> Value {
    let attachment = |(id, kind): &(&str, &str)| {
        let mime_type = if *kind == "image" { "image/png" } else { "text/plain" };
        json!({ "id": id, "type": kind, "name": format!("{id}.bin"), "mimeType": mime_type, "sizeBytes": 33 })
    };
    json!({
        "kind": "message", "id": id, "role": "user", "text": "", "turnId": null, "streaming": false,
        "createdAt": "2026-11-10T00:00:00.000Z", "updatedAt": "2026-11-10T00:00:00.000Z",
        "attachments": attachments.iter().map(attachment).collect::<Vec<_>>()
    })
}

/// A completed show_image row as the host ingests it (marked, then slimmed).
fn image_row(id: &str, attachment_id: &str) -> Value {
    let text = json!({ "imageRef": { "images": [{ "attachmentId": attachment_id }] } }).to_string();
    let data = json!({ "toolName": "mcp__orquester__show_image", "result": { "type": "tool_result", "content": [{ "type": "text", "text": text }] } });
    let marked = session_tool_marked_data(&data, &["show_image".to_owned()].into());
    json!({
        "kind": "activity", "id": id, "tone": "tool", "activityKind": "tool.completed", "summary": "show_image", "turnId": null, "status": "completed",
        "createdAt": "2026-11-10T00:00:00.000Z", "updatedAt": "2026-11-10T00:00:00.000Z",
        "payload": { "itemType": "mcp_tool_call", "status": "completed", "data": bound_session_tool_data(&marked) }
    })
}

/// recent:N counts this chat's images newest first: pasted ones, shown ones, then older history
#[rt::test]
async fn recent_counts_this_chats_images_newest_first() {
    let s = layout();
    for (id, width) in [("t1-old-png", 1), ("t1-p1-png", 2), ("t1-p2-png", 3), ("t1-shown-png", 4), ("t1-sub-png", 9)] {
        let path = write(&s.own, &format!("{id}.png"), png(width, width));
        s.attachments.borrow_mut().insert(id.to_owned(), path);
    }
    let mut sub = image_row("a2", "t1-sub-png");
    sub["agentId"] = "sub-1".into();
    // TS casts a partial thread; the typed read takes a whole one.
    let mut thread = rt::json::to_value(&orq_mcp_3::mcp::fixtures::snapshot());
    thread["items"] = json!([
        message("m1", &[("t1-p1-png", "image"), ("t1-p2-png", "image")]),
        image_row("a1", "t1-shown-png"),
        message("m2", &[("t1-notes-txt", "file")]),
        sub,
    ]);
    thread["history"] = json!({ "indexed": true, "hasOlder": true, "beforeCursor": "cursor-1", "oldestRetainedOrdinal": 2, "totalTurns": 2 });
    s.api.on(
        DaemonMethod::Get,
        &agent_chat_routes::thread(THREAD),
        DaemonResponse { status: 200, body: json!({ "kind": "snapshot", "thread": thread }) },
    );
    s.api.on_fn(DaemonMethod::Get, &agent_chat_routes::history(THREAD), |call| {
        let before = call.query.as_ref().and_then(|query| query.get("before"));
        Ok(if before.is_some_and(|before| before == "cursor-1") {
            let items = [message("m0", &[("t1-old-png", "image")]), message("m1", &[("t1-p1-png", "image")])];
            let body = json!({ "threadId": THREAD, "turns": [], "checkpoints": [], "seq": 1, "items": items, "page": { "beforeCursor": null } });
            DaemonResponse { status: 200, body }
        } else {
            DaemonResponse { status: 404, body: json!({ "code": "NOT_FOUND", "message": "no such page" }) }
        })
    });
    let resolve = async |refs: &[&str]| {
        let inputs: Vec<_> = refs.iter().map(|r#ref| ChatImageInput::from_ref(*r#ref)).collect();
        resolve_as(&s.api, chat_caller(), &inputs).await
    };
    let widths = async |refs: &[&str]| -> Vec<(String, i64)> {
        resolve(refs).await.unwrap().into_iter().map(|image| (image.attachment_id.unwrap(), image.width.unwrap())).collect()
    };
    let at = |id: &str, width: i64| (id.to_owned(), width);

    assert_eq!(widths(&["recent:1", "recent:2", "recent:3"]).await, [at("t1-shown-png", 4), at("t1-p2-png", 3), at("t1-p1-png", 2)]);
    assert_eq!(widths(&["recent:4"]).await, [at("t1-old-png", 1)]);
    refused(resolve(&["recent:5"]).await, "INVALID_ARGUMENT", r"^images\[0\]: this chat has only 4 images", "past the oldest");
}

/// recent:N never counts the images of a chat whose older history was not all read
#[rt::test]
async fn recent_never_counts_images_of_a_chat_not_read_whole() {
    let s = layout();
    let path = write(&s.own, "t1-new.png", png(2, 2));
    s.attachments.borrow_mut().insert("t1-new-png".into(), path);
    let turn = |id: &str| {
        let turn = &rt::json::to_value(&orq_mcp_3::mcp::fixtures::snapshot())["turns"][0];
        let mut turn = turn.clone();
        turn["turnId"] = id.into();
        turn
    };
    let chat = |indexed: bool, before: Option<&str>, total_turns: i64| {
        let mut thread = rt::json::to_value(&orq_mcp_3::mcp::fixtures::snapshot());
        thread["items"] = json!([message("m9", &[("t1-new-png", "image")])]);
        thread["turns"] = json!([turn("a"), turn("b")]);
        thread["history"] = json!({ "indexed": indexed, "hasOlder": before.is_some(), "beforeCursor": before, "oldestRetainedOrdinal": null, "totalTurns": total_turns });
        let body = json!({ "kind": "snapshot", "thread": thread });
        s.api.on(DaemonMethod::Get, &agent_chat_routes::thread(THREAD), DaemonResponse { status: 200, body });
    };
    let pages = |status: i64, body: Value| s.api.on(DaemonMethod::Get, &agent_chat_routes::history(THREAD), DaemonResponse { status, body });
    let unavailable = async |what: &str| {
        refused(resolve_ref(&s.api, "recent:2").await, "INDEX_UNAVAILABLE", r"^images\[0\]: found 1 image in this chat's latest messages", what);
    };

    // The host's index cannot serve a page, or a block of it.
    chat(true, Some("cursor"), 2);
    pages(503, json!({ "error": { "code": "INDEX_UNAVAILABLE", "message": "rebuilding" } }));
    unavailable("a 503").await;
    assert_eq!(resolve_ref(&s.api, "recent:1").await.unwrap()[0].attachment_id.as_deref(), Some("t1-new-png"));
    pages(200, json!({ "items": [], "page": { "beforeCursor": null } }));
    unavailable("an empty page").await;
    // No index at all, then one that has not caught up with this chat.
    chat(false, None, 0);
    unavailable("no index").await;
    chat(true, None, 1);
    unavailable("an index behind").await;
    // More pages than one call reads.
    chat(true, Some("cursor"), 2);
    pages(200, json!({ "items": [message("m1", &[])], "page": { "beforeCursor": "older" } }));
    let searched = r"^images\[0\]: found 1 image in the part of this chat that was searched";
    refused(resolve_ref(&s.api, "recent:2").await, "INVALID_ARGUMENT", searched, "the page limit");
}

/// Not in the TS suite: TS tells an attachment by its `type` alone, so a row an older host wrote without a size still counts.
#[rt::test]
async fn recent_counts_an_image_attachment_that_misses_a_field() {
    let s = layout();
    let path = write(&s.own, "t1-a.png", png(7, 7));
    s.attachments.borrow_mut().insert("t1-a-png".into(), path);
    let mut row = message("m1", &[("t1-a-png", "image")]);
    rt::json::delete(row["attachments"][0].as_object_mut().unwrap(), "sizeBytes");
    let mut thread = rt::json::to_value(&orq_mcp_3::mcp::fixtures::snapshot());
    thread["items"] = json!([row]);
    let body = json!({ "kind": "snapshot", "thread": thread });
    s.api.on(DaemonMethod::Get, &agent_chat_routes::thread(THREAD), DaemonResponse { status: 200, body });
    let images = resolve_ref(&s.api, "recent:1").await.unwrap();
    assert_eq!((images[0].attachment_id.as_deref(), images[0].name.as_str()), (Some("t1-a-png"), "t1-a-png.png"));
}

/// in a box chat a path is the box's, read there under the same image checks
#[rt::test]
async fn in_a_box_chat_a_path_is_the_boxs() {
    let api = FakeDaemonApi::new();
    let asked: Rc<RefCell<Vec<i64>>> = Rc::default();
    let log = asked.clone();
    api.optional.borrow_mut().box_read_chat_file = Some(Rc::new(move |path, max_bytes, _| {
        log.borrow_mut().push(max_bytes);
        let bytes = match path.as_str() {
            "/tmp/shot.png" => Ok(png(5, 6)),
            "/tmp/notes.png" => Ok(b"text".to_vec()),
            _ => Err(DaemonRefusal::new("NOT_FOUND", "file not found.")),
        };
        Box::pin(async move { Ok(bytes.map(|bytes| BoxChatFile { bytes: bytes.into() })) })
    }));
    let caller = ThreadCaller { project_box_id: Some("box-1".into()), ..chat_caller() };
    let images = resolve_path(&api, caller.clone(), "/tmp/shot.png").await.unwrap();
    assert_eq!((images[0].name.as_str(), images[0].width, images[0].path.as_deref()), ("shot.png", Some(5), None));
    refused(resolve_path(&api, caller.clone(), "/tmp/notes.png").await, "INVALID_ARGUMENT", "not a PNG", "text");
    refused(resolve_path(&api, caller, "/tmp/gone.png").await, "INVALID_ARGUMENT", "file not found", "gone");
    assert_eq!(*asked.borrow(), [MAX_TURN_IMAGE_BYTES; 3]);
}

/// an input names exactly one image source, and a ref is recent:N or attachment:<id>
#[rt::test]
async fn an_input_names_exactly_one_image_source() {
    let s = layout();
    let both = ChatImageInput { path: Some("a.png".into()), r#ref: Some("recent:1".into()) };
    for input in [ChatImageInput::default(), both, ChatImageInput::from_ref("/tmp/a.png")] {
        let what = format!("{input:?}");
        refused(resolve_as(&s.api, chat_caller(), &[input]).await, "INVALID_ARGUMENT", r"^images\[0\]: ", &what);
    }
}
