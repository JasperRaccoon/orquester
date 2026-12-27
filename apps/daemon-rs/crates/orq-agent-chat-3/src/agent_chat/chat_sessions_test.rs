//! Port of apps/daemon/src/agent-chat/chat-sessions.test.ts
//!
//! §5.2 tab records: the tolerant parse, the legacy `agent` migration, and the one per-project order that spans both kinds.
use super::super::session_router::{ChatAwareSessionManager, ChatSessionLifecycle};
use super::*;
use async_trait::async_trait;
use orq_api_5::api_pkg::{AgentEventRequest, CreateSessionRequest};
use orq_config_3::config_pkg::parse_sessions_config;
use orq_root_6::sessions::{ISessionManager, RenameSessionOptions};
use rt::abort::AbortSignal;
use rt::events::Subscription;
use rt::json::{Value, from_value, to_value};
use serde_json::json;
use std::cell::Cell;

fn chat_manager() -> Rc<ChatSessionManager> {
    ChatSessionManager::new(ChatSessionManagerOptions::default())
}

/// A manager and how often it asked for a write.
fn counting_manager() -> (Rc<ChatSessionManager>, Rc<Cell<usize>>) {
    let persists = Rc::new(Cell::new(0));
    let count = persists.clone();
    let chat = ChatSessionManager::new(ChatSessionManagerOptions { request_persist: Rc::new(move || count.set(count.get() + 1)) });
    (chat, persists)
}

fn chat_input(id: &str, order: i64) -> ChatSessionCreateInput {
    ChatSessionCreateInput {
        id: id.into(),
        ref_id: "claude".into(),
        title: format!("chat {id}"),
        project_path: "/w/p".into(),
        cwd: "/w/p".into(),
        order,
        account_id: "acc-1".into(),
        home: AgentChatHome::Account,
        ..Default::default()
    }
}

fn seed(chat: &ChatSessionManager, id: &str, order: i64) -> SessionSummary {
    chat.create(chat_input(id, order)).unwrap()
}

/// Every "updated" summary, as JSON.
fn updates_of(chat: &ChatSessionManager) -> Rc<RefCell<Vec<Value>>> {
    let updates: Rc<RefCell<Vec<Value>>> = Rc::default();
    let seen = updates.clone();
    chat.lifecycle.updated.on(move |summary| seen.borrow_mut().push(to_value(summary)));
    updates
}

/// The chat block of the first record, as JSON.
fn chat_record(chat: &ChatSessionManager) -> Value {
    to_value(&chat.records()[0].chat)
}

/// a created chat tab round-trips through its sessions.json record
#[test]
fn a_created_tab_round_trips_through_its_record() {
    let chat = chat_manager();
    seed(&chat, "t1", 0);
    let records = chat.records();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].kind, SessionRecordKind::AgentChat);
    assert_eq!(chat_record(&chat), json!({"threadId": "t1", "accountId": "acc-1", "home": "account", "lastSeq": 0}));

    let reloaded = chat_manager();
    reloaded.adopt(&records);
    let summary = reloaded.get("t1").unwrap();
    assert_eq!(summary.kind, RegistryKind::AgentChat);
    assert_eq!(summary.order, 0);
    assert_eq!(summary.account_id.as_deref(), Some("acc-1"));
    assert_eq!(reloaded.last_seq("t1"), 0);
}

/// one bad chat record never poisons the index
#[test]
fn one_bad_chat_record_never_poisons_the_index() {
    let row = |id: &str, order: i64, kind: &str, ref_id: &str| {
        json!({"id": id, "title": "t", "order": order, "projectPath": "/w/p", "refId": ref_id, "kind": kind, "cwd": "/w/p", "createdAt": "2026-09-21T00:00:00.000Z"})
    };
    let mut good = row("good", 0, "agent-chat", "claude");
    good["chat"] = json!({"threadId": "good", "accountId": "", "home": "system", "lastSeq": 3});
    let mut bad = row("bad", 1, "agent-chat", "claude");
    bad["chat"] = json!({"threadId": "bad", "accountId": "", "home": "nowhere", "lastSeq": 0});
    // The outer shape still throws (sessions.rs reads that as "skip orphan reaping"), but a record whose chat block is malformed drops that
    // ONE row.
    let parsed = parse_sessions_config(&json!({"version": 1, "sessions": [good, bad, row("terminal", 2, "shell", "bash")]})).unwrap();
    let ids: Vec<&str> = parsed.sessions.iter().map(|session| session.id.as_str()).collect();
    assert_eq!(ids, ["good", "terminal"], "the terminal beside a bad chat record survives");

    let chat = chat_manager();
    chat.adopt(&parsed.sessions);
    assert_eq!(chat.get("good").unwrap().id, "good");
    assert!(chat.get("bad").is_none());
    assert!(chat.get("terminal").is_none(), "a shell record is not a chat tab");
    assert_eq!(chat.last_seq("good"), 3);
}

/// a chat record without a chat block is skipped, not resurrected as a half-thread
#[test]
fn a_record_without_a_chat_block_is_skipped() {
    let chat = chat_manager();
    let record = json!({"id": "x", "title": "t", "order": 0, "projectPath": "/w/p", "refId": "claude", "kind": "agent-chat", "cwd": "/w/p", "createdAt": "2026-09-21T00:00:00.000Z"});
    chat.adopt(&[from_value(record).unwrap()]);
    assert!(chat.get("x").is_none());
}

/// closing a tab queues a DURABLE host-side delete
#[test]
fn closing_a_tab_queues_a_durable_delete() {
    // Regression: the cascade was fire-and-forget over the host socket. With the host down at close time no `thread.deleted` is ever written,
    // and §3.3's reconcile then finds an orphan with a cursor and a continuation marker and RESUMES it: a provider child and tokens spent for
    // a tab nobody has.
    let (chat, persists) = counting_manager();
    seed(&chat, "t1", 0);
    chat.close("t1");
    assert_eq!(chat.pending_thread_deletes(), ["t1"]);
    // It rides the index, so it survives the daemon restart in between.
    let reloaded = chat_manager();
    reloaded.adopt_pending_deletes(&chat.pending_thread_deletes());
    assert_eq!(reloaded.pending_thread_deletes(), ["t1"]);
    // …and is cleared only once the host answers.
    let before = persists.get();
    chat.resolve_thread_delete("t1");
    assert!(chat.pending_thread_deletes().is_empty());
    assert_eq!(persists.get(), before + 1, "the cleared queue is made durable too");
    chat.resolve_thread_delete("t1");
    assert_eq!(persists.get(), before + 1, "resolving twice does not churn the index");
}

/// a malformed queued id is dropped, never the whole queue
#[test]
fn a_malformed_queued_id_is_dropped() {
    let chat = chat_manager();
    chat.adopt_pending_deletes(&["good".into(), String::new(), "also-good".into()]);
    assert_eq!(chat.pending_thread_deletes(), ["good", "also-good"]);
}

/// lastSeq is monotonic: a stale frame cannot rewind a tab's cursor
#[test]
fn last_seq_is_monotonic() {
    let (chat, persists) = counting_manager();
    seed(&chat, "t1", 0);
    let base = persists.get();
    chat.note_seq("t1", 10);
    assert_eq!(chat.last_seq("t1"), 10);
    chat.note_seq("t1", 4);
    assert_eq!(chat.last_seq("t1"), 10);
    assert_eq!(persists.get(), base + 1, "only the advancing write persists");
}

fn fields(value: Value) -> AgentChatSessionSummaryFields {
    from_value(value).unwrap()
}

/// the derived §6.4 fields publish only when one actually moved
#[test]
fn derived_fields_publish_only_when_one_moved() {
    let chat = chat_manager();
    seed(&chat, "t1", 0);
    let updates = updates_of(&chat);
    assert!(chat.apply_fields("t1", &fields(json!({"chatSessionStatus": "running"}))).is_some());
    assert!(chat.apply_fields("t1", &fields(json!({"chatSessionStatus": "running"}))).is_none(), "no churn");
    assert!(chat.apply_fields("t1", &fields(json!({"chatSessionStatus": "running", "hasPendingApprovals": true}))).is_some());
    assert_eq!(updates.borrow().len(), 2);
    assert_eq!(updates.borrow()[1]["hasPendingApprovals"], true);
}

/// a delegated child's view rides the tab: republished when its model or preview text moves, cleared with null
#[test]
fn a_delegated_childs_view_rides_the_tab() {
    let chat = chat_manager();
    seed(&chat, "t1", 0);
    let updates = updates_of(&chat);
    let view = |model: &str, text: &str, at: &str| json!({"model": model, "preview": {"kind": "progress", "text": text, "at": at}});
    let apply = |view: Value| chat.apply_fields("t1", &fields(json!({"chatSessionStatus": "running", "delegateView": view})));
    let at = "2026-10-20T10:00:00.000Z";
    let first = view("gpt-5", "Reading the parser", at);
    assert!(apply(first.clone()).is_some());
    assert_eq!(to_value(&chat.get("t1"))["delegateView"], first);
    // The same words written later (a streaming message moves `at` alone): no broadcast.
    assert!(apply(view("gpt-5", "Reading the parser", "2026-10-20T10:00:05.000Z")).is_none());
    assert!(apply(view("gpt-5", "Ran the tests", at)).is_some());
    assert!(apply(view("gpt-5-mini", "Reading the parser", at)).is_some());
    // A host that stops sending it: cleared with an explicit null (clients merge field-wise).
    let without = fields(json!({"chatSessionStatus": "running"}));
    assert!(chat.apply_fields("t1", &without).is_some());
    assert_eq!(chat.get("t1").unwrap().delegate_view, Some(None));
    assert!(chat.apply_fields("t1", &without).is_none(), "null and absent are one fact");
    assert_eq!(updates.borrow().len(), 4);
}

/// the goal rides the tab and republishes only when it moves (goals §4.7)
#[test]
fn the_goal_rides_the_tab() {
    let chat = chat_manager();
    seed(&chat, "t1", 0);
    let updates = updates_of(&chat);
    let apply = |goal: &Value| chat.apply_fields("t1", &fields(json!({"chatSessionStatus": "ready", "goal": goal})));
    let goal = json!({"objective": "ship it", "status": "active", "continuing": true});
    assert!(apply(&goal).is_some());
    assert_eq!(to_value(&chat.get("t1"))["goal"], goal);
    assert!(apply(&goal).is_none(), "an equal goal from the next poll is no churn");
    for next in [
        json!({"objective": "ship it", "status": "active", "continuing": false}),
        json!({"objective": "ship it", "status": "paused", "continuing": false}),
        json!({"objective": "ship v2", "status": "paused", "continuing": false}),
        Value::Null,
    ] {
        assert!(apply(&next).is_some(), "{next}");
        assert_eq!(to_value(&chat.get("t1"))["goal"], next);
    }
    assert_eq!(updates.borrow().len(), 5);
    // An older host that does not report the field says "no goal" too.
    assert!(chat.apply_fields("t1", &fields(json!({"chatSessionStatus": "ready"}))).is_none(), "null and absent are one fact");
    assert!(chat.get("t1").unwrap().goal.clone().flatten().is_none());
}

// --- the router: one list, one order, across both kinds ---------------------

#[derive(Default)]
struct FakePty {
    lifecycle: SessionLifecycle,
    sessions: RefCell<IndexMap<String, SessionSummary>>,
    persisted: Cell<usize>,
}
impl FakePty {
    fn add(&self, id: &str, order: i64) {
        let summary = SessionSummary {
            id: id.into(),
            kind: RegistryKind::Shell,
            ref_id: "bash".into(),
            title: id.into(),
            project_path: "/w/p".into(),
            cwd: "/w/p".into(),
            cols: 80,
            rows: 24,
            status: SessionStatus::Running,
            order,
            created_at: "2026-09-21T00:00:00.000Z".into(),
            ..Default::default()
        };
        self.sessions.borrow_mut().insert(id.into(), summary);
    }
}
#[async_trait(?Send)]
impl ISessionManager for FakePty {
    fn lifecycle(&self) -> &SessionLifecycle {
        &self.lifecycle
    }
    async fn create(&self, _: CreateSessionRequest) -> Result<SessionSummary> {
        Err(rt::Error::new("not used"))
    }
    fn list(&self, project_path: Option<&str>) -> Vec<SessionSummary> {
        let sessions = self.sessions.borrow();
        sessions.values().filter(|session| project_path.is_none_or(|path| session.project_path == path)).cloned().collect()
    }
    fn get(&self, id: &str) -> Option<SessionSummary> {
        self.sessions.borrow().get(id).cloned()
    }
    async fn scrollback(&self, _: &str) -> String {
        "pty".into()
    }
    fn buffer(&self, _: &str) -> String {
        "pty".into()
    }
    fn activity(&self, _: &str) -> Option<SessionActivity> {
        None
    }
    fn agent_event(&self, _: &str, _: &AgentEventRequest) -> bool {
        false
    }
    fn input(&self, _: &str, _: &str) {}
    fn resize(&self, _: &str, _: i64, _: i64) {}
    async fn settle_resize(&self, _: &str, _: Option<AbortSignal>) {}
    fn rename(&self, _: &str, _: &str, _: RenameSessionOptions) -> Option<SessionSummary> {
        None
    }
    fn reorder(&self, project_path: &str, ids: &[String]) {
        for (index, id) in ids.iter().enumerate() {
            if let Some(session) = self.sessions.borrow_mut().get_mut(id).filter(|session| session.project_path == project_path) {
                session.order = index as i64;
            }
        }
    }
    fn close(&self, id: &str) -> bool {
        self.sessions.borrow_mut().shift_remove(id).is_some()
    }
    fn close_by_project_prefix(&self, _: &str) {}
    fn subscribe(&self, _: &str, _: Rc<dyn Fn(&str)>, _: Rc<dyn Fn(i64)>) -> Subscription {
        Subscription::new(|| {})
    }
    fn shutdown(&self) {}
    fn close_all(&self) {}
    async fn reattach(&self) -> Result<()> {
        Ok(())
    }
    fn live_account_ids(&self) -> IndexSet<String> {
        IndexSet::new()
    }
    fn persist_index_now(&self) {
        self.persisted.set(self.persisted.get() + 1);
    }
}

#[derive(Default)]
struct Hooks {
    /// Whether the tab was still open when its close was cascaded.
    closed: RefCell<Vec<(String, bool)>>,
    renamed: RefCell<Vec<(String, String)>>,
    chat: RefCell<Option<Rc<ChatSessionManager>>>,
}
#[async_trait(?Send)]
impl ChatSessionLifecycle for Hooks {
    async fn create(&self, _: CreateSessionRequest) -> Result<SessionSummary> {
        Err(rt::Error::new("not used"))
    }
    fn on_close(&self, id: &str) {
        let open = self.chat.borrow().as_ref().is_some_and(|chat| chat.has(id));
        self.closed.borrow_mut().push((id.into(), open));
    }
    fn on_rename(&self, id: &str, title: &str, _: RenameSessionOptions) {
        self.renamed.borrow_mut().push((id.into(), title.into()));
    }
}

fn make_router() -> (Rc<ChatAwareSessionManager>, Rc<FakePty>, Rc<ChatSessionManager>, Rc<Hooks>) {
    let (pty, chat, hooks) = (Rc::new(FakePty::default()), chat_manager(), Rc::new(Hooks::default()));
    *hooks.chat.borrow_mut() = Some(chat.clone());
    (ChatAwareSessionManager::new(pty.clone(), chat.clone(), hooks.clone()), pty, chat, hooks)
}

fn listed(router: &ChatAwareSessionManager) -> Vec<String> {
    router.list(Some("/w/p")).into_iter().map(|session| session.id).collect()
}

/// the tab strip is one list over both kinds, sorted by the shared order
#[test]
fn the_tab_strip_is_one_list_over_both_kinds() {
    let (router, pty, chat, _) = make_router();
    pty.add("bash-1", 0);
    seed(&chat, "chat-1", 1);
    pty.add("bash-2", 2);
    assert_eq!(listed(&router), ["bash-1", "chat-1", "bash-2"]);
    assert_eq!(router.next_order("/w/p"), 3);
}

/// reorder spans both kinds: a chat tab dragged between terminals lands there
#[test]
fn reorder_spans_both_kinds() {
    let (router, pty, chat, _) = make_router();
    pty.add("bash-1", 0);
    pty.add("bash-2", 1);
    seed(&chat, "chat-1", 2);
    router.reorder("/w/p", &["bash-1".into(), "chat-1".into(), "bash-2".into()]);
    assert_eq!(listed(&router), ["bash-1", "chat-1", "bash-2"]);
    assert_eq!(pty.persisted.get(), 1, "the moved chat order is made durable");
}

/// closing a chat tab cascades the host thread delete BEFORE forgetting it
#[test]
fn closing_a_chat_tab_cascades_first() {
    let (router, _, chat, hooks) = make_router();
    seed(&chat, "chat-1", 0);
    assert!(router.close("chat-1"));
    assert_eq!(*hooks.closed.borrow(), [("chat-1".to_owned(), true)]);
    assert!(router.get("chat-1").is_none());
}

/// renaming a chat tab appends the host's thread.meta-updated
#[test]
fn renaming_a_chat_tab_reaches_the_host() {
    let (router, _, chat, hooks) = make_router();
    seed(&chat, "chat-1", 0);
    let summary = router.rename("chat-1", "  Refactor  ", RenameSessionOptions::default());
    assert_eq!(summary.unwrap().title, "Refactor");
    assert_eq!(*hooks.renamed.borrow(), [("chat-1".to_owned(), "Refactor".to_owned())]);
}

/// a managed-hook agent-event for a CHAT session is accepted and ignored, never 404
#[test]
fn an_agent_event_for_a_chat_is_accepted() {
    // The account home's user-level settings.json carries the managed terminal hooks and a chat launch sets ORQUESTER_SESSION_ID too, so those
    // hooks fire with a chat session id. Answering 404 would make the hook look broken.
    let (router, _, chat, _) = make_router();
    seed(&chat, "chat-1", 0);
    let event: AgentEventRequest = from_value(json!({"source": "claude", "event": "Stop"})).unwrap();
    assert!(router.agent_event("chat-1", &event));
    assert!(!router.agent_event("nope", &event));
}

/// the PTY-only surface is inert for a chat tab
#[rt::test]
async fn the_pty_only_surface_is_inert_for_a_chat() {
    let (router, _, chat, _) = make_router();
    seed(&chat, "chat-1", 0);
    assert_eq!(router.scrollback("chat-1").await, "");
    assert_eq!(router.buffer("chat-1"), "");
    router.subscribe("chat-1", Rc::new(|_| {}), Rc::new(|_| {})).off();
    // …and untouched for a terminal.
    assert_eq!(router.buffer("bash-1"), "pty");
}

// --- §3.4 account switch ---------------------------------------------------

/// setAccount moves the summary AND the persisted chat block together
#[test]
fn set_account_moves_the_summary_and_the_block() {
    let (chat, persists) = counting_manager();
    seed(&chat, "t1", 0);
    let updates = updates_of(&chat);
    persists.set(0);

    let next = chat.set_account("t1", "acc-2", AgentChatHome::Account).unwrap();
    assert_eq!(next.account_id.as_deref(), Some("acc-2"));
    assert_eq!(updates.borrow().len(), 1, "one `updated` broadcast, so every client reconciles");
    assert_eq!(updates.borrow()[0]["accountId"], "acc-2");
    assert_eq!(persists.get(), 1, "sessions.json is rewritten");

    assert_eq!(chat_record(&chat), json!({"threadId": "t1", "accountId": "acc-2", "home": "account", "lastSeq": 0}));
    // The tab badge and the idle-account refresher both read `summary.account_id`.
    assert_eq!(chat.live_account_ids(), IndexSet::from(["acc-2".to_owned()]));
}

/// switching to the system identity drops the summary's account id
#[test]
fn switching_to_the_system_identity_drops_the_account_id() {
    let chat = chat_manager();
    seed(&chat, "t1", 0);
    let next = chat.set_account("t1", "", AgentChatHome::System).unwrap();
    assert_eq!(next.account_id, None, "absent, never an empty string");
    assert!(chat.live_account_ids().is_empty());
    assert_eq!(chat_record(&chat)["home"], "system");
}

/// a child tab's lineage round-trips through sessions.json; an old record has none
#[test]
fn a_childs_lineage_round_trips() {
    let chat = chat_manager();
    seed(&chat, "parent", 0);
    let lineage = json!({"parentThreadId": "parent", "relation": "fork", "createdAt": "2026-10-14T00:00:00.000Z"});
    chat.create(ChatSessionCreateInput { lineage: Some(from_value(lineage.clone()).unwrap()), ..chat_input("child", 1) }).unwrap();
    let (forked, persisted) = counting_manager();
    forked.adopt(&chat.records());
    assert!(forked.get("parent").unwrap().lineage.is_none());
    assert_eq!(to_value(&forked.get("child").unwrap().lineage), lineage);
    // The host's resolved fork point lands later, and is persisted.
    let resolved = json!({"parentThreadId": "parent", "relation": "fork", "forkedFrom": {"messageId": "m", "turnId": "t"}, "createdAt": "2026-10-14T00:00:01.000Z"});
    forked.set_lineage("child", &from_value(resolved).unwrap());
    assert_eq!(persisted.get(), 1);
    let reread = parse_sessions_config(&json!({"version": 1, "sessions": to_value(&forked.records())})).unwrap();
    let again = chat_manager();
    again.adopt(&reread.sessions);
    assert_eq!(to_value(&again.get("child").unwrap().lineage)["forkedFrom"], json!({"messageId": "m", "turnId": "t"}));
}

/// pending merges ride the summary, announced only on a change and never persisted
#[test]
fn pending_merges_ride_the_summary() {
    let chat = chat_manager();
    seed(&chat, "p", 0);
    let updates = updates_of(&chat);
    let merge = json!({"mergeId": "m", "parentSessionId": "p", "childSessionId": "c", "queuedAt": "t", "state": "queued", "preview": "x", "attempts": 0});
    let merges: Vec<PendingMergeBack> = vec![from_value(merge.clone()).unwrap()];
    chat.set_pending_merges("p", &merges);
    chat.set_pending_merges("p", &merges);
    assert_eq!(updates.borrow().len(), 1);
    assert_eq!(to_value(&chat.get("p"))["pendingMerges"], json!([merge]));
    assert!(to_value(&chat.records()[0]).get("pendingMerges").is_none());
    chat.set_pending_merges("p", &[]);
    assert_eq!(chat.get("p").unwrap().pending_merges, Some(vec![]));
    assert_eq!(updates.borrow().len(), 2);
    // The broadcast that clears it names the empty list: a client merging field-wise must drop its own.
    assert_eq!(updates.borrow()[1]["pendingMerges"], json!([]));
    // A tab that never had one announces nothing.
    seed(&chat, "q", 1);
    chat.set_pending_merges("q", &[]);
    assert_eq!(updates.borrow().len(), 2);
}

/// a chat running through an Agent Profile home still pins its account for the idle-account refresher
#[test]
fn a_profile_chat_still_pins_its_account() {
    // A Codex profile chat runs with CODEX_HOME = its prepared home, whose auth.json links to the account's: the tab keeps the ACCOUNT id, so
    // the refresher never refreshes that login under it.
    let chat = chat_manager();
    let input = ChatSessionCreateInput { ref_id: "codex".into(), account_id: "acc-9".into(), profile_id: Some("editor".into()), ..chat_input("p1", 0) };
    chat.create(input).unwrap();
    assert_eq!(chat.live_account_ids(), IndexSet::from(["acc-9".to_owned()]));
    chat.set_profile("p1", Some("research"));
    assert_eq!(chat.live_account_ids(), IndexSet::from(["acc-9".to_owned()]), "a profile switch is not an account switch");
}

/// The parsed index of one chat tab "t1" whose block carries `extra`.
fn adopted_with(chat: &ChatSessionManager, extra: Value) {
    let mut block = json!({"threadId": "t1", "accountId": "acc-1", "home": "account", "lastSeq": 0});
    for (key, value) in extra.as_object().unwrap() {
        block[key] = value.clone();
    }
    let record = json!({"id": "t1", "title": "chat", "order": 0, "projectPath": "/w/p", "refId": "claude", "kind": "agent-chat", "cwd": "/w/p", "createdAt": "2026-11-14T05:00:00.000Z", "chat": block});
    chat.adopt(&parse_sessions_config(&json!({"sessions": [record]})).unwrap().sessions);
}

/// a busy account switch is persisted on its record, keeps a newer daemon's fields, and clears with an explicit null
#[test]
fn a_busy_switch_is_persisted_and_cleared() {
    let state = json!({"commandId": "sw-1", "fromAccountId": "acc-1", "toAccountId": "acc-2", "startedAt": "2026-11-14T06:00:00.000Z", "step": "settling", "goal": null});
    let chat = chat_manager();
    let mut newer = state.clone();
    newer["newer"] = true.into();
    adopted_with(&chat, json!({"accountSwitch": newer}));
    assert_eq!(to_value(&chat.get("t1"))["accountSwitch"], state, "the summary carries the known fields only");
    let mut switching = state;
    switching["step"] = "switching".into();
    chat.set_account_switch("t1", Some(from_value::<ChatBusySwitchState>(switching).unwrap().into()));
    let record = &chat_record(&chat)["accountSwitch"];
    assert_eq!(record["step"], "switching");
    assert_eq!(record["newer"], true, "an unknown field survives the rewrite");
    chat.set_account_switch("t1", None);
    assert_eq!(chat.get("t1").unwrap().account_switch, Some(None));
    assert!(chat_record(&chat).get("accountSwitch").is_none());
}

/// a chat's usage-limit state is persisted on its record, keeps a newer daemon's fields, and clears with an explicit null
#[test]
fn a_usage_limit_is_persisted_and_cleared() {
    let limit = json!({
        "noticeId": "a1",
        "turnId": "t1",
        "detectedAt": "2026-10-20T12:00:00.000Z",
        "limitedAt": "2026-10-20T12:00:00.000Z",
        "resetAt": "2026-10-20T15:40:00.000Z",
        "accountId": "acc-1",
        "parked": false,
        "autoResume": "armed",
        "resumeAt": "2026-10-20T15:40:45.000Z"
    });
    let (chat, persisted) = counting_manager();
    let mut newer = limit.clone();
    newer["newer"] = true.into();
    adopted_with(&chat, json!({"usageLimit": newer}));
    assert_eq!(to_value(&chat.get("t1"))["usageLimit"], limit, "the summary carries the known fields only");
    let mut off = limit;
    off["autoResume"] = "off".into();
    off["resumeAt"] = Value::Null;
    off["userCancelled"] = true.into();
    let off: ChatUsageLimitState = from_value(off).unwrap();
    chat.set_usage_limit("t1", Some(off.clone()));
    let record = &chat_record(&chat)["usageLimit"];
    assert_eq!(record["autoResume"], "off");
    assert_eq!(record["newer"], true, "an unknown field survives the rewrite");
    assert_eq!(persisted.get(), 1);
    assert!(chat.set_usage_limit("t1", Some(off)).is_none(), "no change, no update");
    chat.set_usage_limit("t1", None);
    assert_eq!(chat.get("t1").unwrap().usage_limit, Some(None));
    assert!(chat_record(&chat).get("usageLimit").is_none());
    let failover = json!({"fromAccountId": "acc-1", "toAccountId": "acc-2", "at": "2026-10-20T12:01:00.000Z", "automatic": true});
    chat.set_limit_failover("t1", Some(from_value(failover).unwrap()));
    assert_eq!(chat.limit_failover_of("t1").unwrap().to_account_id, "acc-2");
    chat.set_limit_failover("t1", None);
    assert_eq!(chat.get("t1").unwrap().limit_failover, Some(None));
}

/// Not in the TS suite: a setter answers the tab as its listeners left it, and what it announced when one of them closed it.
#[test]
fn a_setter_answers_what_its_listeners_changed() {
    let chat = chat_manager();
    let (created, updated) = (chat.clone(), chat.clone());
    let activity: SessionActivity = from_value(json!({"state": "working"})).unwrap();
    let seen = activity.clone();
    chat.lifecycle.created.on(move |summary| _ = created.set_activity(&summary.id, Some(seen.clone())));
    chat.lifecycle.updated.on(move |summary| match summary.title.as_str() {
        "gone" => _ = updated.close(&summary.id),
        _ => _ = updated.set_activity(&summary.id, None),
    });
    assert_eq!(seed(&chat, "t1", 0).activity, Some(activity));
    assert_eq!(chat.rename("t1", "kept", "").unwrap().activity, None);
    assert_eq!(chat.rename("t1", "gone", "").unwrap().title, "gone");
    assert!(!chat.has("t1"));

    let pending = ChatSessionCreateInput { pending: true, ..chat_input("t2", 0) };
    assert!(chat.create(pending).unwrap().activity.is_some());
    assert_eq!(chat.confirm_created("t2").unwrap().activity, None);
}
