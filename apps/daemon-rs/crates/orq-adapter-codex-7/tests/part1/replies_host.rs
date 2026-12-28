//! What `replies.rs` runs on (the top of apps/daemon/src/agent-chat/replies.test.ts): a fake host behind the daemon's own routes (`DaemonApi`),
//! and the world over it, the real delivery queue (`LineageService`) and the real `ReplyRouter`.
//!
//! `/turn` appends the events a real host does (`thread.message-sent`, `thread.turn-start-requested` under the command id), keeps receipts (a repeat
//! replays its seq), and the thread read answers a snapshot or, with `after`, the events since.
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_agent_chat_1::agent_chat::lineage::{EnqueueOutcome, LineageService, LineageServiceOptions, LineageSessions};
use orq_agent_chat_6::agent_chat::replies::{DeliveryQueue, ReplyRouter, ReplyRouterOptions, ReplyTimer, ReplyWaitOptions};
use orq_api_5::api_pkg::{EventMessage, SessionSummary};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentPrincipal, CallerPrincipal, HtmlRenderReference, ReplySubscriptionReleaseResponse, ReplySubscriptionResponse, ReplyWaitResponse,
    STOP_CASCADED_ACTIVITY_KIND, parse_thread_message,
};
use orq_config_3::config_pkg::MergeOutboxEntry;
use orq_contracts_1::mcp::daemon_api_contract::{
    DaemonApi, DaemonEventListener, DaemonMethod, DaemonOutcome, DaemonRefusal, DaemonRequestOptions, DaemonResponse, HtmlPreview, HtmlPreviewRequest,
    HtmlRenderPublishRequest, UploadAttachmentMeta, UploadAttachmentResponse,
};
use orq_mcp_3::mcp::testing::head_from_thread_read;
use rt::date::Date;
use rt::events::Subscription;
use rt::fs::sync;
use rt::stream::Readable;
use rt::testing::{FileCallHoldGuard, TempDir, hold_file_calls, temp_dir};
use rt::{Deferred, Error, LocalBoxFuture, Promise, Result, json, path};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

// The fake host

#[derive(Default)]
pub struct FakeThread {
    pub seq: i64,
    pub turns: Vec<Value>,
    pub items: Vec<Value>,
    pub events: Vec<Value>,
    pub asking: bool,
    /// Questions the thread asks its user, by request id (what `agentChat.pending` announces).
    pub questions: Vec<(String, String)>,
    /// Turns below the snapshot's retained window, served by `GET …/history` only.
    pub archived: Vec<Value>,
}
impl FakeThread {
    fn active(&mut self) -> Option<&mut Value> {
        self.turns.iter_mut().find(|turn| turn["state"] == "running" || turn["state"] == "pending")
    }
    fn active_id(&mut self) -> Value {
        self.active().map(|turn| turn["turnId"].clone()).unwrap_or_default()
    }
}

/// A turn as the snapshot carries it.
pub fn turn(turn_id: &str, state: &str, at: &str) -> Value {
    let completed_at = (state != "running").then_some(at);
    json!({
        "turnId": turn_id, "state": state, "turnCount": null, "requestedAt": at, "startedAt": at, "completedAt": completed_at, "assistantMessageId": null
    })
}
/// A finished message.
pub fn message(id: &str, role: &str, text: &Value, turn_id: &Value) -> Value {
    json!({ "kind": "message", "id": id, "role": role, "text": text, "turnId": turn_id, "streaming": false, "createdAt": "t", "updatedAt": "t" })
}

#[derive(Clone, Debug)]
pub struct Post {
    pub session_id: String,
    pub body: Value,
}

/// A chat tab, with `extra` merged over it.
pub fn summary(id: &str, extra: Value) -> SessionSummary {
    let title = match id {
        "req" => "Implement auth",
        "tgt" => "Codex review",
        _ => id,
    };
    let project = if id == "tgt" { "/w/jaspersito/orquester-3" } else { "/w/jaspersito/orquester" };
    let mut tab = json!({
        "id": id, "kind": "agent-chat", "refId": "claude", "title": title, "projectPath": project, "cwd": "/w", "cols": 0, "rows": 0,
        "status": "running", "order": 0, "createdAt": "2026-10-15T00:00:00.000Z"
    });
    json::spread(tab.as_object_mut().unwrap(), &extra);
    json::from_value(tab).unwrap()
}

/// What a test puts in front of [`Host::request`] (TS replaces `api.request`): `None` lets the request through.
pub type Intercept = Rc<dyn Fn(DaemonMethod, &str, &DaemonRequestOptions) -> LocalBoxFuture<'static, Option<DaemonResponse>>>;

#[derive(Default)]
pub struct Host {
    pub sessions: RefCell<IndexMap<String, SessionSummary>>,
    pub threads: RefCell<HashMap<String, FakeThread>>,
    pub posts: RefCell<Vec<Post>>,
    pub interrupts: RefCell<Vec<Post>>,
    receipts: RefCell<HashMap<String, DaemonResponse>>,
    listeners: Rc<RefCell<IndexMap<u64, DaemonEventListener>>>,
    listener_ids: Cell<u64>,
    ids: Cell<u64>,
    /// Called on every accepted `/turn` before it lands (assert what is on disk then).
    before_post: RefCell<Option<Rc<dyn Fn(&Post)>>>,
    /// Called on every head read, before it is answered (a stop landing mid-hand-off).
    before_head_read: RefCell<Option<Rc<dyn Fn(&str)>>>,
    pub intercept: RefCell<Option<Intercept>>,
    /// The next post's refusal, once.
    refuse_next: RefCell<Option<DaemonResponse>>,
    /// Sessions whose user starts a turn just before the next post lands (the idle-check race).
    race_on_next_post: RefCell<IndexSet<String>>,
    /// Full thread reads (snapshots) per session.
    snapshot_reads: RefCell<HashMap<String, usize>>,
    head_reads: RefCell<HashMap<String, usize>>,
    /// History pages read.
    history_reads: Cell<usize>,
    /// The index never reaches turn 1.
    endless: Cell<bool>,
}

fn answer(status: i64, body: Value) -> DaemonResponse {
    DaemonResponse { status, body }
}
/// `{ error: { code, message } }` at this status.
pub fn refusal(status: i64, code: &str, message: &str) -> DaemonResponse {
    answer(status, json!({ "error": { "code": code, "message": message } }))
}

impl Host {
    /// The host with its two chats: `req`, the requester, and `tgt`, the target.
    pub fn new() -> Rc<Self> {
        let host: Rc<Self> = Rc::default();
        for id in ["req", "tgt"] {
            host.set_session(id, json!({}));
        }
        host
    }
    pub fn set_session(&self, id: &str, extra: Value) {
        self.sessions.borrow_mut().insert(id.to_owned(), summary(id, extra));
    }
    /// Reads or changes the thread, made when there is none.
    pub fn thread<T>(&self, id: &str, f: impl FnOnce(&mut FakeThread) -> T) -> T {
        f(self.threads.borrow_mut().entry(id.to_owned()).or_insert_with(|| FakeThread { seq: 1, ..Default::default() }))
    }
    fn snapshot_of(&self, id: &str) -> Value {
        self.thread(id, |t| {
            let running = t.active_id();
            let mut user_inputs = if t.asking { vec![json!({ "requestId": "q1" })] } else { Vec::new() };
            user_inputs.extend(t.questions.iter().map(|(request_id, question)| {
                let question = json!({ "id": "answer", "header": "Question", "question": question, "options": [] });
                json!({ "requestId": request_id, "createdAt": "t", "dismissible": false, "questions": [question] })
            }));
            let status = if running.is_null() { "ready" } else { "running" };
            let mut snapshot = json!({
                "head": {
                    "id": id, "projectPath": "", "cwd": "", "title": "", "adapter": "claude", "refId": "claude", "accountId": "", "home": "account",
                    "modelSelection": { "model": "" }, "runtimeMode": "auto", "createdAt": "", "updatedAt": "",
                    "session": { "status": status, "activeTurnId": running, "lastError": null }
                },
                "items": t.items, "turns": t.turns, "checkpoints": [], "pending": { "approvals": [], "userInputs": user_inputs }, "roster": [], "seq": t.seq
            });
            let archived = t.archived.len();
            if archived > 0 {
                snapshot["history"] = json!({
                    "indexed": true, "hasOlder": true, "beforeCursor": "older-1", "oldestRetainedOrdinal": archived + 1,
                    "totalTurns": archived + t.turns.len()
                });
            }
            snapshot
        })
    }
    fn emit(&self, r#type: &str, payload: Value) {
        let listeners: Vec<_> = self.listeners.borrow().values().cloned().collect();
        let event = EventMessage { channel: "sessions".to_owned(), r#type: r#type.to_owned(), payload, ..Default::default() };
        for listener in listeners {
            listener(&event).unwrap();
        }
    }
    pub fn touch(&self, id: &str) {
        self.touch_as(id, "updated");
    }
    /// The tab moved: the bus event the summary service raises.
    pub fn touch_as(&self, id: &str, r#type: &str) {
        // The summary follows the thread, as the host's poll makes it.
        let tab = self.sessions.borrow().get(id).map(json::to_value);
        if let Some(mut tab) = tab {
            self.thread(id, |t| {
                if let Some(last) = t.turns.last() {
                    tab["latestTurn"] = json!({ "turnId": last["turnId"], "state": last["state"] });
                }
                tab["hasPendingUserInput"] = json!(t.asking || !t.questions.is_empty());
            });
            self.sessions.borrow_mut().insert(id.to_owned(), json::from_value(tab).unwrap());
        }
        self.emit(r#type, json!({ "id": id }));
    }
    /// The tab is gone, and the bus says so.
    pub fn close(&self, id: &str) {
        self.sessions.borrow_mut().shift_remove(id);
        self.touch_as(id, "session.closed");
    }
    pub fn on_before_post(&self, f: impl Fn(&Post) + 'static) {
        self.before_post.replace(Some(Rc::new(f)));
    }
    pub fn on_before_head_read(&self, f: impl Fn(&str) + 'static) {
        self.before_head_read.replace(Some(Rc::new(f)));
    }
    pub fn refuse_next_with(&self, response: DaemonResponse) {
        self.refuse_next.replace(Some(response));
    }
    pub fn race_next_post(&self, id: &str) {
        self.race_on_next_post.borrow_mut().insert(id.to_owned());
    }
    pub fn snapshot_reads(&self, id: &str) -> usize {
        self.snapshot_reads.borrow().get(id).copied().unwrap_or_default()
    }
    pub fn head_reads(&self, id: &str) -> usize {
        self.head_reads.borrow().get(id).copied().unwrap_or_default()
    }
    pub fn history_reads(&self) -> usize {
        self.history_reads.get()
    }
    pub fn endless_history(&self) {
        self.endless.set(true);
    }
    /// The index reaches turn 1 again (after [`Self::endless_history`]).
    pub fn finite_history(&self) {
        self.endless.set(false);
    }
    /// Move the target's oldest turns below the snapshot's window (still in the index).
    pub fn archive(&self, id: &str, count: usize) {
        self.thread(id, |t| {
            let moved: Vec<Value> = t.turns.drain(..count).collect();
            t.archived.extend(moved);
        });
    }
    /// Rewind the target past its latest turn: the turn and its user message are gone.
    pub fn rewind_last(&self, id: &str) {
        self.thread(id, |t| {
            if let Some(message) = t.turns.pop().and_then(|turn| turn.get("userMessageId").cloned()) {
                t.items.retain(|item| item["id"] != message);
            }
            t.seq += 1;
        });
        self.touch(id);
    }
    /// Start a turn of the target's own (the user typed): it is busy.
    pub fn user_turn(&self, id: &str, turn_id: &str) {
        self.thread(id, |t| {
            t.seq += 1;
            t.turns.push(turn(turn_id, "running", "t"));
        });
    }
    /// Settle the running turn of `id` with a final reply, and tell the bus.
    pub fn settle(&self, id: &str, reply: &str) {
        self.settle_as(id, Some(reply), "completed", None);
    }
    /// The same, with no reply, or in another state.
    pub fn settle_as(&self, id: &str, reply: Option<&str>, state: &str, error: Option<&str>) {
        self.thread(id, |t| {
            let turn = t.active().unwrap_or_else(|| panic!("{id} runs no turn"));
            turn["state"] = json!(state);
            turn["completedAt"] = json!("t");
            if let Some(error) = error {
                turn["errorMessage"] = json!(error);
            }
            let turn_id = turn["turnId"].clone();
            if let Some(reply) = reply {
                t.items.push(message(&format!("a-{}", turn_id.as_str().unwrap()), "assistant", &json!(reply), &turn_id));
            }
            t.seq += 1;
        });
        self.touch(id);
    }
    pub fn ask(&self, id: &str) {
        self.thread(id, |t| t.asking = true);
        self.touch(id);
    }
    /// `id` asks its user `question` (request `request_id`): the summary moves, then `agentChat.pending` opens it.
    pub fn open_question(&self, id: &str, request_id: &str, question: &str) {
        self.thread(id, |t| t.questions.push((request_id.to_owned(), question.to_owned())));
        self.touch(id);
        self.emit_pending(id, request_id, question, true);
    }
    /// The user answered: the request closes.
    pub fn answer_question(&self, id: &str, request_id: &str) {
        self.thread(id, |t| t.questions.retain(|(id, _)| id != request_id));
        self.touch(id);
        self.emit_pending(id, request_id, "", false);
    }
    /// `agentChat.pending` for a request again (a restarted summary service announces what is open).
    pub fn announce(&self, id: &str, request_id: &str) {
        self.emit_pending(id, request_id, "", true);
    }
    fn emit_pending(&self, id: &str, request_id: &str, title: &str, open: bool) {
        self.emit("agentChat.pending", json!({ "id": id, "requestId": request_id, "kind": "question", "title": title, "open": open }));
    }

    /// The posts to a session, in order.
    pub fn posts_to(&self, id: &str) -> Vec<Value> {
        self.posts.borrow().iter().filter(|post| post.session_id == id).map(|post| post.body.clone()).collect()
    }
    pub fn interrupts_of(&self, id: &str) -> usize {
        self.interrupts.borrow().iter().filter(|post| post.session_id == id).count()
    }
    /// A command of the user's own, straight to the host.
    pub async fn post(&self, path: &str, body: Value) {
        self.request(DaemonMethod::Post, path, DaemonRequestOptions { body: Some(body), ..Default::default() }).await.unwrap();
    }

    fn interrupt(&self, session_id: &str, body: Value) -> DaemonResponse {
        // The host's interrupt: the running turn settles `interrupted`; a cascade's cause leaves its `STOP_CASCADED_ACTIVITY_KIND` row on that turn,
        // as the host writes it.
        self.interrupts.borrow_mut().push(Post { session_id: session_id.to_owned(), body: body.clone() });
        let interrupted = self.thread(session_id, |t| {
            let Some(turn) = t.active() else { return false };
            turn["state"] = json!("interrupted");
            turn["completedAt"] = json!("t");
            let turn_id = turn["turnId"].clone();
            if let Some(cause) = body.get("cause") {
                t.items.push(json!({
                    "kind": "activity", "id": format!("stop-{}", turn_id.as_str().unwrap()), "activityKind": STOP_CASCADED_ACTIVITY_KIND, "tone": "info",
                    "summary": "Stopped", "payload": cause, "turnId": turn_id, "createdAt": "t"
                }));
            }
            t.seq += 1;
            true
        });
        if interrupted {
            self.touch(session_id);
        }
        answer(200, json!({ "seq": self.thread(session_id, |t| t.seq) }))
    }

    fn turn(&self, session_id: &str, body: Value) -> DaemonResponse {
        let command_id = body["commandId"].as_str().unwrap().to_owned();
        if let Some(recorded) = self.receipts.borrow().get(&command_id) {
            return recorded.clone();
        }
        if let Some(refusal) = self.refuse_next.take() {
            if refusal.status != 503 {
                self.receipts.borrow_mut().insert(command_id, refusal.clone());
            }
            return refusal;
        }
        if self.race_on_next_post.borrow_mut().shift_remove(session_id) {
            self.user_turn(session_id, "raced-turn");
        }
        let running = self.thread(session_id, FakeThread::active_id);
        if body["ifIdle"] == true && !running.is_null() {
            // The host's precondition: refused, NOT recorded (the same id may land later).
            return refusal(409, "TURN_NOT_IDLE", "working");
        }
        let post = Post { session_id: session_id.to_owned(), body: body.clone() };
        let before_post = self.before_post.borrow().clone();
        if let Some(before_post) = before_post {
            before_post(&post);
        }
        self.posts.borrow_mut().push(post);
        let id = self.ids.get() + 1;
        self.ids.set(id);
        let message_id = format!("msg-{id}");
        let seq = self.thread(session_id, |t| {
            t.seq += 1;
            let sent = json!({ "messageId": message_id, "role": "user", "text": body["input"], "turnId": running });
            t.events.push(json!({ "seq": t.seq, "type": "thread.message-sent", "commandId": command_id, "payload": sent }));
            t.items.push(message(&message_id, "user", &body["input"], &running));
            if running.is_null() {
                t.seq += 1;
                let mode = body.get("interactionMode").cloned().unwrap_or_else(|| json!("default"));
                let requested = json!({ "turnId": null, "messageId": message_id, "interactionMode": mode });
                t.events.push(json!({ "seq": t.seq, "type": "thread.turn-start-requested", "commandId": command_id, "payload": requested }));
                let mut turn = turn(&format!("turn-{id}"), "running", "t");
                turn["userMessageId"] = json!(message_id);
                if let Some(caused_by) = body.get("causedBy").filter(|caused_by| !caused_by.is_null()) {
                    turn["causedBy"] = caused_by.clone();
                }
                t.turns.push(turn);
            }
            t.seq
        });
        let taken = answer(200, json!({ "seq": seq }));
        self.receipts.borrow_mut().insert(command_id, taken.clone());
        taken
    }

    fn history(&self, id: &str) -> DaemonResponse {
        self.history_reads.set(self.history_reads.get() + 1);
        let endless = self.endless.get();
        self.thread(id, |t| {
            if endless {
                let page = json!({ "beforeCursor": "more" });
                return answer(200, json!({ "threadId": id, "turns": [], "items": [], "checkpoints": [], "page": page, "seq": t.seq }));
            }
            let turns: Vec<Value> = t.archived.iter().enumerate().map(|(i, turn)| {
                json!({
                    "turnId": turn["turnId"], "ordinal": i + 1, "userMessageId": turn.get("userMessageId"), "requestedAt": "t", "startedAt": "t",
                    "completedAt": turn["completedAt"], "rewindable": true
                })
            }).collect();
            let page = json!({ "beforeCursor": null });
            answer(200, json!({ "threadId": id, "turns": turns, "items": t.items, "checkpoints": [], "page": page, "seq": t.seq }))
        })
    }
    /// What the daemon's routes answer; whatever a request changes is done at once.
    async fn answer_to(&self, method: DaemonMethod, path: &str, opts: DaemonRequestOptions) -> DaemonResponse {
        let intercept = self.intercept.borrow().clone();
        if let Some(intercept) = intercept
            && let Some(answered) = intercept(method, path, &opts).await
        {
            return answered;
        }
        let missing = answer(404, Value::Null);
        let Some(found) = rt::re!(r"^/api/sessions/([^/]+)/(thread|head|history|interrupt|turn)$").exec(path) else { return missing };
        let id = rt::uri::decode_uri_component(found.str(1)).unwrap().to_string();
        let body = opts.body.unwrap_or_else(|| json!({}));
        let known = self.sessions.borrow().contains_key(&id);
        match (method, found.str(2)) {
            (DaemonMethod::Get, "thread" | "head") if !known => missing,
            (DaemonMethod::Get, "thread") => {
                if let Some(after) = opts.query.as_ref().and_then(|query| query.get("after")) {
                    let after = after.parse::<i64>().unwrap();
                    let (seq, events) = self.thread(&id, |t| {
                        (t.seq, t.events.iter().filter(|event| event["seq"].as_i64().unwrap() > after).cloned().collect::<Vec<_>>())
                    });
                    return answer(200, json!({ "kind": "events", "seq": seq, "events": events }));
                }
                *self.snapshot_reads.borrow_mut().entry(id.clone()).or_default() += 1;
                answer(200, json!({ "kind": "snapshot", "thread": self.snapshot_of(&id) }))
            }
            (DaemonMethod::Get, "head") => {
                *self.head_reads.borrow_mut().entry(id.clone()).or_default() += 1;
                let before_head_read = self.before_head_read.borrow().clone();
                if let Some(before_head_read) = before_head_read {
                    before_head_read(&id);
                }
                head_from_thread_read(answer(200, json!({ "kind": "snapshot", "thread": self.snapshot_of(&id) })), opts.query.as_ref())
            }
            (DaemonMethod::Get, "history") => self.history(&id),
            (DaemonMethod::Post, "interrupt") => self.interrupt(&id, body),
            (DaemonMethod::Post, "turn") => self.turn(&id, body),
            _ => missing,
        }
    }
}
impl LineageSessions for Host {
    fn get(&self, id: &str) -> Option<SessionSummary> {
        self.sessions.borrow().get(id).cloned()
    }
    fn list(&self, _project_path: Option<&str>) -> Vec<SessionSummary> {
        self.sessions.borrow().values().cloned().collect()
    }
}
#[async_trait(?Send)]
impl DaemonApi for Host {
    async fn request(&self, method: DaemonMethod, path: &str, opts: DaemonRequestOptions) -> Result<DaemonResponse> {
        let answered = self.answer_to(method, path, opts).await;
        // An answer takes its turns to come back through the async functions that asked, as in JS: whoever else is ready goes on first.
        rt::promise::after_microtasks(2).await;
        Ok(answered)
    }
    async fn upload_attachment(&self, _: &str, _: UploadAttachmentMeta, _: Readable) -> Result<UploadAttachmentResponse> {
        Ok(UploadAttachmentResponse { status: 503, value: Value::Null })
    }
    fn subscribe(&self, listener: DaemonEventListener) -> Subscription {
        let id = self.listener_ids.get();
        self.listener_ids.set(id + 1);
        self.listeners.borrow_mut().insert(id, listener);
        let listeners = self.listeners.clone();
        Subscription::new(move || {
            listeners.borrow_mut().shift_remove(&id);
        })
    }
    async fn publish_html_render(&self, _: HtmlRenderPublishRequest) -> Result<DaemonOutcome<HtmlRenderReference>> {
        Ok(Err(DaemonRefusal::new("UNAVAILABLE", "none")))
    }
    async fn preview_html_render(&self, _: HtmlPreviewRequest) -> Result<DaemonOutcome<HtmlPreview>> {
        Ok(Err(DaemonRefusal::new("UNAVAILABLE", "none")))
    }
    fn fs_root(&self) -> String {
        "/".to_owned()
    }
    fn workspaces_dir(&self) -> String {
        "/w".to_owned()
    }
}

// The world

/// A fake timer the waiter uses: fired by hand.
#[derive(Default)]
pub struct FakeTimers {
    timers: RefCell<IndexMap<u64, Box<dyn FnOnce()>>>,
    next: Cell<u64>,
}
impl FakeTimers {
    fn set(&self, f: Box<dyn FnOnce()>) -> ReplyTimer {
        let id = self.next.get() + 1;
        self.next.set(id);
        self.timers.borrow_mut().insert(id, f);
        Rc::new(id)
    }
    fn clear(&self, handle: &ReplyTimer) {
        self.timers.borrow_mut().shift_remove(handle.downcast_ref::<u64>().unwrap());
    }
    pub fn fire_all(&self) {
        for f in self.timers.take().into_values() {
            f();
        }
    }
    pub fn pending(&self) -> usize {
        self.timers.borrow().len()
    }
}

/// The delivery queue as the router reaches it: the real one, or refusing every hand-over (the process dies right there).
pub struct HandOver {
    queue: Rc<LineageService>,
    pub crashed: Cell<bool>,
}
#[async_trait(?Send)]
impl DeliveryQueue for HandOver {
    async fn enqueue(self: Rc<Self>, entry: MergeOutboxEntry) -> Result<EnqueueOutcome> {
        if self.crashed.get() {
            return Err(Error::new("crashed"));
        }
        self.queue.clone().enqueue(entry).await
    }
    fn has(&self, merge_id: &str) -> bool {
        self.queue.has(merge_id)
    }
    async fn drop_entry(self: Rc<Self>, merge_id: &str) {
        self.queue.clone().drop_entry(merge_id).await
    }
    async fn retract(self: Rc<Self>, merge_id: &str) -> bool {
        self.queue.clone().retract(merge_id).await
    }
    async fn hold(self: Rc<Self>, merge_id: &str, reason: &str) {
        self.queue.clone().hold(merge_id, reason).await
    }
    fn kick(self: Rc<Self>, receiver_id: &str) {
        self.queue.clone().kick(receiver_id)
    }
}

#[derive(Default)]
pub struct WorldOptions {
    pub reply_outbox: Option<Value>,
    pub host: Option<Rc<Host>>,
    pub dir: Option<Rc<TempDir>>,
    pub now: Option<Rc<Cell<i64>>>,
}
/// One daemon: its two outboxes, its queue and its router. Its directory goes with the last world on it.
pub struct World {
    pub dir: Rc<TempDir>,
    pub host: Rc<Host>,
    pub queue: Rc<LineageService>,
    pub hand_over: Rc<HandOver>,
    pub router: Rc<ReplyRouter>,
    pub timers: Rc<FakeTimers>,
    pub reply_file: String,
    pub merge_file: String,
}
pub async fn world(options: WorldOptions) -> World {
    let dir = options.dir.unwrap_or_else(|| Rc::new(temp_dir("orq-replies-")));
    let (reply_file, merge_file) = (dir.join("agent-reply-outbox.json"), dir.join("agent-merge-outbox.json"));
    if let Some(outbox) = options.reply_outbox {
        sync::write_file(&reply_file, json::stringify(&outbox)).unwrap();
    }
    let host = options.host.unwrap_or_else(Host::new);
    let n = Rc::new(Cell::new(0));
    let ids = |prefix: &'static str| -> Option<Rc<dyn Fn() -> String>> {
        let n = n.clone();
        Some(Rc::new(move || {
            n.set(n.get() + 1);
            format!("{prefix}-{}", n.get())
        }))
    };
    let timers: Rc<FakeTimers> = Rc::default();
    let queue = LineageService::new(LineageServiceOptions {
        recheck_ms: Some(0),
        new_id: ids("m"),
        set_pending_merges: Some(Rc::new(|_, _| {})),
        ..LineageServiceOptions::new(host.clone(), merge_file.clone())
    });
    queue.load().await;
    let hand_over = Rc::new(HandOver { queue: queue.clone(), crashed: Cell::new(false) });
    let router = ReplyRouter::new(ReplyRouterOptions {
        recheck_ms: Some(0),
        new_id: ids("id"),
        now: options.now.map(|now| Rc::new(move || Date::from_ms(now.get())) as Rc<dyn Fn() -> Date>),
        set_timer: Some({
            let timers = timers.clone();
            Rc::new(move |f, _| timers.set(f))
        }),
        clear_timer: Some({
            let timers = timers.clone();
            Rc::new(move |handle| timers.clear(&handle))
        }),
        ..ReplyRouterOptions::new(reply_file.clone(), host.clone(), hand_over.clone())
    });
    router.load().await;
    queue.set_delivery_listener(router.clone());
    queue.attach_api(host.clone());
    router.when_ready().await;
    World { dir, host, queue, hand_over, router, timers, reply_file, merge_file }
}
/// A world of its own.
pub async fn fresh() -> World {
    world(WorldOptions::default()).await
}

impl World {
    /// The daemon stops.
    pub async fn stop(&self) {
        self.queue.stop().await.unwrap();
    }
    /// The next daemon over the same files and the same host. Call [`Self::stop`] first.
    pub async fn restarted(&self) -> World {
        world(WorldOptions { host: Some(self.host.clone()), dir: Some(self.dir.clone()), ..Default::default() }).await
    }
    /// Wait until the router and the delivery queue are both idle: each one's work may start the other's.
    pub async fn idle(&self) {
        loop {
            self.router.when_idle().await;
            self.queue.when_idle().await;
            if !(self.router.has_work_in_flight() || self.queue.has_work_in_flight()) {
                return;
            }
        }
    }
    pub async fn subscribe(&self, target: &str, request: Value) -> ReplySubscriptionResponse {
        self.router.subscribe(target, &request, None).await.unwrap()
    }
    /// A wait on `tgt`'s reply, started now.
    pub fn waiting(&self, subscription_id: &str, timeout_seconds: i64) -> Promise<Result<ReplyWaitResponse>> {
        self.router.wait("tgt", subscription_id, &json!({ "timeoutSeconds": timeout_seconds }), ReplyWaitOptions::default())
    }
    /// The same wait's answer.
    pub async fn wait(&self, subscription_id: &str, timeout_seconds: i64) -> Value {
        answered(self.waiting(subscription_id, timeout_seconds)).await
    }
    /// A release of `tgt`'s reply, answered as `(released, state)`.
    pub async fn release(&self, subscription_id: &str) -> (bool, String) {
        released(self.router.release("tgt", subscription_id, None)).await
    }
    pub async fn deliver_now(&self, session_id: &str, merge_id: &str) -> Value {
        json::to_value(&self.queue.act_on_merge(session_id, merge_id, &json!({ "action": "deliver" })).await.unwrap())
    }
    /// Every subscription, as JSON.
    pub fn subs(&self) -> Vec<Value> {
        self.router.subscriptions().iter().map(json::to_value).collect()
    }
    pub fn sub(&self, id: &str) -> Value {
        self.subs().into_iter().find(|sub| sub["id"] == id).unwrap()
    }
    /// Every delivery, as JSON.
    pub fn deliveries(&self) -> Vec<Value> {
        self.router.deliveries().iter().map(json::to_value).collect()
    }
    /// What waits for a chat, as JSON.
    pub fn pending_for(&self, session_id: &str) -> Vec<Value> {
        self.queue.pending_for(session_id).iter().map(json::to_value).collect()
    }
    /// The posts the requester got.
    pub fn delivered(&self) -> Vec<Value> {
        self.host.posts_to("req")
    }
    pub fn reply_disk(&self) -> Value {
        json::parse(&sync::read_file_to_string(&self.reply_file).unwrap()).unwrap()
    }
}

/// A wait's answer, as JSON.
pub async fn answered(waiting: Promise<Result<ReplyWaitResponse>>) -> Value {
    json::to_value(&waiting.await.unwrap())
}
pub async fn released(release: Promise<Result<ReplySubscriptionReleaseResponse>>) -> (bool, String) {
    let answer = json::to_value(&release.await.unwrap());
    (answer["released"].as_bool().unwrap(), answer["state"].as_str().unwrap().to_owned())
}

/// The body of a message or a delivery, from its `input`.
#[track_caller]
pub fn body_of(carrier: &Value) -> String {
    parse_thread_message(carrier["input"].as_str().unwrap()).unwrap().body
}

/// The principal of an in-chat agent.
pub fn agent(thread_id: &str) -> CallerPrincipal {
    CallerPrincipal::Agent(AgentPrincipal { thread_id: thread_id.to_owned(), ..Default::default() })
}

pub fn exchange_of(hop: i64, exchange_id: &str) -> Value {
    json!({ "threadId": "req", "exchangeId": exchange_id, "hop": hop })
}
pub fn exchange(hop: i64) -> Value {
    exchange_of(hop, "ex-1")
}
/// The body of a subscription, with `extra` merged over it.
pub fn request_with(reply: &str, extra: Value) -> Value {
    let input = "[Sent by thread \"Implement auth\" · session req · jaspersito/orquester]\nAnother agent chat sent this.\n\nReview it.";
    let mut request = json!({ "fromThreadId": "req", "reply": reply, "input": input, "causedBy": exchange(1) });
    json::spread(request.as_object_mut().unwrap(), &extra);
    request
}
pub fn request(reply: &str) -> Value {
    request_with(reply, json!({}))
}

/// The persisted waiter claim, paused so a timer or release lands during that write. Dropping it lets go of the later writes.
pub struct HeldClaim {
    pub claimed: Promise<()>,
    gate: Deferred<()>,
    _hold: FileCallHoldGuard,
}
impl HeldClaim {
    /// The write goes on, and no later one is held.
    pub fn release(self) {
        self.gate.resolve(());
    }
}
/// At an `fsync`: the text of the reply outbox about to replace the one on disk, when one is being written.
pub fn outbox_being_written(call: &str, reply_file: &str) -> Option<String> {
    if call != "fsync" {
        return None;
    }
    let (dir, prefix) = (path::dirname(reply_file), format!(".{}.", path::basename(reply_file)));
    let written = sync::readdir(&dir).unwrap().into_iter().find(|name| name.starts_with(&prefix))?;
    sync::read_file_to_string(&path::join(&[&dir, &written])).ok()
}
pub fn hold_waiter_claim(w: &World) -> HeldClaim {
    let (entered, gate) = (Deferred::new(), Deferred::<()>::new());
    let claimed = entered.promise();
    let (reply_file, held) = (w.reply_file.clone(), gate.clone());
    let hold = hold_file_calls(move |call, _| {
        let written = outbox_being_written(call, &reply_file);
        let claims = written.is_some_and(|text| rt::re!(r#""state"\s*:\s*"claimed-by-waiter""#).test(&text));
        let (entered, held) = (entered.clone(), held.clone());
        Box::pin(async move {
            if claims {
                entered.resolve(());
                held.promise().await;
            }
            Ok(())
        })
    });
    HeldClaim { claimed, gate, _hold: hold }
}
