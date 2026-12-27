//! Port of apps/daemon/src/agent-chat/lineage.ts
//!
//! Thread lineage, the daemon side (spec 2026-10-14 §6): a thread's parent and children as the tab records name them, and the merge
//! back: a child's result sent to its parent as an ordinary `/turn`, queued while the parent is busy.
//!
//! The same queue is the DELIVERY QUEUE of the agent conversation protocol (unified MCP design 2026-10-15 §8.3): an entry is a
//! fork's `merge` (no `kind`, as every entry before the field), a `reply` the reply router (`replies.rs`) delivers to the chat that
//! asked for it, or a `message` sent with `reply: "wait" | "notify"`. Direct messages and their notifications may steer a running
//! turn. In every case `parent_session_id` receives the turn and `child_session_id` is the other chat; either may Deliver now or
//! Discard it. Each entry's turn carries its exchange (`caused_by`, §8.4). The router hears every post and discard of its entries
//! BEFORE the entry leaves the queue ([`DeliveryListener`]), so a crash in between never loses which turn a message became.
//!
//! Every send goes through `DaemonApi`, so the parent's turn is gated, receipted and broadcast exactly as the GUI's own. A queued
//! merge is persisted BEFORE the caller hears "queued" (`agent-merge-outbox.json`) with the `commandId` it will be delivered under,
//! so a daemon restart neither loses it nor (the host's receipts deduplicate a re-post) delivers it twice.
//!
//! Delivery waits on the bus, never on a sleep: every `sessions` event about a parent with a queued merge re-checks it, one merge
//! per idle point (the merge's own turn makes the parent busy again). A slow safety re-check runs only while something is queued,
//! for an event that never came. Every delivery to a parent runs in that parent's lane, oldest merge first.
//!
//! Nothing a caller was told is "queued" disappears silently: a parent that refuses it (after a few tries for the one refusal of
//! the moment, the host's post-gate deadline: `is_deadline_refusal`) or is closed leaves it `failed`, shown on both tabs
//! (`SessionSummary::pending_merges`) for the user to deliver anyway or discard.
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{LineageChild, LineageSessionRef, SessionLineageResponse, SessionSummary};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentChatCommandName, AgentChatErrorCode, MAX_EXCHANGE_HOPS, MAX_TURN_INPUT_CHARS, MERGE_BACK_OVERHEAD_CHARS, MERGE_PREVIEW_CHARS,
    MergeBackActionOutcome, MergeBackActionResponse, MergeBackDelivery, MergeBackResponse, PendingMergeBack, PendingMergeBackKind,
    PendingMergeBackState, TARGET_BUSY, TURN_NOT_IDLE, ThreadHeadResponse, ThreadItem, ThreadSessionStatus, ThreadSnapshotPayload, TurnState,
    agent_chat_command_path, agent_chat_routes, assistant_text_for_turn, build_merge_back_message, exceeds_exchange_limit, is_deadline_refusal,
    merge_back_context, parse_caused_by, parse_merge_back_message, parse_thread_message,
};
use orq_config_3::config_pkg::{
    CausedByRecord, InteractionModeRecord, MergeOutbox, MergeOutboxEntry, MergeOutboxEntryKind, MergeOutboxEntryState, parse_merge_outbox,
    serialize_merge_outbox,
};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonMethod, DaemonRequestOptions};
use rt::console::{Logger, inspect_fields};
use rt::date::Date;
use rt::events::Subscription;
use rt::time::Timer;
use rt::{Deferred, ErrorClass, LocalBoxFuture, Promise, crypto, fs, intl, json, path, str16};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::Rc;

rt::string_enum! {
    /// [`LineageError::code`].
    pub enum LineageErrorCode {
        ThreadNotFound = "THREAD_NOT_FOUND",
        InvalidCommand = "INVALID_COMMAND",
        CommandRejected = "COMMAND_REJECTED",
        HostUnavailable = "HOST_UNAVAILABLE",
        ExchangeLimit = "EXCHANGE_LIMIT",
        /// The wire's [`TARGET_BUSY`].
        TargetBusy = "TARGET_BUSY",
    }
}

/// A refusal the route maps onto the §6.2 envelope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineageError {
    pub message: String,
    pub code: LineageErrorCode,
}
impl LineageError {
    pub fn new(message: impl Into<String>, code: LineageErrorCode) -> Self {
        Self { message: message.into(), code }
    }
}
impl ErrorClass for LineageError {
    fn name(&self) -> Cow<'static, str> {
        "LineageError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.as_str().into())
    }
}

/// The tab records the service reads: copies of them as they are now.
pub trait LineageSessions {
    fn get(&self, id: &str) -> Option<SessionSummary>;
    fn list(&self, project_path: Option<&str>) -> Vec<SessionSummary>;
}

/// The constructor argument of [`LineageService`].
#[derive(Clone)]
pub struct LineageServiceOptions {
    pub sessions: Rc<dyn LineageSessions>,
    pub outbox_file: String,
    /// Silent when `None`; only `warn` is used.
    pub logger: Option<Rc<dyn Logger>>,
    /// `new Date()` when `None`.
    pub now: Option<Rc<dyn Fn() -> Date>>,
    /// `randomUUID` when `None`.
    pub new_id: Option<Rc<dyn Fn() -> String>>,
    /// The safety re-check while something is queued (default 30 s); 0 disables it (tests).
    pub recheck_ms: Option<i64>,
    /// How long after a deadline refusal a merge is tried again (default: the safety re-check's).
    pub retry_delay_ms: Option<i64>,
    /// `(session_id, merges)`: publish a tab's pending merges (`SessionSummary::pending_merges`, never persisted).
    pub set_pending_merges: Option<Rc<dyn Fn(&str, Vec<PendingMergeBack>)>>,
    /// Whether the daemon's tab records loaded. Until they have, a tab missing from `sessions` may still exist, so no merge is
    /// dropped for it ([`LineageService::prune_orphans`]). Default: loaded.
    pub sessions_loaded: Option<Rc<dyn Fn() -> bool>>,
}
impl LineageServiceOptions {
    /// `{sessions, outboxFile}`: every optional field absent.
    pub fn new(sessions: Rc<dyn LineageSessions>, outbox_file: impl Into<String>) -> Self {
        Self {
            sessions,
            outbox_file: outbox_file.into(),
            logger: None,
            now: None,
            new_id: None,
            recheck_ms: None,
            retry_delay_ms: None,
            set_pending_merges: None,
            sessions_loaded: None,
        }
    }
}

/// What the reply router (`replies.rs`) hears from the delivery queue. `posted` and `discarded` are awaited in the receiving chat's
/// lane BEFORE the entry leaves the queue, so the router's own record is written first: an entry missing from the queue was either
/// posted (and the router knows its turn) or discarded (and the router knows that).
///
/// The methods take `&self`: an implementation that starts background work or subscribes keeps a `Weak` to itself.
#[async_trait(?Send)]
pub trait DeliveryListener {
    /// The daemon's API is bound (the queue's own [`LineageService::attach_api`]): the router starts.
    fn attach_api(&self, api: Rc<dyn DaemonApi>);
    /// `entry`'s turn was accepted under `command_id` at the receiver's `seq`. Not meant to fail: the queue only logs an error.
    async fn posted(&self, entry: &MergeOutboxEntry, command_id: &str, seq: i64) -> rt::Result<()>;
    /// `by_session_id` (the receiver or the other chat) discarded `entry`. Not meant to fail: the queue ignores an error.
    async fn discarded(&self, entry: &MergeOutboxEntry, by_session_id: &str) -> rt::Result<()>;
    /// The queue stops: so does the router.
    async fn stop(&self) -> rt::Result<()>;
    /// Asked in the receiver's lane right before the queue posts `entry` on its own (an immediate post or a drain; never the user's
    /// Deliver now). `None` posts as usual. Synchronous, so no stop can land between the answer and the post.
    fn post_veto(&self, _entry: &MergeOutboxEntry) -> Option<PostVeto> {
        None
    }
}

/// [`DeliveryListener::post_veto`]'s answer; TS's `null` (post as usual) is `None` around it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PostVeto {
    /// Keep it for the user, saying why.
    Hold { reason: String },
    /// Take it off the queue.
    Drop,
    /// Leave it queued for later ([`LineageService::kick`] brings it round).
    Defer,
}

/// [`LineageService::enqueue`]'s answer (TS's inline `{delivery: "sent", seq} | {delivery: "queued"}`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnqueueOutcome {
    /// The receiver took it now, at this sequence.
    Sent { seq: i64 },
    /// It waits in the queue.
    Queued,
}

const DEFAULT_RECHECK_MS: i64 = 30_000;

/// What a merge's text may hold, header excluded: the parent's `/turn` cap minus the header (UTF-16 units).
pub const MERGE_BACK_MAX_TEXT_CHARS: usize = MAX_TURN_INPUT_CHARS - MERGE_BACK_OVERHEAD_CHARS;

/// Whether a chat takes a message now. Reads both the summary and the host head because the summary can lag. TS's default
/// (`allow_steer` false) requires an idle thread. A steer can also join a running turn, including a continuing goal.
pub fn accepts_message(summary: &SessionSummary, thread: &ThreadHeadResponse, allow_steer: bool) -> bool {
    let session = &thread.head.session;
    let gate = ReceiverGate {
        waits_on_user: !thread.pending.approvals.is_empty() || !thread.pending.user_inputs.is_empty(),
        status: Some(session.status),
        has_active_turn: session.active_turn_id.is_some(),
        last_turn_open: thread.recent_turns.last().is_some_and(|turn| !turn.state.is_settled()),
    };
    gate.accepts(summary, allow_steer)
}

/// What the host's head says about taking a message ([`accepts_message`] for a head as it came).
pub struct ReceiverGate {
    waits_on_user: bool,
    /// `None`: a status this build does not know.
    status: Option<ThreadSessionStatus>,
    has_active_turn: bool,
    /// The newest turn is not settled.
    last_turn_open: bool,
}
impl ReceiverGate {
    /// From a `/head` answer as it came: a field of it this build cannot read must not stop deliveries.
    pub fn read(thread: &Value) -> rt::Result<Self> {
        let missing = |key: &str| rt::Error::type_error(format!("Cannot read properties of undefined (reading '{key}')"));
        let pending = json::get_object(thread, &["pending"]).ok_or_else(|| missing("approvals"))?;
        let session = json::get_object(thread, &["head", "session"]).ok_or_else(|| missing("status"))?;
        let list = |key: &str| pending.get(key).and_then(Value::as_array).ok_or_else(|| missing("length"));
        let has_active_turn = has_active_turn(thread);
        // As in TS, the turns are only looked at when none is active: until then their absence says nothing.
        let last_turn_open = match json::get_array(thread, &["recentTurns"]) {
            Some(turns) => turns.last().is_some_and(|turn| !is_settled(turn)),
            None if has_active_turn => false,
            None => return Err(missing("at")),
        };
        Ok(Self {
            waits_on_user: !list("approvals")?.is_empty() || !list("userInputs")?.is_empty(),
            status: session.get("status").and_then(Value::as_str).and_then(ThreadSessionStatus::from_name),
            has_active_turn,
            last_turn_open,
        })
    }

    pub fn accepts(&self, summary: &SessionSummary, allow_steer: bool) -> bool {
        if summary.has_pending_approvals == Some(true)
            || summary.has_pending_user_input == Some(true)
            || summary.account_switch.as_ref().is_some_and(Option::is_some)
        {
            return false;
        }
        if self.waits_on_user {
            return false;
        }
        let either = |status: ThreadSessionStatus| summary.chat_session_status == Some(status) || self.status == Some(status);
        if either(ThreadSessionStatus::Starting) {
            return false;
        }
        if allow_steer && self.has_active_turn {
            return true;
        }
        if either(ThreadSessionStatus::Running) || self.has_active_turn {
            return false;
        }
        if summary.latest_turn.iter().flatten().any(|turn| matches!(turn.state, TurnState::Running | TurnState::Pending)) {
            return false;
        }
        if summary.goal.iter().flatten().any(|goal| goal.continuing) {
            return false;
        }
        !self.last_turn_open
    }
}

/// `head.session.activeTurnId !== null` of a `/head` answer.
fn has_active_turn(thread: &Value) -> bool {
    json::get(thread, &["head", "session", "activeTurnId"]) != Some(&Value::Null)
}
/// Whether a turn of a raw thread read has settled.
fn is_settled(turn: &Value) -> bool {
    json::get_str(turn, &["state"]).and_then(TurnState::from_name).is_some_and(TurnState::is_settled)
}

/// The child's final assistant reply: its latest settled turn's answer, as the timeline shows it; "" without one.
pub fn final_reply(snap: &ThreadSnapshotPayload) -> String {
    let settled = snap.turns.iter().rev().filter(|turn| turn.state.is_settled()).find_map(|turn| turn.turn_id.as_deref());
    settled.map(|turn_id| str16::trim(&assistant_text_for_turn(&snap.items, turn_id, None)).to_owned()).unwrap_or_default()
}

/// [`final_reply`] of a raw snapshot: a row this build cannot read, of any other turn or kind, must not lose the reply.
fn final_reply_of(thread: &Value) -> String {
    let turns = json::get_array(thread, &["turns"]).map(Vec::as_slice).unwrap_or_default();
    let Some(turn_id) = turns.iter().rev().filter(|turn| is_settled(turn)).find_map(|turn| json::get_str(turn, &["turnId"])) else {
        return String::new();
    };
    let items: Vec<ThreadItem> = json::get_array(thread, &["items"])
        .into_iter()
        .flatten()
        .filter(|item| json::get_str(item, &["kind"]) == Some("message") && json::get_str(item, &["turnId"]) == Some(turn_id))
        .filter_map(|item| json::from_ref(item).ok())
        .collect();
    str16::trim(&assistant_text_for_turn(&items, turn_id, None)).to_owned()
}

/// A queued entry: one shared object, changed in place and compared by identity, as in TS.
type SharedEntry = Rc<RefCell<MergeOutboxEntry>>;

/// The lineage reads, the merge back and the delivery queue.
pub struct LineageService {
    opts: LineageServiceOptions,
    api: RefCell<Option<Rc<dyn DaemonApi>>>,
    /// The outbox's readable entries, oldest first.
    entries: RefCell<Vec<SharedEntry>>,
    /// The rest of the outbox (its `entries` stay empty here), written back as found.
    outbox_rest: RefCell<MergeOutbox>,
    /// Why the outbox may not be written this run (it could not be read), or `None`.
    read_only: RefCell<Option<String>>,
    unsubscribe: RefCell<Option<Subscription>>,
    recheck: RefCell<Option<Timer>>,
    /// One lane per parent: every delivery to a parent (a merge sent at once, a queued one drained, a "deliver now") runs in it, one
    /// after another, so the oldest eligible entry goes first. A merge waiting for idle cannot block a steer.
    lanes: RefCell<IndexMap<String, Promise<()>>>,
    /// Parents with a drain already waiting in their lane: one is enough.
    drain_waiting: RefCell<IndexSet<String>>,
    /// The tail of the ordered outbox writes.
    writes: RefCell<Promise<()>>,
    /// Outbox writes queued and not yet landed ([`Self::has_work_in_flight`]).
    pending_writes: Cell<usize>,
    stopped: Cell<bool>,
    /// Sessions whose pending merges were last published as non-empty.
    published: RefCell<IndexSet<String>>,
    /// The reply router, once wired; it starts and stops with this queue.
    listener: RefCell<Option<Rc<dyn DeliveryListener>>>,
    /// When a merge refused by a deadline may be tried again (epoch ms): never back to back.
    retry_at: RefCell<IndexMap<String, i64>>,
    /// Merges delivered lately and the parent's seq then, for an action that arrives after.
    delivered: RefCell<IndexMap<String, i64>>,
}

impl LineageService {
    /// An empty queue: call [`Self::load`], then [`Self::attach_api`].
    pub fn new(opts: LineageServiceOptions) -> Rc<Self> {
        Rc::new(Self {
            opts,
            api: RefCell::default(),
            entries: RefCell::default(),
            outbox_rest: RefCell::default(),
            read_only: RefCell::default(),
            unsubscribe: RefCell::default(),
            recheck: RefCell::default(),
            lanes: RefCell::default(),
            drain_waiting: RefCell::default(),
            writes: RefCell::new(Promise::resolved(())),
            pending_writes: Cell::new(0),
            stopped: Cell::new(false),
            published: RefCell::default(),
            listener: RefCell::default(),
            retry_at: RefCell::default(),
            delivered: RefCell::default(),
        })
    }

    /// Wire the reply router; it is given the daemon's API now when that is already bound.
    pub fn set_delivery_listener(&self, listener: Rc<dyn DeliveryListener>) {
        self.listener.replace(Some(listener.clone()));
        let api = self.api.borrow().clone();
        if let Some(api) = api {
            listener.attach_api(api);
        }
    }

    /// Read the outbox. Missing: empty. Unreadable (permissions, I/O): empty and READ-ONLY for this run: the file may hold queued
    /// merges, so it is never written over and nothing new is queued (`merge_back` refuses rather than answer "queued"). Not a
    /// version-1 outbox (bad JSON, another version): moved aside to `agent-merge-outbox.json.corrupt-<stamp>` and empty; if it
    /// cannot be moved, read-only. Unknown entries and top-level keys are kept by every rewrite.
    pub async fn load(&self) {
        self.entries.take();
        self.outbox_rest.take();
        self.read_only.take();
        let file = &self.opts.outbox_file;
        let text = match fs::read_file_to_string(file).await {
            Ok(text) => text,
            Err(error) => {
                if error.code() != Some("ENOENT") {
                    self.set_read_only(format!("the merge outbox could not be read ({})", error.code().unwrap_or("unknown error")));
                }
                return;
            }
        };
        match json::parse(&text).and_then(|value| parse_merge_outbox(&value)) {
            Ok(mut outbox) => {
                let entries = std::mem::take(&mut outbox.entries);
                self.entries.replace(entries.into_iter().map(share).collect());
                self.outbox_rest.replace(outbox);
            }
            Err(error) => {
                let stamp = self.now().to_iso_string().unwrap_or_default().replace([':', '.'], "-");
                let aside = format!("{file}.corrupt-{stamp}");
                match fs::rename(file, &aside).await {
                    Ok(()) => self.warn(&format!("[lineage] the merge outbox is not readable ({}); moved it to {aside}", error.message())),
                    Err(_) => self.set_read_only("the merge outbox is corrupt and could not be moved aside".into()),
                }
            }
        }
    }

    /// Bind the daemon's own API (built after the services, on the unix app) and deliver what is due. Until then a merge answers
    /// 503 HOST_UNAVAILABLE.
    pub fn attach_api(self: &Rc<Self>, api: Rc<dyn DaemonApi>) {
        self.api.replace(Some(api.clone()));
        let before = self.unsubscribe.take();
        if let Some(before) = before {
            before.off();
        }
        let weak = Rc::downgrade(self);
        let subscription = api.subscribe(Rc::new(move |event| {
            let Some(this) = weak.upgrade() else { return Ok(()) };
            if event.channel != "sessions" {
                return Ok(());
            }
            if event.r#type == "session.closed" {
                this.prune_orphans().detach();
            }
            if let Some(id) = json::get_str(&event.payload, &["id"])
                && !this.queued_for(id).is_empty()
            {
                this.drain(id);
            }
            Ok(())
        }));
        self.unsubscribe.replace(Some(subscription));
        self.publish(None);
        self.arm_recheck();
        self.prune_orphans().detach();
        self.drain_all();
        let listener = self.listener();
        if let Some(listener) = listener {
            listener.attach_api(api);
        }
    }

    /// Merges whose parent AND fork tabs are both closed: nobody can deliver or discard them any more, so they leave the outbox
    /// instead of staying in it forever (D-T2). Only once the tab records are known to have loaded. Runs from now, awaited or not.
    pub fn prune_orphans(self: &Rc<Self>) -> Promise<()> {
        if self.stopped.get() || !self.opts.sessions_loaded.as_ref().is_none_or(|loaded| loaded()) {
            return Promise::resolved(());
        }
        let gone = |id: &str| self.opts.sessions.get(id).is_none();
        let orphans: Vec<(SharedEntry, MergeOutboxEntry)> = self
            .all()
            .into_iter()
            .map(|entry| (entry.clone(), copy(&entry)))
            .filter(|(_, entry)| gone(&entry.parent_session_id) && gone(&entry.child_session_id))
            .collect();
        if orphans.is_empty() {
            return Promise::resolved(());
        }
        self.entries.borrow_mut().retain(|entry| !orphans.iter().any(|(orphan, _)| Rc::ptr_eq(orphan, entry)));
        for (_, entry) in &orphans {
            self.retry_at.borrow_mut().shift_remove(&entry.merge_id);
        }
        let merge_ids: Vec<&str> = orphans.iter().map(|(_, entry)| entry.merge_id.as_str()).collect();
        self.warn(&format!(
            "[lineage] merges whose parent and fork are both closed were dropped {}",
            inspect_fields(&[("mergeIds", merge_ids.into())])
        ));
        let touched: Vec<String> = orphans.into_iter().flat_map(|(_, entry)| [entry.parent_session_id, entry.child_session_id]).collect();
        let written = self.persist(&touched);
        rt::spawn(async move {
            written.await;
        })
    }

    /// Stop delivering, and the router with it; resolves once the queued outbox writes have landed. Fails as the router's stop does.
    pub async fn stop(&self) -> rt::Result<()> {
        self.stopped.set(true);
        let unsubscribe = self.unsubscribe.take();
        if let Some(unsubscribe) = unsubscribe {
            unsubscribe.off();
        }
        if let Some(recheck) = self.recheck.take() {
            recheck.clear();
        }
        let listener = self.listener();
        if let Some(listener) = listener {
            listener.stop().await?;
        }
        let writes = self.writes.borrow().clone();
        writes.await;
        Ok(())
    }

    /// Every merge the parents have not taken, for tests and the lineage read.
    pub fn pending(&self) -> Vec<PendingMergeBack> {
        self.entries.borrow().iter().map(|entry| pending_of(&entry.borrow())).collect()
    }

    /// The merges a session sent that are still pending, and those addressed to it.
    pub fn pending_for(&self, session_id: &str) -> Vec<PendingMergeBack> {
        self.entries.borrow().iter().map(|entry| entry.borrow()).filter(|entry| names(entry, session_id)).map(|entry| pending_of(&entry)).collect()
    }

    /// `GET …/lineage`: the session's parent, children (oldest first) and the merges waiting on or for it. Fails with a
    /// [`LineageError`].
    pub fn view(&self, session_id: &str) -> rt::Result<SessionLineageResponse> {
        let Some(session) = self.opts.sessions.get(session_id) else {
            return Err(LineageError::new("No chat session with that id.", LineageErrorCode::ThreadNotFound).into());
        };
        let lineage = session.lineage;
        let parent = lineage.as_ref().map(|lineage| {
            let found = self.opts.sessions.get(&lineage.parent_thread_id);
            LineageSessionRef {
                session_id: lineage.parent_thread_id.clone(),
                exists: found.is_some(),
                title: found.map_or_else(|| lineage.parent_thread_id.clone(), |found| found.title),
            }
        });
        let mut children: Vec<LineageChild> = self
            .opts
            .sessions
            .list(None)
            .into_iter()
            .filter_map(|child| {
                let lineage = child.lineage.clone().filter(|lineage| lineage.parent_thread_id == session_id)?;
                let chat_session_status = child.chat_session_status;
                let latest_turn_state = child.latest_turn.iter().flatten().map(|turn| turn.state).next();
                Some(LineageChild {
                    session: LineageSessionRef { session_id: child.id, title: child.title, exists: true },
                    relation: lineage.relation,
                    created_at: if lineage.created_at.is_empty() { child.created_at } else { lineage.created_at },
                    forked_from: lineage.forked_from,
                    chat_session_status,
                    latest_turn_state,
                })
            })
            .collect();
        rt::sort::sort_by(&mut children, |a, b| intl::locale_compare(&a.created_at, &b.created_at));
        Ok(SessionLineageResponse {
            session_id: session_id.to_owned(),
            lineage,
            parent,
            children,
            pending_merges: self.pending_for(session_id),
        })
    }

    /// `POST …/merge-back` on the CHILD: send its result (`text`, else its final reply) to the parent, now when the parent is idle
    /// and nothing older waits for it, else once it is. Runs in the parent's lane, so it is ordered with every other delivery to
    /// that parent. `request`: the raw body, a `MergeBackRequest` checked here (`Null` reads as `{}`). Refusals are
    /// [`LineageError`]s.
    pub async fn merge_back(self: &Rc<Self>, child_id: &str, request: &Value) -> rt::Result<MergeBackResponse> {
        let api = self.require_api()?;
        let Some(child) = self.opts.sessions.get(child_id) else {
            return Err(LineageError::new("No chat session with that id.", LineageErrorCode::ThreadNotFound).into());
        };
        let rejected = |message: &str| LineageError::new(message, LineageErrorCode::CommandRejected);
        let invalid = |message: String| LineageError::new(message, LineageErrorCode::InvalidCommand);
        let Some(lineage) = &child.lineage else {
            return Err(rejected("This session was not forked or delegated from another one.").into());
        };
        let Some(parent) = self.opts.sessions.get(&lineage.parent_thread_id) else {
            return Err(rejected("The session this one came from was closed.").into());
        };
        // `null` reads as absent.
        let field = |key: &str| json::get(request, &[key]).filter(|value| !value.is_null());
        let merge_id = match caller_merge_id(field("commandId"))? {
            Some(id) => id,
            None => self.opts.new_id.as_ref().map_or_else(crypto::random_uuid, |new_id| new_id()),
        };
        if let Some(known) = self.find(&merge_id) {
            let parent_session_id = known.borrow().parent_session_id.clone();
            return Ok(MergeBackResponse { parent_session_id, delivery: MergeBackDelivery::Queued, merge_id, seq: None });
        }
        let text = match field("text") {
            Some(Value::String(text)) => str16::trim(text).to_owned(),
            Some(_) => return Err(invalid("text must be a string.".into()).into()),
            None => final_reply_of(&self.read_thread(&*api, child_id).await?),
        };
        if text.is_empty() {
            return Err(rejected("There is no reply to merge back yet: nothing finished in this session.").into());
        }
        let mode = match field("interactionMode").map(Value::as_str) {
            None => None,
            Some(Some("default")) => Some(InteractionModeRecord::Default),
            Some(Some("plan")) => Some(InteractionModeRecord::Plan),
            Some(_) => return Err(invalid("interactionMode must be \"default\" or \"plan\".".into()).into()),
        };
        // SOCKET-TRUSTED (`MergeBackRequest::caused_by`; the remote transport strips it): the merge's turn is agent-caused, one hop on
        // in the fork's exchange (§8.4). Past the cap, refused.
        let caused_by = match field("causedBy") {
            None => None,
            Some(value) => {
                let caused_by = parse_caused_by(value).ok_or_else(|| invalid("causedBy must be {threadId, exchangeId, hop}.".into()))?;
                if caused_by.thread_id != child_id {
                    return Err(invalid("causedBy.threadId must be the session merging back.".into()).into());
                }
                if exceeds_exchange_limit(caused_by.hop) {
                    return Err(LineageError::new(
                        format!("This exchange reached its limit of {MAX_EXCHANGE_HOPS} agent-caused turns; summarise for your user instead."),
                        LineageErrorCode::ExchangeLimit,
                    )
                    .into());
                }
                Some(CausedByRecord { thread_id: caused_by.thread_id, exchange_id: caused_by.exchange_id, hop: caused_by.hop })
            }
        };
        let length = str16::len(&text);
        if length > MERGE_BACK_MAX_TEXT_CHARS {
            return Err(invalid(format!("The text to merge back is {length} characters; at most {MERGE_BACK_MAX_TEXT_CHARS} fit in a message.")).into());
        }
        let entry = share(MergeOutboxEntry {
            merge_id: merge_id.clone(),
            parent_session_id: parent.id.clone(),
            child_session_id: child_id.to_owned(),
            input: build_merge_back_message(&child.title, lineage.relation, &text),
            queued_at: self.now().to_iso_string()?,
            state: MergeOutboxEntryState::Queued,
            attempts: 0,
            interaction_mode: mode.filter(|mode| *mode == InteractionModeRecord::Plan),
            caused_by,
            key_order: rt::KeyOrder::of(&["mergeId", "parentSessionId", "childSessionId", "input", "queuedAt", "state", "attempts", "interactionMode"]),
            ..Default::default()
        });
        let (this, parent_id, touched) = (self.clone(), parent.id.clone(), [parent.id.clone(), child_id.to_owned()]);
        let response = self
            .lane::<rt::Result<MergeBackResponse>>(&parent.id, async move {
                let answer = |delivery, seq| MergeBackResponse { parent_session_id: parent_id.clone(), delivery, merge_id: merge_id.clone(), seq };
                // A repeat that raced the first into the lane is the same merge.
                if this.has(&merge_id) {
                    return Ok(answer(MergeBackDelivery::Queued, None));
                }
                // Only with nothing older waiting for this parent: a newer merge never overtakes one.
                let head = if this.queued_for(&parent_id).is_empty() { this.ready_parent(&*api, &parent_id, false).await } else { None };
                if let Some(head) = head {
                    match this.deliver(&*api, &entry, &head, false).await {
                        Delivery::Sent { seq, command_id } => {
                            // Never queued, so no later deliver/discard can name it: nothing to remember.
                            this.notify_posted(&entry, &command_id, seq).await;
                            return Ok(answer(MergeBackDelivery::Sent, Some(seq)));
                        }
                        // The caller hears a refusal at once; nothing was queued for it, unless it is the host's deadline, a refusal of
                        // the moment: then it is queued, tried again later.
                        Delivery::Refused { message, retryable: false } => {
                            return Err(LineageError::new(message, LineageErrorCode::CommandRejected).into());
                        }
                        Delivery::Refused { message, .. } => this.note_retry(&entry, &message),
                        // Unavailable (the host restarting): queued like a busy parent's.
                        Delivery::Busy | Delivery::Unavailable => {}
                    }
                }
                this.entries.borrow_mut().push(entry.clone());
                if !this.persist(&touched).await {
                    // Never answer "queued" for a merge that is not on disk: a restart would lose it.
                    this.remove(&entry);
                    this.publish(Some(&touched));
                    return Err(LineageError::new(
                        "Orquester could not save the merge to deliver later; try again in a moment.",
                        LineageErrorCode::HostUnavailable,
                    )
                    .into());
                }
                this.arm_recheck();
                Ok(answer(MergeBackDelivery::Queued, None))
            })
            .await?;
        if response.delivery == MergeBackDelivery::Queued {
            self.drain(&parent.id);
            // The drain looks at the receiver as it is now, before the caller goes on (as a JS caller's `await` resumes after it).
            rt::promise::after_microtasks(1).await;
        }
        Ok(response)
    }

    /// `POST …/merge-back/:mergeId` from the fork that sent a pending merge or the parent it is addressed to: `deliver` sends it now,
    /// whatever the parent is doing: an ordinary `/turn`, so a running turn is steered, as any message sent then would be (the one
    /// way past a parent whose goal keeps it busy); a failed merge is tried afresh. `discard` drops it. `request`: the raw body, a
    /// `MergeBackActionRequest` checked here. Refusals are [`LineageError`]s.
    pub async fn act_on_merge(self: &Rc<Self>, session_id: &str, merge_id: &str, request: &Value) -> rt::Result<MergeBackActionResponse> {
        let action = json::get_str(request, &["action"]);
        if action != Some("deliver") && action != Some("discard") {
            return Err(LineageError::new("action must be \"deliver\" or \"discard\".", LineageErrorCode::InvalidCommand).into());
        }
        let Some(entry) = self.find_for(merge_id, session_id) else {
            return Err(LineageError::new("No pending merge with that id for this session.", LineageErrorCode::ThreadNotFound).into());
        };
        let parent_id = entry.borrow().parent_session_id.clone();
        let (this, session_id, merge_id) = (self.clone(), session_id.to_owned(), merge_id.to_owned());
        if action == Some("discard") {
            return self
                .lane(&parent_id, async move {
                    // Looked up again in the lane: a drain may have delivered it meanwhile, and the answer is what happened to it, never
                    // "discarded" for a message the parent has.
                    let Some(current) = this.find_for(&merge_id, &session_id) else { return this.settled_outcome(&merge_id) };
                    let current = copy(&current);
                    // The router records the discard first (a reply dropped, a message that never ran).
                    let listener = this.listener();
                    if let Some(listener) = listener {
                        let _ = listener.discarded(&current, &session_id).await;
                    }
                    this.remove_id(&merge_id);
                    this.retry_at.borrow_mut().shift_remove(&merge_id);
                    this.persist(&involved_in(&current)).await;
                    Ok(MergeBackActionResponse { merge_id, outcome: MergeBackActionOutcome::Discarded, seq: None })
                })
                .await;
        }
        let api = self.require_api()?;
        if self.opts.sessions.get(&parent_id).is_none() {
            return Err(LineageError::new("The session this merge is for was closed. Discard it instead.", LineageErrorCode::CommandRejected).into());
        }
        self.lane(&parent_id, async move {
            let Some(current) = this.find_for(&merge_id, &session_id) else { return this.settled_outcome(&merge_id) };
            let CopiedIds { parent_id, touched, subscribed } = CopiedIds::of(&current);
            let head = this.read_thread_head(&*api, &parent_id).await?;
            let summary = this.opts.sessions.get(&parent_id);
            let blocked = subscribed
                && match &summary {
                    None => true,
                    Some(summary) => !ReceiverGate::read(&head)?.accepts(summary, true),
                };
            let sent = if blocked { Delivery::Busy } else { this.deliver(&*api, &current, &head, true).await };
            match sent {
                Delivery::Busy => {
                    Err(LineageError::new("That chat cannot take a message yet. The message stays queued.", LineageErrorCode::TargetBusy).into())
                }
                Delivery::Unavailable => {
                    Err(LineageError::new("The agent host is restarting; the merge stays queued.", LineageErrorCode::HostUnavailable).into())
                }
                Delivery::Refused { message, .. } => {
                    mark_failed(&current, &message);
                    this.persist(&touched).await;
                    Err(LineageError::new(message, LineageErrorCode::CommandRejected).into())
                }
                Delivery::Sent { seq, command_id } => {
                    this.notify_posted(&current, &command_id, seq).await;
                    this.settle(&current, seq);
                    this.persist(&touched).await;
                    Ok(MergeBackActionResponse { merge_id, outcome: MergeBackActionOutcome::Sent, seq: Some(seq) })
                }
            }
        })
        .await
    }

    /// Resolves once nothing is in flight: every parent's delivery lane has drained and the queued outbox writes have landed. It
    /// loops while work keeps arriving, so work those steps start meanwhile is waited for too. It waits for in-flight work only,
    /// never for timers: a retry delay and the safety re-check's next tick are not work in flight. What the reply router does with a
    /// post it is told of is the router's (its own `when_idle`; wait for both while either has work).
    pub async fn when_idle(&self) {
        while self.has_work_in_flight() {
            let mut waiting: Vec<Promise<()>> = self.lanes.borrow().values().cloned().collect();
            waiting.push(self.writes.borrow().clone());
            for step in waiting {
                step.await;
            }
            // What the settled steps left to run (a lane taking itself off the list) runs before the next look.
            rt::promise::after_microtasks(1).await;
        }
    }

    /// True while a step is in flight (see [`Self::when_idle`]).
    pub fn has_work_in_flight(&self) -> bool {
        !self.lanes.borrow().is_empty() || self.pending_writes.get() > 0
    }

    /// The reply router's way in (§8.3): queue `entry` (a `message` for a target or a `reply` for a requester), persisted before
    /// posting. Send the oldest eligible entry now and keep the rest queued until the receiver can take them. A first refusal of a
    /// `message` that waiting will not cure takes it back out and fails with a [`LineageError`] (the sender hears it now, nothing
    /// was queued); one of a `reply` leaves it `failed` for the user. A repeat of a queued entry's id answers `Queued`.
    pub async fn enqueue(self: &Rc<Self>, entry: MergeOutboxEntry) -> rt::Result<EnqueueOutcome> {
        let api = self.require_api()?;
        let not_saved =
            || LineageError::new("Orquester could not save the message to deliver later; try again in a moment.", LineageErrorCode::HostUnavailable);
        if self.read_only.borrow().is_some() {
            return Err(not_saved().into());
        }
        let receiver = entry.parent_session_id.clone();
        let (this, receiver_id) = (self.clone(), receiver.clone());
        let result = self
            .lane::<rt::Result<EnqueueOutcome>>(&receiver, async move {
                if this.has(&entry.merge_id) {
                    return Ok(EnqueueOutcome::Queued);
                }
                // Delivered already (a repeat after it landed): never posted again under its base id.
                let landed = this.delivered.borrow().get(&entry.merge_id).copied();
                if let Some(seq) = landed {
                    return Ok(EnqueueOutcome::Sent { seq });
                }
                let touched = involved_in(&entry);
                let (held, is_message) = (entry.state == MergeOutboxEntryState::Failed, entry.kind == Some(MergeOutboxEntryKind::Message));
                let entry = share(entry);
                this.entries.borrow_mut().push(entry.clone());
                if !this.persist(&touched).await {
                    this.remove(&entry);
                    this.publish(Some(&touched));
                    return Err(not_saved().into());
                }
                // An entry handed in held (`Failed`: a reply held after a stop) waits for the user alone.
                let next = if held { None } else { this.next_delivery(&*api, &receiver_id).await };
                if let Some((next, head)) = next
                    && Rc::ptr_eq(&next, &entry)
                    && !this.vetoed(&entry).await
                {
                    match this.deliver(&*api, &entry, &head, false).await {
                        Delivery::Sent { seq, command_id } => {
                            this.notify_posted(&entry, &command_id, seq).await;
                            this.settle(&entry, seq);
                            this.persist(&touched).await;
                            return Ok(EnqueueOutcome::Sent { seq });
                        }
                        Delivery::Refused { message, retryable: false } if is_message => {
                            this.remove(&entry);
                            this.persist(&touched).await;
                            return Err(LineageError::new(message, LineageErrorCode::CommandRejected).into());
                        }
                        Delivery::Refused { message, retryable } => {
                            if retryable {
                                this.note_retry(&entry, &message);
                            } else {
                                mark_failed(&entry, &message);
                            }
                            this.persist(&touched).await;
                        }
                        Delivery::Busy | Delivery::Unavailable => {}
                    }
                }
                this.arm_recheck();
                Ok(EnqueueOutcome::Queued)
            })
            .await?;
        if result == EnqueueOutcome::Queued {
            self.drain(&receiver);
            // The drain looks at the receiver as it is now, before the caller goes on (as a JS caller's `await` resumes after it).
            rt::promise::after_microtasks(1).await;
        }
        Ok(result)
    }

    /// Whether an entry with this id waits in the queue.
    pub fn has(&self, merge_id: &str) -> bool {
        self.entries.borrow().iter().any(|entry| entry.borrow().merge_id == merge_id)
    }

    /// Take a queued entry back if no post of it has started (the router hands a waiter a reply it had queued for the requester,
    /// §8.3): true when it was still queued and is now gone. Runs in the receiver's lane, so it never races a drain posting it.
    pub async fn retract(self: &Rc<Self>, merge_id: &str) -> bool {
        let Some(entry) = self.find(merge_id) else { return false };
        let CopiedIds { parent_id, touched, .. } = CopiedIds::of(&entry);
        let (this, merge_id) = (self.clone(), merge_id.to_owned());
        self.lane(&parent_id, async move {
            let index = this.entries.borrow().iter().position(|other| other.borrow().merge_id == merge_id);
            let Some(index) = index else { return false };
            let taken = this.entries.borrow_mut().remove(index);
            if this.persist(&touched).await {
                this.retry_at.borrow_mut().shift_remove(&merge_id);
                return true;
            }
            // Not written: it stays queued (in memory and on disk) and is delivered as before.
            {
                let mut entries = this.entries.borrow_mut();
                let index = index.min(entries.len());
                entries.insert(index, taken);
            }
            this.publish(Some(&touched));
            false
        })
        .await
    }

    /// Look at `parent_id`'s queue again now, in the background (a deferral ended).
    pub fn kick(self: &Rc<Self>, parent_id: &str) {
        self.drain(parent_id);
    }

    /// The router holds a queued entry for the user (a reply waiting for a chat that was stopped): it stays in the queue, shown on
    /// both tabs with its reason, and is posted only by Deliver now, never at the receiver's next idle point. Runs in the
    /// receiver's lane, so never mid-post.
    pub async fn hold(self: &Rc<Self>, merge_id: &str, reason: &str) {
        let Some(entry) = self.find(merge_id) else { return };
        let parent_id = entry.borrow().parent_session_id.clone();
        let (this, merge_id, reason) = (self.clone(), merge_id.to_owned(), reason.to_owned());
        self.lane(&parent_id, async move {
            let Some(current) = this.find(&merge_id).filter(|entry| entry.borrow().state != MergeOutboxEntryState::Failed) else { return };
            this.hold_entry(&current, &reason).await;
        })
        .await
    }

    /// TS `drop` (a name Rust reserves on an `Rc`): the router drops an entry nobody can take any more (its receiver or its sender
    /// closed). No listener call.
    pub async fn drop_entry(self: &Rc<Self>, merge_id: &str) {
        let Some(entry) = self.find(merge_id) else { return };
        let CopiedIds { parent_id, touched, .. } = CopiedIds::of(&entry);
        let (this, merge_id) = (self.clone(), merge_id.to_owned());
        self.lane(&parent_id, async move {
            if !this.has(&merge_id) {
                return;
            }
            this.remove_id(&merge_id);
            this.retry_at.borrow_mut().shift_remove(&merge_id);
            this.persist(&touched).await;
        })
        .await
    }

    // Lookups. Every borrow ends inside them.

    fn all(&self) -> Vec<SharedEntry> {
        self.entries.borrow().clone()
    }

    fn find(&self, merge_id: &str) -> Option<SharedEntry> {
        self.entries.borrow().iter().find(|entry| entry.borrow().merge_id == merge_id).cloned()
    }

    /// The entry with this id when `session_id` is its receiver or its other chat.
    fn find_for(&self, merge_id: &str, session_id: &str) -> Option<SharedEntry> {
        let entries = self.entries.borrow();
        entries.iter().find(|entry| entry.borrow().merge_id == merge_id && names(&entry.borrow(), session_id)).cloned()
    }

    /// The parent's merges still waiting to be delivered (a failed one waits for the user), oldest first.
    fn queued_for(&self, parent_id: &str) -> Vec<SharedEntry> {
        let waits = |entry: &MergeOutboxEntry| entry.parent_session_id == parent_id && entry.state != MergeOutboxEntryState::Failed;
        self.entries.borrow().iter().filter(|entry| waits(&entry.borrow())).cloned().collect()
    }

    fn remove(&self, entry: &SharedEntry) {
        self.entries.borrow_mut().retain(|other| !Rc::ptr_eq(other, entry));
    }

    fn remove_id(&self, merge_id: &str) {
        self.entries.borrow_mut().retain(|other| other.borrow().merge_id != merge_id);
    }

    fn listener(&self) -> Option<Rc<dyn DeliveryListener>> {
        self.listener.borrow().clone()
    }

    fn require_api(&self) -> rt::Result<Rc<dyn DaemonApi>> {
        let api = self.api.borrow().clone();
        api.ok_or_else(|| LineageError::new("Orquester is still starting. Try again in a moment.", LineageErrorCode::HostUnavailable).into())
    }

    fn now(&self) -> Date {
        self.opts.now.as_ref().map_or_else(Date::now, |now| now())
    }

    fn now_ms(&self) -> i64 {
        self.now().ms().unwrap_or_default()
    }

    fn warn(&self, line: &str) {
        if let Some(logger) = &self.opts.logger {
            logger.warn(line);
        }
    }

    fn set_read_only(&self, why: String) {
        self.warn(&format!("[lineage] {why}; queued merges are off until the next restart"));
        self.read_only.replace(Some(why));
    }

    /// What happened to a merge no longer pending: delivered (said with its seq), else not found.
    fn settled_outcome(&self, merge_id: &str) -> rt::Result<MergeBackActionResponse> {
        let seq = self.delivered.borrow().get(merge_id).copied();
        if seq.is_some() {
            return Ok(MergeBackActionResponse { merge_id: merge_id.to_owned(), outcome: MergeBackActionOutcome::Sent, seq });
        }
        Err(LineageError::new("That merge was already delivered or discarded.", LineageErrorCode::ThreadNotFound).into())
    }

    /// A merge the parent took: off the queue, and remembered as delivered for a late action on it.
    fn settle(&self, entry: &SharedEntry, seq: i64) {
        let merge_id = entry.borrow().merge_id.clone();
        self.remove_id(&merge_id);
        self.retry_at.borrow_mut().shift_remove(&merge_id);
        let mut delivered = self.delivered.borrow_mut();
        delivered.insert(merge_id, seq);
        if delivered.len() > DELIVERED_MEMORY {
            delivered.shift_remove_index(0);
        }
    }

    /// Runs `task` in `parent_id`'s lane, once every step before it there has settled; never before the caller goes on. It runs to
    /// its end, awaited or not.
    fn lane<T: Clone + 'static>(self: &Rc<Self>, parent_id: &str, task: impl Future<Output = T> + 'static) -> Promise<T> {
        let before = self.lanes.borrow().get(parent_id).cloned();
        let tail = Deferred::new();
        self.lanes.borrow_mut().insert(parent_id.to_owned(), tail.promise());
        let (this, parent_id) = (self.clone(), parent_id.to_owned());
        rt::spawn(async move {
            match before.filter(|before| !before.is_settled()) {
                Some(before) => before.await,
                None => rt::promise::after_microtasks(1).await,
            }
            let result = task.await;
            rt::spawn(async move {
                // The caller hears the result first, then the lane is free.
                rt::promise::after_microtasks(1).await;
                tail.resolve(());
                let mut lanes = this.lanes.borrow_mut();
                if lanes.get(&parent_id).is_some_and(|last| last.ptr_eq(&tail.promise())) {
                    lanes.shift_remove(&parent_id);
                }
            })
            .detach();
            result
        })
    }

    async fn read_thread(&self, api: &dyn DaemonApi, session_id: &str) -> rt::Result<Value> {
        let res = api.request(DaemonMethod::Get, &agent_chat_routes::thread(session_id), DaemonRequestOptions::default()).await?;
        if res.status >= 400 || json::get_str(&res.body, &["kind"]) != Some("snapshot") {
            return Err(unreadable().into());
        }
        let Value::Object(mut body) = res.body else { return Err(unreadable().into()) };
        Ok(body.remove("thread").unwrap_or_default())
    }

    /// The thread's head (`thread_head_of`), as it came: what the delivery checks read, never the whole window.
    async fn read_thread_head(&self, api: &dyn DaemonApi, session_id: &str) -> rt::Result<Value> {
        let res = api.request(DaemonMethod::Get, &agent_chat_routes::thread_head(session_id), DaemonRequestOptions::default()).await?;
        if res.status >= 400 || !json::truthy_opt(json::get(&res.body, &["head"])) {
            return Err(unreadable().into());
        }
        Ok(res.body)
    }

    /// The receiver's head when it takes a message now.
    async fn ready_parent(&self, api: &dyn DaemonApi, parent_id: &str, allow_steer: bool) -> Option<Value> {
        let summary = self.opts.sessions.get(parent_id)?;
        let head = self.read_thread_head(api, parent_id).await.ok()?;
        ReceiverGate::read(&head).ok()?.accepts(&summary, allow_steer).then_some(head)
    }

    /// A merge waiting for idle must not stall direct messages to a long-running turn.
    async fn next_delivery(&self, api: &dyn DaemonApi, parent_id: &str) -> Option<(SharedEntry, Value)> {
        let head = self.ready_parent(api, parent_id, true).await?;
        let mut queued = self.queued_for(parent_id).into_iter();
        let entry = if has_active_turn(&head) { queued.find(|entry| can_steer(&entry.borrow())) } else { queued.next() };
        Some((entry?, head))
    }

    /// Post one entry's `/turn`. `manual`: the user's Deliver now.
    async fn deliver(&self, api: &dyn DaemonApi, entry: &SharedEntry, head: &Value, manual: bool) -> Delivery {
        let entry = copy(entry);
        let command_id = attempt_command_id(&entry);
        let mut body = Map::new();
        body.insert("commandId".into(), command_id.as_str().into());
        body.insert("input".into(), entry.input.as_str().into());
        // Plan carries forward. Otherwise preserve the receiving chat's mode.
        if entry.interaction_mode == Some(InteractionModeRecord::Plan) {
            body.insert("interactionMode".into(), "plan".into());
        } else if let Some(mode) = head.get("interactionMode") {
            body.insert("interactionMode".into(), mode.clone());
        }
        // The marker that Orquester delivered it (T6-M3): a merge's own chip, else the one the entry carries (the thread-message or
        // reply chip).
        let context = match &entry.context {
            Some(context) => json::to_value(context),
            None => json::to_value(&[merge_back_context(&entry.merge_id)]),
        };
        body.insert("context".into(), context);
        if let Some(attachments) = entry.extra.get("attachments").filter(|list| list.as_array().is_some_and(|list| !list.is_empty())) {
            body.insert("attachments".into(), attachments.clone());
        }
        // The exchange the turn belongs to (§8.4); socket-trusted, this is the daemon itself.
        if let Some(caused_by) = &entry.caused_by {
            body.insert("causedBy".into(), json::to_value(caused_by));
        }
        if matches!(entry.kind, Some(MergeOutboxEntryKind::Message | MergeOutboxEntryKind::Reply)) && entry.subscription_id.is_some() {
            body.insert(if manual || can_steer(&entry) { "ifReady" } else { "ifIdle" }.into(), true.into());
        }
        let path = agent_chat_command_path(&entry.parent_session_id, AgentChatCommandName::Turn);
        let opts = DaemonRequestOptions { body: Some(body.into()), ..Default::default() };
        let Ok(res) = api.request(DaemonMethod::Post, &path, opts).await else { return Delivery::Unavailable };
        if res.status < 400 {
            return Delivery::Sent { seq: json::get_int(&res.body, &["seq"]).unwrap_or(0), command_id };
        }
        let error = json::get(&res.body, &["error"]).unwrap_or(&Value::Null);
        let code = json::get_str(error, &["code"]);
        if res.status == 503 || code == Some(AgentChatErrorCode::HostUnavailable.as_str()) {
            return Delivery::Unavailable;
        }
        // Neither delivery precondition records a refusal. Retry under the same command id.
        if res.status == 409 && code == Some(TURN_NOT_IDLE.as_str()) {
            return Delivery::Busy;
        }
        Delivery::Refused {
            message: json::get_str(error, &["message"]).map_or_else(|| format!("The parent refused the message ({}).", res.status), str::to_owned),
            // Only the refusal of a moment is retried: the host's post-gate deadline (409 COMMAND_REJECTED marked `detail.reason:
            // "deadline"`; never recorded as a receipt). Any other refusal of a `/turn` is the thread's own state (an unreadable log, a
            // session in error the user must stop, an invalid body) and does not pass by waiting: failed at once, its reason shown, for
            // the user to retry or discard. (A `/turn` during a compaction is queued by the host, never refused, and a merge is never
            // `/compact`.)
            retryable: res.status == 409 && is_deadline_refusal(error),
        }
    }

    /// Tell the router a turn landed, before the entry leaves the queue.
    async fn notify_posted(&self, entry: &SharedEntry, command_id: &str, seq: i64) {
        let Some(listener) = self.listener() else { return };
        let entry = copy(entry);
        if let Err(error) = listener.posted(&entry, command_id, seq).await {
            self.warn(&format!("[lineage] the reply router could not record a delivery {error:?}"));
        }
    }

    /// The listener's [`DeliveryListener::post_veto`] on an entry about to be posted, applied: true when it must not be posted now
    /// (held for the user, dropped, or deferred). Runs in the lane.
    async fn vetoed(self: &Rc<Self>, entry: &SharedEntry) -> bool {
        let current = copy(entry);
        match self.listener().and_then(|listener| listener.post_veto(&current)) {
            None => return false,
            Some(PostVeto::Hold { reason }) => self.hold_entry(entry, &reason).await,
            Some(PostVeto::Drop) => {
                self.remove_id(&current.merge_id);
                self.retry_at.borrow_mut().shift_remove(&current.merge_id);
                self.persist(&involved_in(&current)).await;
            }
            Some(PostVeto::Defer) => {}
        }
        true
    }

    async fn hold_entry(self: &Rc<Self>, entry: &SharedEntry, reason: &str) {
        let touched = {
            let mut entry = entry.borrow_mut();
            entry.state = MergeOutboxEntryState::Failed;
            entry.held = Some(true);
            entry.error = Some(refusal_text(reason));
            self.retry_at.borrow_mut().shift_remove(&entry.merge_id);
            involved_in(&entry)
        };
        self.persist(&touched).await;
    }

    /// A deadline refusal: counted, said, and tried again once the retry delay has passed.
    fn note_retry(&self, entry: &SharedEntry, message: &str) {
        let merge_id = {
            let mut entry = entry.borrow_mut();
            entry.attempts += 1;
            entry.error = Some(refusal_text(message));
            entry.merge_id.clone()
        };
        let delay = self.opts.retry_delay_ms.or(self.opts.recheck_ms).unwrap_or(DEFAULT_RECHECK_MS);
        let at = self.now_ms() + delay;
        self.retry_at.borrow_mut().insert(merge_id, at);
    }

    fn drain_all(self: &Rc<Self>) {
        let parents: IndexSet<String> = self.entries.borrow().iter().map(|entry| entry.borrow().parent_session_id.clone()).collect();
        for parent_id in parents {
            self.drain(&parent_id);
        }
    }

    /// Serialize deliveries and coalesce concurrent wakeups for this chat. Runs in the background.
    fn drain(self: &Rc<Self>, parent_id: &str) {
        if !self.drain_waiting.borrow_mut().insert(parent_id.to_owned()) {
            return;
        }
        let (this, id) = (self.clone(), parent_id.to_owned());
        // Boxed: a drain starts another.
        let step: LocalBoxFuture<'static, ()> = Box::pin(async move {
            this.drain_waiting.borrow_mut().shift_remove(&id);
            this.drain_once(&id).await;
        });
        self.lane(parent_id, step).detach();
    }

    async fn drain_once(self: &Rc<Self>, parent_id: &str) {
        let api = self.api.borrow().clone();
        let Some(api) = api.filter(|_| !self.stopped.get()) else { return };
        if self.queued_for(parent_id).is_empty() {
            return;
        }
        if self.opts.sessions.get(parent_id).is_none() {
            // The parent tab was closed: nothing will take these. Kept, failed and said so, for the fork to see and discard, never dropped
            // behind a caller told "queued".
            for queued in self.queued_for(parent_id) {
                let mut queued = queued.borrow_mut();
                queued.state = MergeOutboxEntryState::Failed;
                queued.error = Some("The session this merge was for was closed.".into());
            }
            self.warn(&format!("[lineage] merges for a closed parent marked failed {}", inspect_fields(&[("parentId", parent_id.into())])));
            self.persist(&self.involved(parent_id)).await;
            return;
        }
        let Some((entry, head)) = self.next_delivery(&*api, parent_id).await else { return };
        let (merge_id, touched) = {
            let entry = entry.borrow();
            (entry.merge_id.clone(), [parent_id.to_owned(), entry.child_session_id.clone()])
        };
        // A retry after a deadline refusal waits out its delay: our own persist's tab update (and any other event meanwhile) is no reason
        // to try again at once, so attempts never run back to back. The safety re-check brings it round once the delay has passed.
        let due = self.retry_at.borrow().get(&merge_id).copied();
        if due.is_some_and(|due| self.now_ms() < due) {
            return;
        }
        if self.vetoed(&entry).await {
            // Held or dropped: the next one in line may go now.
            if !self.has(&merge_id) || entry.borrow().state == MergeOutboxEntryState::Failed {
                self.drain(parent_id);
            }
            return;
        }
        match self.deliver(&*api, &entry, &head, false).await {
            Delivery::Unavailable | Delivery::Busy => {}
            Delivery::Refused { message, retryable } => {
                self.note_retry(&entry, &message);
                let attempts = entry.borrow().attempts;
                if !retryable || attempts >= MAX_DRAIN_ATTEMPTS {
                    self.retry_at.borrow_mut().shift_remove(&merge_id);
                    entry.borrow_mut().state = MergeOutboxEntryState::Failed;
                    self.warn(&format!(
                        "[lineage] the parent refused a queued merge; kept as failed {}",
                        inspect_fields(&[
                            ("parentId", parent_id.into()),
                            ("mergeId", merge_id.into()),
                            ("attempts", attempts.into()),
                            ("reason", message.into()),
                        ])
                    ));
                }
                self.persist(&touched).await;
            }
            Delivery::Sent { seq, command_id } => {
                self.notify_posted(&entry, &command_id, seq).await;
                self.settle(&entry, seq);
                self.persist(&touched).await;
                // A steer may leave the very same turn ready for the next message, with no status change.
                if self.queued_for(parent_id).iter().any(|entry| can_steer(&entry.borrow())) {
                    self.drain(parent_id);
                }
            }
        }
    }

    /// Every session with a merge to or from `parent_id`'s queue.
    fn involved(&self, parent_id: &str) -> Vec<String> {
        let entries = self.entries.borrow();
        let children = entries.iter().map(|entry| entry.borrow()).filter(|entry| entry.parent_session_id == parent_id);
        std::iter::once(parent_id.to_owned()).chain(children.map(|entry| entry.child_session_id.clone())).collect()
    }

    fn arm_recheck(self: &Rc<Self>) {
        let ms = self.opts.recheck_ms.unwrap_or(DEFAULT_RECHECK_MS);
        if ms <= 0 || self.stopped.get() || self.recheck.borrow().is_some() || self.entries.borrow().is_empty() || self.api.borrow().is_none() {
            return;
        }
        let weak = Rc::downgrade(self);
        let timer = rt::time::set_interval(ms, move || {
            let Some(this) = weak.upgrade() else { return };
            this.prune_orphans().detach();
            if !this.entries.borrow().iter().any(|entry| entry.borrow().state != MergeOutboxEntryState::Failed) {
                if let Some(recheck) = this.recheck.take() {
                    recheck.clear();
                }
                return;
            }
            this.drain_all();
        });
        self.recheck.replace(Some(timer.unref()));
    }

    /// Tell the tabs what is pending for them (`SessionSummary::pending_merges`): the ones `touched`, or, with `None`, every tab with
    /// something pending and every one that had something before.
    fn publish(&self, touched: Option<&[String]>) {
        let Some(set) = &self.opts.set_pending_merges else { return };
        let mut ids: IndexSet<String> = touched.unwrap_or_default().iter().cloned().collect();
        if touched.is_none() {
            ids.extend(self.entries.borrow().iter().flat_map(|entry| involved_in(&entry.borrow())));
            ids.extend(self.published.borrow().iter().cloned());
        }
        for id in ids {
            let merges = self.pending_for(&id);
            if merges.is_empty() {
                self.published.borrow_mut().shift_remove(&id);
            } else {
                self.published.borrow_mut().insert(id.clone());
            }
            set(&id, merges);
        }
    }

    /// Written in order, the latest state each time; unreadable entries and unknown top-level keys go back as they came. Resolves
    /// false when the write failed (or the outbox is read-only this run).
    fn persist(self: &Rc<Self>, touched: &[String]) -> Promise<bool> {
        self.publish(Some(touched));
        if self.read_only.borrow().is_some() {
            return Promise::resolved(false);
        }
        self.entries.borrow().iter().for_each(|entry| entry.borrow().note_keys());
        let entries = self.entries.borrow().iter().map(copy).collect();
        let snapshot = serialize_merge_outbox(&MergeOutbox { entries, ..self.outbox_rest.borrow().clone() });
        let before = self.writes.borrow().clone();
        self.pending_writes.set(self.pending_writes.get() + 1);
        let this = self.clone();
        let attempt = rt::spawn(async move {
            before.await;
            match write_atomic(&this.opts.outbox_file, &snapshot).await {
                Ok(()) => true,
                Err(error) => {
                    this.warn(&format!("[lineage] could not write the merge outbox {error:?}"));
                    false
                }
            }
        });
        let (this, written) = (self.clone(), attempt.clone());
        self.writes.replace(rt::spawn(async move {
            written.await;
            this.pending_writes.set(this.pending_writes.get() - 1);
        }));
        attempt
    }
}

fn share(entry: MergeOutboxEntry) -> SharedEntry {
    Rc::new(RefCell::new(entry))
}
/// The entry as it is now, for what must not hold it borrowed.
fn copy(entry: &SharedEntry) -> MergeOutboxEntry {
    entry.borrow().clone()
}

/// What an action on an entry names, copied out of it.
struct CopiedIds {
    parent_id: String,
    /// [`involved_in`].
    touched: [String; 2],
    /// It belongs to a reply subscription.
    subscribed: bool,
}
impl CopiedIds {
    fn of(entry: &SharedEntry) -> Self {
        let entry = entry.borrow();
        Self {
            parent_id: entry.parent_session_id.clone(),
            touched: involved_in(&entry),
            subscribed: entry.subscription_id.as_ref().is_some_and(|id| !id.is_empty()),
        }
    }
}

/// The receiver and the other chat.
fn involved_in(entry: &MergeOutboxEntry) -> [String; 2] {
    [entry.parent_session_id.clone(), entry.child_session_id.clone()]
}
fn names(entry: &MergeOutboxEntry, session_id: &str) -> bool {
    entry.parent_session_id == session_id || entry.child_session_id == session_id
}

/// A refusal as an entry keeps it.
fn refusal_text(message: &str) -> String {
    str16::slice(message, 0, 2_000).into_owned()
}
fn mark_failed(entry: &SharedEntry, message: &str) {
    let mut entry = entry.borrow_mut();
    entry.state = MergeOutboxEntryState::Failed;
    entry.attempts += 1;
    entry.error = Some(refusal_text(message));
}

fn unreadable() -> LineageError {
    LineageError::new("The session's conversation could not be read. Try again in a moment.", LineageErrorCode::HostUnavailable)
}

/// How one post of an entry ended.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Delivery {
    Sent { seq: i64, command_id: String },
    /// A delivery precondition was refused. Retry without counting an attempt.
    Busy,
    Unavailable,
    Refused { message: String, retryable: bool },
}

/// How many times a merge the host refused for a deadline (`is_deadline_refusal`) is tried, a retry delay apart, before it is marked
/// failed for the user to deliver or discard.
pub const MAX_DRAIN_ATTEMPTS: i64 = 3;

/// How many delivered merges are remembered for a late deliver/discard on them.
const DELIVERED_MEMORY: usize = 256;

/// The longest merge id a caller may choose (UTF-16 units): room is left for an attempt suffix.
pub const MAX_MERGE_ID_CHARS: usize = 180;

/// The `/turn` command id of a merge's current attempt. The host keeps a receipt per command id and REPLAYS a recorded rejection for
/// the same id, so a retry after a refusal must be a new command: the first attempt is the merge's own id and each refused attempt
/// moves it on (`<mergeId>:<n>`). A re-post after a 503 (nothing was recorded) keeps the id it had, and so does a re-post after a
/// crash between the send and the queue's write: the host's receipt answers it.
pub fn attempt_command_id(entry: &MergeOutboxEntry) -> String {
    if entry.attempts == 0 { entry.merge_id.clone() } else { format!("{}:{}", entry.merge_id, entry.attempts) }
}

/// 0600, tmp + rename: a crash leaves the old queue or the new one, never half of one.
async fn write_atomic(path: &str, content: &str) -> rt::Result<()> {
    fs::mkdir(&path::dirname(path), fs::MkdirOptions::RECURSIVE).await?;
    let tmp = format!("{path}.{}.tmp", crypto::random_uuid());
    let written = async {
        fs::write_file_with(&tmp, content, fs::WriteFileOptions::new().mode(0o600)).await?;
        fs::rename(&tmp, path).await
    }
    .await;
    if written.is_err() {
        let _ = fs::rm(&tmp, fs::RmOptions::FORCE).await;
    }
    written
}

/// Also steer direct messages queued by an earlier daemon, before the flag existed.
fn can_steer(entry: &MergeOutboxEntry) -> bool {
    entry.subscription_id.is_some()
        && match entry.kind {
            Some(MergeOutboxEntryKind::Message) => entry.steer != Some(false),
            Some(MergeOutboxEntryKind::Reply) => entry.steer == Some(true),
            _ => false,
        }
}

fn pending_of(entry: &MergeOutboxEntry) -> PendingMergeBack {
    let body = match entry.kind {
        Some(MergeOutboxEntryKind::Reply | MergeOutboxEntryKind::Message) => parse_thread_message(&entry.input).map(|message| message.body),
        _ => parse_merge_back_message(&entry.input).map(|message| message.body),
    };
    let body = body.unwrap_or_else(|| entry.input.clone());
    PendingMergeBack {
        kind: entry.kind.map(|kind| match kind {
            MergeOutboxEntryKind::Merge => PendingMergeBackKind::Merge,
            MergeOutboxEntryKind::Reply => PendingMergeBackKind::Reply,
            MergeOutboxEntryKind::Message => PendingMergeBackKind::Message,
        }),
        merge_id: entry.merge_id.clone(),
        parent_session_id: entry.parent_session_id.clone(),
        child_session_id: entry.child_session_id.clone(),
        queued_at: entry.queued_at.clone(),
        state: if entry.state == MergeOutboxEntryState::Failed { PendingMergeBackState::Failed } else { PendingMergeBackState::Queued },
        preview: if str16::len(&body) > MERGE_PREVIEW_CHARS {
            format!("{}…", str16::slice(&body, 0, MERGE_PREVIEW_CHARS as i64 - 1))
        } else {
            body
        },
        attempts: entry.attempts,
        error: entry.error.clone().filter(|error| !error.is_empty()),
        held: entry.held == Some(true),
        origin: rt::Origin::new(),
    }
}

/// A caller's merge id (`MergeBackRequest::command_id`): absent, the service mints one; else 1 to [`MAX_MERGE_ID_CHARS`] characters
/// without `:`, the separator of the retry ids [`attempt_command_id`] derives, which a caller's own id must never collide with.
/// Anything else is refused, never silently replaced (that would lose the caller's idempotency).
fn caller_merge_id(value: Option<&Value>) -> rt::Result<Option<String>> {
    let Some(value) = value else { return Ok(None) };
    let valid = |id: &&str| !str16::trim(id).is_empty() && str16::len(id) <= MAX_MERGE_ID_CHARS && !id.contains(':');
    match value.as_str().filter(valid) {
        Some(id) => Ok(Some(id.to_owned())),
        None => Err(LineageError::new(
            format!("commandId must be 1 to {MAX_MERGE_ID_CHARS} characters, without \":\"."),
            LineageErrorCode::InvalidCommand,
        )
        .into()),
    }
}

#[cfg(test)]
#[path = "lineage_test.rs"]
mod lineage_test;
