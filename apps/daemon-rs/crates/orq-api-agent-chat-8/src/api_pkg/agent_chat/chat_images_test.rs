//! Port of packages/api/src/agent-chat/chat-images.test.ts: the reference reader on a tool row (slimmed or not), Codex's
//! `image_generation` item, and the image sources an agent names.
use super::*;
use indexmap::IndexSet;
use orq_api_1::api_pkg::agent_chat::session_tools::{bound_session_tool_data, session_tool_marked_data};
use serde_json::json;

const IMAGE_ID: &str = "thread_1-0f8e4c1a-1111-4222-8333-944445555666-png";

fn reference() -> Value {
    json!({ "title": "Before / after", "images": [{ "attachmentId": IMAGE_ID, "mimeType": "image/png", "width": 1024, "height": 768, "caption": "after" }] })
}
fn claude_row(tool: &str, result: Value) -> Value {
    json!({
        "itemType": "mcp_tool_call",
        "status": "completed",
        "data": {
            "toolName": format!("mcp__orquester__{tool}"),
            "result": { "type": "tool_result", "tool_use_id": "toolu_1", "content": [{ "type": "text", "text": rt::json::stringify(&result) }] }
        }
    })
}
fn ingested(mut row: Value) -> Value {
    let registered: IndexSet<String> = ["show_image", "generate_image", "html_render"].map(str::to_owned).into();
    row["data"] = bound_session_tool_data(&session_tool_marked_data(&row["data"], &registered)).into_owned();
    row
}
fn read(payload: &Value) -> Option<Value> {
    image_tool_reference_of_activity_payload(payload).map(|found| rt::json::to_value(&found))
}

/// a show_image row's images read back, from the result and after the slimming
#[test]
fn a_show_image_rows_images_read_back() {
    let row = ingested(claude_row("show_image", json!({ "imageRef": reference(), "attachments": [IMAGE_ID] })));
    assert_eq!(read(&row), Some(reference()));
}

/// an unmarked row, another session tool, or a user's same-named server shows no image
#[test]
fn only_a_marked_image_tool_shows_an_image() {
    assert_eq!(read(&claude_row("show_image", json!({ "imageRef": reference() }))), None);
    assert_eq!(read(&ingested(claude_row("html_render", json!({ "imageRef": reference() })))), None);
    let mut other = claude_row("show_image", json!({ "imageRef": reference() }));
    other["data"] = json!({ "toolName": "mcp__other__show_image", "result": { "content": rt::json::stringify(&json!({ "imageRef": reference() })) } });
    assert_eq!(read(&ingested(other)), None);
}

/// a Codex image_generation item carries its images on data.imageRef
#[test]
fn a_codex_item_carries_its_images() {
    assert_eq!(read(&json!({ "itemType": "image_generation", "data": { "imageRef": reference() } })), Some(reference()));
    assert_eq!(read(&json!({ "itemType": "unknown", "data": { "imageRef": reference() } })), None);
}

/// an image whose id is a path is dropped, and a reference with none left is none
#[test]
fn an_image_whose_id_is_a_path_is_dropped() {
    assert_eq!(read_image_tool_reference(&json!({ "images": [{ "attachmentId": "../../etc/passwd" }, { "attachmentId": "a/b" }] })), None);
    let kept = read_image_tool_reference(&json!({ "images": [{ "attachmentId": "x/y" }, { "attachmentId": IMAGE_ID }] })).unwrap();
    assert_eq!(rt::json::to_value(&kept), json!({ "images": [{ "attachmentId": IMAGE_ID }] }));
}

/// a long image title is cut before an emoji, never through it
#[test]
fn a_long_image_title_is_cut_before_an_emoji() {
    let head = "x".repeat(IMAGE_TITLE_MAX_LENGTH - 2);
    let read = read_image_tool_reference(&json!({ "title": format!("{head}🙂 more text"), "images": [{ "attachmentId": IMAGE_ID }] })).unwrap();
    assert_eq!(read.title, Some(format!("{head}…")));
}

/// recent:N and attachment:<id> parse; paths and out-of-range values do not
#[test]
fn image_sources_parse() {
    assert_eq!(parse_chat_image_source("recent:1"), Some(ChatImageSource::Recent { n: 1 }));
    assert_eq!(parse_chat_image_source(&format!("attachment:{IMAGE_ID}")), Some(ChatImageSource::Attachment { attachment_id: IMAGE_ID.to_owned() }));
    // TS also passes `3`: the callers' `as_str()` refuses what is no string.
    for value in ["recent:0", "recent:51", "attachment:../x", "attachment:", "/tmp/shot.png", "assets/a.png"] {
        assert_eq!(parse_chat_image_source(value), None, "{value}");
    }
}

/// Not in the TS suite: a reference over the row's bound loses its texts, then its paths from the last image on, and is
/// written in the key order TS rebuilds it in (`title` first, a caption after its path).
#[test]
fn a_reference_over_the_bound_is_shortened() {
    let make = |caption: usize, path: usize| ImageToolReference {
        images: vec![ChatImageReference { attachment_id: "a".to_owned(), caption: Some("🙂".repeat(caption)), path: Some("p".repeat(path)), ..Default::default() }; 6],
        title: Some("t".to_owned()),
        ..Default::default()
    };
    let small = make(1, 1);
    let kept = bound_image_tool_reference(small.clone());
    assert_eq!(kept, small);
    assert!(rt::json::stringify(&kept).starts_with(r#"{"images":[{"attachmentId":"a","caption":"🙂","path":"p"}"#));

    let shortened = bound_image_tool_reference(make(300, 10));
    let text = rt::json::stringify(&shortened);
    assert!(text.len() <= SESSION_TOOL_REFERENCE_MAX_BYTES);
    let caption = format!("{}…", "🙂".repeat(99));
    assert!(text.starts_with(&format!(r#"{{"title":"t","images":[{{"attachmentId":"a","path":"pppppppppp","caption":"{caption}"}},"#)), "{text}");

    let pathless = bound_image_tool_reference(make(300, 1024));
    assert_eq!((pathless.title.as_deref(), pathless.images.len()), (None, 6));
    assert_eq!(pathless.images.iter().map(|image| (image.path.is_some(), image.caption.is_some())).collect::<Vec<_>>(), [(true, false), (true, false), (true, false), (false, false), (false, false), (false, false)]);
}
