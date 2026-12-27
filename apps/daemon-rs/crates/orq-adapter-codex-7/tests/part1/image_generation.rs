//! Port of apps/daemon/src/agent-host/adapters/codex/image-generation.test.ts
//!
//! Codex's own image tool (design 2026-11-10 §9.4), against the scripted mock peer: a completed `imageGeneration` item's picture is stored as a
//! thread attachment and its row carries only the reference; a failed item is a failed row that says why.
//!
//! The item frames are observed-shape, built from the generated binding (`_generated/protocol/ImageGenerationItem.ts`) with a tiny valid PNG: no
//! capture of the tool is committed (fixtures README observation 26).
use crate::support::{Cleanups, Rig, agent_message, find, rig};
use orq_adapter_codex_7::agent_host::adapters::codex::testing::MockConfig;
use orq_agent_host_boxes_1::agent_host::adapter::{AttachmentEncoding, StoreAttachmentInput};
use orq_api_agent_chat_13::api_pkg::agent_chat::image_tool_reference_of_activity_payload;
use rt::json;
use serde_json::{Value, json};
use std::rc::Rc;

const STORED_ID: &str = "thread_1-0f8fad5b-d9cb-469f-a165-70867728950e-png";
/// A valid 1×1 PNG.
const PNG_BASE64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";

fn image_rig(cleanups: &mut Cleanups) -> Rc<Rig> {
    rig(cleanups, MockConfig::turns([]), STORED_ID, |_| {})
}

fn image_item(overrides: Value) -> Value {
    let mut item = json!({
        "type": "imageGeneration", "id": "ig-1", "status": "completed", "revisedPrompt": "A red fox in the snow", "result": PNG_BASE64, "failure": null
    });
    json::spread(item.as_object_mut().unwrap(), &overrides);
    item
}

/// stores a completed image as an attachment and writes only its reference, ahead of what came after
#[rt::test]
async fn stores_a_completed_image_and_writes_only_its_reference() {
    let mut cleanups = Cleanups::default();
    let r = image_rig(&mut cleanups);
    r.session.start().await.unwrap();
    let thread_id = r.codex_thread();
    let started = image_item(json!({ "status": "in_progress", "result": "" }));
    r.notify("item/started", json!({ "item": started, "threadId": thread_id, "turnId": "t", "startedAtMs": 1 })).await;
    r.notify("item/completed", json!({ "item": image_item(json!({})), "threadId": thread_id, "turnId": "t", "completedAtMs": 2 })).await;
    let after = agent_message("msg-after", "here it is");
    r.notify("item/completed", json!({ "item": after, "threadId": thread_id, "turnId": "t", "completedAtMs": 3 })).await;
    r.completed("msg-after").await;
    let events = r.seen();

    let started = &events[find(&events, "item.started", "ig-1").unwrap()]["payload"];
    assert_eq!(started["itemType"], "image_generation");
    assert_eq!(started["status"], "inProgress");
    assert_eq!(image_tool_reference_of_activity_payload(started), None, "no image while it is generating");

    let expected = StoreAttachmentInput {
        name: "codex-image.png".to_owned(),
        mime_type: "image/png".to_owned(),
        bytes: PNG_BASE64.to_owned(),
        encoding: Some(AttachmentEncoding::Base64),
    };
    assert_eq!(*r.stored.borrow(), [("thread-1".to_owned(), expected)], "stored once");

    let index = find(&events, "item.completed", "ig-1").unwrap();
    let completed = &events[index]["payload"];
    assert_eq!(completed["status"], "completed");
    assert_eq!(
        json::to_value(&image_tool_reference_of_activity_payload(completed)),
        json!({
            "images": [{ "attachmentId": STORED_ID, "mimeType": "image/png", "width": 1, "height": 1, "caption": "A red fox in the snow" }],
            "revisedPrompt": "A red fox in the snow"
        })
    );
    assert!(!json::stringify(completed).contains(&PNG_BASE64[..40]), "no image bytes in the event");
    assert!(index < find(&events, "item.completed", "msg-after").unwrap(), "the image row keeps its place before the later frame");
    cleanups.run().await;
}

/// a failed or empty image is a failed row that says why, and nothing is stored
#[rt::test]
async fn a_failed_or_empty_image_is_a_failed_row_that_says_why() {
    let mut cleanups = Cleanups::default();
    let r = image_rig(&mut cleanups);
    r.session.start().await.unwrap();
    let thread_id = r.codex_thread();
    let failure = json!({ "type": "usageLimitExceeded", "limitId": "codex", "resetsAt": 1_800_000_000 });
    let limited = image_item(json!({ "id": "ig-limit", "status": "failed", "result": "", "failure": failure }));
    r.notify("item/completed", json!({ "item": limited, "threadId": thread_id, "turnId": "t", "completedAtMs": 1 })).await;
    let empty = image_item(json!({ "id": "ig-empty", "result": "" }));
    r.notify("item/completed", json!({ "item": empty, "threadId": thread_id, "turnId": "t", "completedAtMs": 2 })).await;
    let empty = r.completed("ig-empty").await["payload"].clone();
    let events = r.seen();

    let limited = &events[find(&events, "item.completed", "ig-limit").unwrap()]["payload"];
    assert_eq!(limited["itemType"], "image_generation");
    assert_eq!(limited["status"], "failed");
    assert_eq!(limited["detail"], "Codex image generation failed: usage limit reached; it resets at 2027-01-15T08:00:00.000Z");

    assert_eq!(empty["status"], "failed");
    assert_eq!(empty["detail"], "Codex image generation returned no image");
    assert_eq!(image_tool_reference_of_activity_payload(&empty), None);
    assert!(r.stored.borrow().is_empty());
    cleanups.run().await;
}
