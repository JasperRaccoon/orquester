//! Port of apps/daemon/src/composer-drafts.ts
//!
//! Each chat's unsent composer draft, shared by every client (the api package's `composer_drafts` has the protocol).
use crate::broadcaster::EventPublisher;
use fastify::Fastify;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    COMPOSER_DRAFT_CHANGED, COMPOSER_DRAFT_CONFLICT, COMPOSER_DRAFT_ITEMS_MAX, COMPOSER_DRAFT_TEXT_MAX, COMPOSER_DRAFTS_CHANNEL,
    ComposerDraftConflict, ComposerDraftQuote, ComposerDraftRecord, ComposerDraftsResponse, PutComposerDraftRequest, composer_draft_routes,
};
use orq_config_3::config_pkg::parse_composer_drafts_file;
use orq_root_1::tolerant_json_store::TolerantJsonStore;
use rt::console::Logger;
use rt::events::Emitter;
use rt::json::{self, Map, Value};
use rt::{Promise, date, time};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use zod::z;

/// Past this many drafts the oldest go, the cleared ones first.
const DRAFTS_MAX: usize = 500;

zod::schema! {
    static PUT_SCHEMA = z::object([
        ("base", z::number().int().nonnegative()),
        ("clientId", z::string().max(100)),
        ("text", z::string().max(COMPOSER_DRAFT_TEXT_MAX)),
        (
            "attachments",
            z::array(
                z::object([("type", z::enum_(["image", "file", "unknown"])), ("id", z::string().min(1)), ("name", z::string())]).passthrough(),
            )
            .max(COMPOSER_DRAFT_ITEMS_MAX),
        ),
        ("quotes", z::array(z::object([("id", z::string().min(1)), ("text", z::string())])).max(COMPOSER_DRAFT_ITEMS_MAX)),
    ]);
}

fn is_empty(draft: &ComposerDraftRecord) -> bool {
    draft.text.is_empty() && draft.attachments.is_empty() && draft.quotes.is_empty()
}

/// A draft's content, for comparison: its JSON, as key order and a number's spelling count.
fn content_of(text: &str, attachments: &[Value], quotes: &[ComposerDraftQuote]) -> String {
    json::stringify(&(text, attachments, quotes))
}

#[derive(Default)]
struct Drafts {
    /// By session id, in the order of the last writes.
    drafts: IndexMap<String, ComposerDraftRecord>,
    rejected: Vec<Value>,
    extra: Map<String, Value>,
}

/// The drafts, mirrored to `composer-drafts.json`. Shared as `Rc<ComposerDraftsService>`.
pub struct ComposerDraftsService {
    base: Rc<TolerantJsonStore>,
    state: Rc<RefCell<Drafts>>,
    /// The highest revision given out: a draft deleted and written again never repeats one.
    revision: Cell<i64>,
    /// TS's `lifecycle` "changed": the draft as it is now.
    pub changed: Emitter<ComposerDraftRecord>,
}

impl ComposerDraftsService {
    /// `logger`: `console` when `None`.
    pub fn new(file: String, logger: Option<Rc<dyn Logger>>) -> Rc<Self> {
        Rc::new(Self {
            base: TolerantJsonStore::new(file, logger, "composer drafts"),
            state: Rc::default(),
            revision: Cell::new(0),
            changed: Emitter::default(),
        })
    }

    /// Read the file. Never fails; one that cannot be read leaves the drafts in memory only for this run.
    pub async fn load(&self) {
        let accept = |value: &Value| {
            let file = parse_composer_drafts_file(value)?;
            let highest = file.drafts.iter().map(|draft| draft.revision).max().unwrap_or(0);
            self.revision.set(self.revision.get().max(highest));
            let drafts = file.drafts.into_iter().map(|draft| (draft.session_id.clone(), draft)).collect();
            self.state.replace(Drafts { drafts, rejected: file.rejected, extra: file.extra });
            Ok(())
        };
        self.base.read(accept, || drop(self.state.take())).await;
    }

    pub fn list(&self) -> Vec<ComposerDraftRecord> {
        self.state.borrow().drafts.values().cloned().collect()
    }

    pub fn get(&self, session_id: &str) -> ComposerDraftRecord {
        let held = self.state.borrow().drafts.get(session_id).cloned();
        held.unwrap_or_else(|| ComposerDraftRecord { session_id: session_id.to_owned(), updated_at: date::iso(0), ..Default::default() })
    }

    /// Writes over revision `base`, and answers the draft; `None` when the daemon's is another one by now.
    pub fn put(&self, session_id: &str, draft: PutComposerDraftRequest) -> Option<ComposerDraftRecord> {
        let PutComposerDraftRequest { content, base, client_id } = draft;
        let current = self.get(session_id);
        // A repeated write (its answer was lost) finds itself.
        if content_of(&current.text, &current.attachments, &current.quotes) == content_of(&content.text, &content.attachments, &content.quotes) {
            return Some(current);
        }
        if base != current.revision {
            return None;
        }
        self.revision.set(time::now_ms().max(self.revision.get().saturating_add(1)));
        let written = ComposerDraftRecord {
            session_id: session_id.to_owned(),
            revision: self.revision.get(),
            text: content.text,
            attachments: content.attachments,
            quotes: content.quotes,
            updated_at: date::now_iso(),
            client_id,
            extra: Map::new(),
        };
        {
            let drafts = &mut self.state.borrow_mut().drafts;
            // Removed first: the map keeps the order of the last writes.
            drafts.shift_remove(session_id);
            drafts.insert(session_id.to_owned(), written);
            if drafts.len() > DRAFTS_MAX {
                drafts.shift_remove_index(drafts.values().position(is_empty).unwrap_or(0));
            }
        }
        self.save();
        let draft = self.get(session_id);
        self.changed.emit(&draft);
        Some(draft)
    }

    /// A closed chat's draft goes with it.
    pub fn delete(&self, session_id: &str) {
        let removed = self.state.borrow_mut().drafts.shift_remove(session_id);
        if removed.is_some() {
            self.save();
        }
    }

    /// Resolves once every queued write has run.
    pub fn flush(&self) -> Promise<()> {
        self.base.flush()
    }

    fn save(&self) {
        let state = self.state.clone();
        let serialize = move || {
            let state = state.borrow();
            let drafts: Value = state.drafts.values().map(json::to_value).chain(state.rejected.iter().cloned()).collect();
            let mut file = Map::from_iter([("version".to_owned(), json!(1)), ("drafts".to_owned(), drafts)]);
            file.extend(state.extra.clone());
            file
        };
        self.base.queue_write(serialize).detach();
    }
}

pub fn publish_composer_draft_events(service: &ComposerDraftsService, broadcaster: Rc<dyn EventPublisher>) {
    service.changed.on(move |draft| broadcaster.publish(COMPOSER_DRAFTS_CHANNEL, COMPOSER_DRAFT_CHANGED, json::to_value(draft)));
}

/// What [`register_composer_draft_routes`] needs.
pub struct ComposerDraftRouteDeps {
    pub service: Rc<ComposerDraftsService>,
    pub is_chat_session: Rc<dyn Fn(&str) -> bool>,
}

/// On both transports, like /api/todos.
pub fn register_composer_draft_routes(app: &Fastify, deps: ComposerDraftRouteDeps) {
    let ComposerDraftRouteDeps { service, is_chat_session } = deps;
    let listed = service.clone();
    app.get(composer_draft_routes::LIST, move |_, reply| {
        let drafts = listed.list();
        async move { reply.send_json(&ComposerDraftsResponse { drafts }) }
    });

    app.put("/api/composer-drafts/:sessionId", move |request, reply| {
        let (service, is_chat_session) = (service.clone(), is_chat_session.clone());
        async move {
            let session_id = request.param("sessionId");
            if !is_chat_session(session_id) {
                return reply.code(404).send(json!({ "code": "THREAD_NOT_FOUND", "message": "No chat session with that id." }));
            }
            let Ok(body) = PUT_SCHEMA.safe_parse_as::<PutComposerDraftRequest>(&request.body_value().unwrap_or_default()) else {
                let message = "Not a composer draft, or too long to share between devices.";
                return reply.code(400).send(json!({ "code": "INVALID_REQUEST", "message": message }));
            };
            if let Some(draft) = service.put(session_id, body) {
                return reply.send_json(&draft);
            }
            reply.code(409).send_json(&ComposerDraftConflict {
                code: COMPOSER_DRAFT_CONFLICT.to_owned(),
                message: "Another device changed this draft.".to_owned(),
                current: service.get(session_id),
            })
        }
    });
}

#[cfg(test)]
#[path = "composer_drafts_test.rs"]
mod composer_drafts_test;
