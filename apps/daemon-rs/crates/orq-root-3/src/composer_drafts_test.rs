//! Port of apps/daemon/src/composer-drafts.test.ts
use super::{ComposerDraftRouteDeps, ComposerDraftsService, publish_composer_draft_events, register_composer_draft_routes};
use crate::broadcaster::EventPublisher;
use fastify::{Fastify, FastifyOptions, Inject};
use orq_api_5::api_pkg::{COMPOSER_DRAFT_CHANGED, ComposerDraftContent, PutComposerDraftRequest, composer_draft_routes};
use rt::console::silent;
use rt::fs;
use rt::json::{self, Value};
use rt::testing::{TempDir, temp_dir};
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

/// The drafts announced so far.
#[derive(Default)]
struct Events(RefCell<Vec<Value>>);
impl EventPublisher for Events {
    fn publish(&self, _channel: &str, r#type: &str, payload: Value) {
        if r#type == COMPOSER_DRAFT_CHANGED {
            self.0.borrow_mut().push(payload);
        }
    }
}

struct Harness {
    file: String,
    service: Rc<ComposerDraftsService>,
    events: Rc<Events>,
    app: Fastify,
    _root: TempDir,
}
impl Harness {
    async fn new() -> Self {
        let root = temp_dir("orquester-composer-drafts-");
        let file = root.join("composer-drafts.json");
        let service = loaded(&file).await;
        let events = Rc::new(Events::default());
        publish_composer_draft_events(&service, events.clone());
        let app = Fastify::new(FastifyOptions::default());
        register_composer_draft_routes(&app, ComposerDraftRouteDeps { service: service.clone(), is_chat_session: Rc::new(|id| id == "chat") });
        Self { file, service, events, app, _root: root }
    }
    /// PUTs an empty draft of "pc" over revision 0, with the keys of `body` over it: the status and the answer.
    async fn put(&self, session: &str, body: Value) -> (i64, Value) {
        let mut payload = json!({ "base": 0, "clientId": "pc", "text": "", "attachments": [], "quotes": [] });
        payload.as_object_mut().unwrap().extend(body.as_object().unwrap().clone());
        let answer = self.app.inject(Inject::put(composer_draft_routes::draft(session)).payload(payload)).await.unwrap();
        (answer.status_code, answer.json().unwrap())
    }
    async fn list(&self) -> Value {
        self.app.inject(composer_draft_routes::LIST).await.unwrap().json().unwrap()["drafts"].clone()
    }
    async fn close(self) {
        self.service.flush().await;
        self.app.close().await.unwrap();
    }
}

async fn loaded(file: &str) -> Rc<ComposerDraftsService> {
    let service = ComposerDraftsService::new(file.to_owned(), Some(silent()));
    service.load().await;
    service
}

fn revision(draft: &Value) -> i64 {
    draft["revision"].as_i64().unwrap()
}

/// a draft written on one device is read, announced and kept with its files for the others
#[rt::test]
async fn a_draft_is_read_announced_and_kept_with_its_files() {
    let h = Harness::new().await;
    let image = json!({ "type": "image", "id": "att-1", "name": "shot.png", "mimeType": "image/png", "sizeBytes": 3, "path": "/t/shot.png" });
    let (status, saved) = h.put("chat", json!({ "text": "[Image #1] fix", "attachments": [image], "quotes": [{ "id": "q", "text": "that" }] })).await;
    assert_eq!(status, 200);
    assert!(revision(&saved) > 0);
    assert_eq!(saved["attachments"], json!([image]));
    assert_eq!(h.list().await, json!([saved]));
    assert_eq!(*h.events.0.borrow(), std::slice::from_ref(&saved));

    h.service.flush().await;
    let restarted = loaded(&h.file).await;
    assert_eq!(json::to_value(&restarted.list()), json!([saved]));
    h.close().await;
}

/// a write over an older revision is refused with the draft as it is
#[rt::test]
async fn a_write_over_an_older_revision_is_refused() {
    let h = Harness::new().await;
    let (_, first) = h.put("chat", json!({ "text": "one" })).await;
    let again = json!({ "text": "one two", "base": revision(&first), "clientId": "phone" });
    let second = h.put("chat", again.clone()).await;
    assert!(revision(&second.1) > revision(&first));
    let (status, late) = h.put("chat", json!({ "text": "one three", "base": revision(&first) })).await;
    assert_eq!(status, 409);
    assert_eq!(late["current"], second.1);
    // The same write again (its answer was lost) is no conflict.
    assert_eq!(h.put("chat", again).await, second);
    h.close().await;
}

/// a cleared draft stays, empty, so the other devices learn it; a closed chat's goes
#[rt::test]
async fn a_cleared_draft_stays_empty_and_a_closed_chats_goes() {
    let h = Harness::new().await;
    let (_, first) = h.put("chat", json!({ "text": "sent" })).await;
    let (_, cleared) = h.put("chat", json!({ "base": revision(&first) })).await;
    let listed = h.list().await;
    let listed: Vec<_> = listed.as_array().unwrap().iter().map(|draft| (draft["text"].as_str().unwrap(), revision(draft))).collect();
    assert_eq!(listed, [("", revision(&cleared))]);
    h.service.delete("chat");
    assert_eq!(h.list().await, json!([]));
    let (_, again) = h.put("chat", json!({ "text": "again" })).await;
    assert!(revision(&again) > revision(&cleared));
    h.close().await;
}

/// a chat that is not there and a body that is no draft are refused
#[rt::test]
async fn an_unknown_chat_and_a_body_that_is_no_draft_are_refused() {
    let h = Harness::new().await;
    assert_eq!(h.put("gone", json!({ "text": "x" })).await.0, 404);
    assert_eq!(h.put("chat", json!({ "text": 5 })).await.0, 400);
    assert_eq!(h.put("chat", json!({ "attachments": [{ "id": "x" }] })).await.0, 400);
    assert_eq!(h.list().await, json!([]));
    h.close().await;
}

/// what this build cannot read in the file is written back
#[rt::test]
async fn what_this_build_cannot_read_is_written_back() {
    let root = temp_dir("orquester-composer-drafts-");
    let file = root.join("composer-drafts.json");
    let odd = json!({ "sessionId": "future", "shape": 2 });
    fs::write_file(&file, json::stringify(&json!({ "version": 1, "drafts": [odd], "later": true }))).await.unwrap();
    let service = loaded(&file).await;
    let content = ComposerDraftContent { text: "x".into(), ..Default::default() };
    service.put("chat", PutComposerDraftRequest { content, base: 0, client_id: "pc".into() });
    service.flush().await;
    let written = json::parse(&fs::read_file_to_string(&file).await.unwrap()).unwrap();
    assert_eq!(written["drafts"][1], odd);
    assert_eq!(written["later"], json!(true));
}
