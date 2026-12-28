//! Port of apps/daemon/src/agent-chat/summary.test.ts
//!
//! the derived fields, the coarse bus events, and the pushes the protocol now produces instead of bells and hooks.
use super::*;
use orq_agent_chat_2::agent_chat::host_client::{
    AgentHostClient, AgentHostClientOptions, HostJsonResponse, HostOpenInit, HostStream, HostUnavailableError, RoutingHostClient,
};
use orq_agent_chat_2::agent_chat::host_directory::HostEndpoint;
use orq_agent_chat_3::agent_chat::chat_sessions::{ChatSessionCreateInput, ChatSessionManagerOptions};
use orq_api_5::api_pkg::{KnowledgeSessionOwner, SessionAttention};
use orq_config_3::config_pkg::AgentChatHome;
use rt::date::iso;
use rt::http::{Server, create_server};
use rt::testing::{TempDir, temp_dir};
use serde_json::json;
use std::task::{Context, Waker};

type Rows<T> = Rc<RefCell<Vec<T>>>;

struct Published {
    channel: String,
    r#type: String,
    payload: Value,
}

#[derive(Default)]
struct Bus(RefCell<Vec<Published>>);
impl SummaryBroadcaster for Bus {
    fn publish(&self, channel: &str, r#type: &str, payload: Value) {
        self.0.borrow_mut().push(Published { channel: channel.into(), r#type: r#type.into(), payload });
    }
}

#[derive(Default)]
struct Pushes {
    structural: RefCell<Vec<(String, &'static str)>>,
    /// `None`: a push service without `notify_approval_needed`.
    approvals: Option<RefCell<Vec<(String, String)>>>,
}
#[async_trait(?Send)]
impl SummaryPush for Pushes {
    async fn notify_structural(&self, session: &SessionSummary, r#type: ChatPushType) {
        self.structural.borrow_mut().push((session.id.clone(), r#type.as_str()));
    }
    fn has_notify_approval_needed(&self) -> bool {
        self.approvals.is_some()
    }
    async fn notify_approval_needed(&self, session: &SessionSummary, card_title: &str) -> rt::Result<()> {
        if let Some(approvals) = &self.approvals {
            approvals.borrow_mut().push((session.id.clone(), card_title.into()));
        }
        Ok(())
    }
}

/// The daemon's own cards, as each test sets them: per thread, `(id, name or title)`.
#[derive(Default)]
struct Cards {
    secrets: RefCell<IndexMap<String, Vec<(String, String)>>>,
    approvals: RefCell<IndexMap<String, Vec<(String, String)>>>,
}
impl Cards {
    fn rows(map: &RefCell<IndexMap<String, Vec<(String, String)>>>, thread_id: &str) -> Vec<(String, String)> {
        map.borrow().get(thread_id).cloned().unwrap_or_default()
    }
    fn add_approval(&self, thread_id: &str, id: &str, title: &str) {
        self.approvals.borrow_mut().entry(thread_id.into()).or_default().push((id.into(), title.into()));
    }
}
impl SummarySecretRequests for Cards {
    fn list(&self, thread_id: &str) -> Vec<SummarySecretRequest> {
        Self::rows(&self.secrets, thread_id).into_iter().map(|(request_id, name)| SummarySecretRequest { request_id, name }).collect()
    }
    fn approvals(&self, thread_id: &str) -> Vec<PendingToolApprovalTitle> {
        Self::rows(&self.approvals, thread_id)
            .into_iter()
            .map(|(approval_id, title)| PendingToolApprovalTitle { approval_id, title })
            .collect()
    }
}

struct Harness {
    service: Rc<AgentChatSummaryService>,
    chat: Rc<ChatSessionManager>,
    bus: Rc<Bus>,
    push: Rc<Pushes>,
    /// `Date.now()` of the next read.
    clock: Cell<i64>,
    /// Moves the clock while the host answers, as a slow read does.
    answer_at: Rc<Cell<Option<i64>>>,
    responses: Rc<RefCell<IndexMap<String, (i64, Value)>>>,
    server: Server,
    _dir: TempDir,
}

async fn harness() -> Harness {
    harness_with(false, |_| {}).await
}

/// `listeners` sets the optional listeners; `approval_pushes`: the push service has `notify_approval_needed`.
async fn harness_with(approval_pushes: bool, listeners: impl FnOnce(&mut AgentChatSummaryOptions)) -> Harness {
    rt::time::mock_now(1_000_000);
    let dir = temp_dir("orq-summary-");
    let socket_path = dir.join("host.sock");
    let responses: Rc<RefCell<IndexMap<String, (i64, Value)>>> = Rc::default();
    let answer_at: Rc<Cell<Option<i64>>> = Rc::default();
    let (answers, answered) = (responses.clone(), answer_at.clone());
    let server = create_server(move |req, res| {
        if let Some(at) = answered.get() {
            rt::time::mock_now(at);
        }
        let (status, body) = answers.borrow().get(&req.url().to_string()).cloned().unwrap_or((200, json!({})));
        res.write_head(status, [("content-type", "application/json")]).unwrap().end_with(json::stringify(&body));
    });
    server.listen(socket_path.as_str()).await.unwrap();
    let chat = ChatSessionManager::new(ChatSessionManagerOptions::default());
    let bus = Rc::new(Bus::default());
    let push = Rc::new(Pushes { approvals: approval_pushes.then(RefCell::default), ..Pushes::default() });
    let client = AgentHostClient::new(AgentHostClientOptions { socket_path, token: Rc::new(|| Some("tok".into())) });
    let mut opts = AgentChatSummaryOptions::new(Rc::new(client), chat.clone(), bus.clone(), push.clone());
    listeners(&mut opts);
    let service = AgentChatSummaryService::new(opts);
    Harness { service, chat, bus, push, clock: Cell::new(1_000_000), answer_at, responses, server, _dir: dir }
}

impl Harness {
    async fn read(&self, id: &str, fields: Value) {
        self.read_status(id, fields, 200).await;
    }
    async fn read_pending(&self, id: &str, mut fields: Value, pending_requests: Value) {
        fields["pendingRequests"] = pending_requests;
        self.read(id, fields).await;
    }
    async fn read_status(&self, id: &str, body: Value, status: i64) {
        rt::time::mock_now(self.clock.get());
        self.responses.borrow_mut().insert(format!("/threads/{}/summary", rt::uri::encode_uri_component(id)), (status, body));
        self.service.refresh_all().await;
    }
    async fn read_at(&self, clock: i64, id: &str, fields: Value) {
        self.clock.set(clock);
        self.read(id, fields).await;
    }
    fn tab(&self, id: &str) -> SessionSummary {
        self.chat.get(id).expect("the tab is open")
    }
    fn attention(&self, id: &str) -> Option<SessionAttention> {
        self.tab(id).activity.and_then(|activity| activity.attention)
    }
    fn stamp(&self, id: &str) -> Option<String> {
        self.tab(id).activity.expect("an activity").needs_attention_at.expect("a stamp field")
    }
    /// The payloads published on "sessions" under `type`.
    fn events(&self, r#type: &str) -> Vec<Value> {
        self.bus.0.borrow().iter().filter(|event| event.channel == "sessions" && event.r#type == r#type).map(|event| event.payload.clone()).collect()
    }
    fn pushes(&self) -> Vec<(String, &'static str)> {
        self.push.structural.borrow().clone()
    }
    fn approval_pushes(&self) -> Vec<(String, String)> {
        self.push.approvals.as_ref().expect("an approval push").borrow().clone()
    }
    async fn close(self) {
        self.server.close_all_connections();
        self.server.close().await.unwrap();
    }
}

fn pushed(id: &str, r#type: &'static str) -> (String, &'static str) {
    (id.into(), r#type)
}
fn titled(id: &str, title: &str) -> (String, String) {
    (id.into(), title.into())
}

fn tab_input(id: &str) -> ChatSessionCreateInput {
    ChatSessionCreateInput {
        id: id.into(),
        ref_id: "claude".into(),
        title: id.into(),
        project_path: "/w/p".into(),
        cwd: "/w/p".into(),
        order: 0,
        account_id: "acc-1".into(),
        home: AgentChatHome::Account,
        ..ChatSessionCreateInput::default()
    }
}

fn seed_tab(chat: &ChatSessionManager, id: &str) {
    chat.create(tab_input(id)).unwrap();
}

/// A Knowledge Graph worker chat's tab.
fn seed_worker(chat: &ChatSessionManager, id: &str) {
    let owner = SessionOwner::KnowledgeIndexer(KnowledgeSessionOwner { run_id: "kr1".into() });
    let path = format!("/plugin/workers/{id}");
    let input = ChatSessionCreateInput {
        title: "Knowledge indexer".into(),
        project_path: path.clone(),
        cwd: path,
        owner: Some(owner),
        ..tab_input(id)
    };
    chat.create(input).unwrap();
}

/// A running turn with nothing asked.
fn working() -> Value {
    json!({
        "chatSessionStatus": "running",
        "latestTurn": { "turnId": "a", "state": "running", "startedAt": "2026-09-21T00:00:00.000Z", "completedAt": null }
    })
}

/// a daemon restart NEVER pushes for state it is merely discovering
#[rt::test(paused)]
async fn a_daemon_restart_never_pushes_for_state_it_is_merely_discovering() {
    // Regression: after `systemctl restart orquester` (every deploy) the first poll tick reads each open tab's long-settled turn as a
    // brand-new "finished" attention and fired one Web Push per tab for work the user saw hours ago. The 30 s debounce is in-memory and resets
    // with the process, so it was no backstop.
    let h = harness().await;
    let settled_hours_ago = json!({
        "chatSessionStatus": "ready",
        "latestTurn": { "turnId": "a", "state": "completed", "startedAt": null, "completedAt": "2026-09-20T09:00:00.000Z" }
    });
    for id in ["t1", "t2", "t3"] {
        seed_tab(&h.chat, id);
        h.read(id, settled_hours_ago.clone()).await;
    }
    assert_eq!(h.pushes(), [], "no push for state the daemon is discovering");
    // ...but the tabs still get their activity, so the UI is correct immediately.
    assert_eq!(h.attention("t1"), Some(SessionAttention::Finished));
    assert_eq!(h.events("session.activity").len(), 3);
    // And a genuine transition after that still pushes.
    h.read("t1", json!({ "hasPendingApprovals": true })).await;
    assert_eq!(h.pushes(), [pushed("t1", "needs-input")]);
    h.close().await;
}

/// a knowledge indexer's worker chat never pushes
#[rt::test(paused)]
async fn a_knowledge_indexers_worker_chat_never_pushes() {
    let h = harness().await;
    seed_worker(&h.chat, "w1");
    seed_tab(&h.chat, "t1");
    for id in ["w1", "t1"] {
        h.read(id, json!({ "chatSessionStatus": "ready" })).await;
        h.read(id, json!({ "hasPendingApprovals": true })).await;
    }
    assert_eq!(h.attention("w1"), Some(SessionAttention::NeedsInput));
    assert!(!h.pushes().iter().any(|(id, _)| id == "w1"), "the worker chat never pushes");
    assert!(h.pushes().contains(&pushed("t1", "needs-input")), "an ordinary chat still does");
    h.close().await;
}

/// a re-adopted thread (after forget) also seeds silently
#[rt::test(paused)]
async fn a_re_adopted_thread_also_seeds_silently() {
    let h = harness().await;
    seed_tab(&h.chat, "t1");
    h.read("t1", json!({ "hasPendingApprovals": true })).await;
    h.read("t1", json!({ "chatSessionStatus": "running" })).await;
    let before = h.pushes().len();
    h.service.forget("t1");
    h.read("t1", json!({ "hasPendingApprovals": true })).await;
    assert_eq!(h.pushes().len(), before, "a host handover is not a new attention");
    h.close().await;
}

/// a continuing goal never feeds the drain's background-work view
#[rt::test(paused)]
async fn a_continuing_goal_never_feeds_the_drains_background_work_view() {
    // A Codex goal survives a drain-restart (the resume continues it), so it must never hold a deploy's handover open the way a subagent fleet
    // does.
    let h = harness().await;
    seed_tab(&h.chat, "t1");
    h.read("t1", json!({ "chatSessionStatus": "ready", "goal": { "objective": "ship it", "status": "active", "continuing": true } })).await;
    assert_eq!(h.service.threads_with_background_liveness(), Vec::<String>::new());
    h.close().await;
}

/// an errored thread keeps status 'running' — the TAB is live — and shows the error via activity
#[rt::test(paused)]
async fn an_errored_thread_keeps_status_running_and_shows_the_error_via_activity() {
    // `SessionSummary.status` is the tab's liveness, not the thread's. `exited` would make every client drop a tab the user can still
    // recover with `/session/stop` or a new turn; the error reaches the tab strip and the Attention Center through `activity` +
    // `chat_session_status`.
    let h = harness().await;
    seed_tab(&h.chat, "t1");
    h.read("t1", json!({ "chatSessionStatus": "running" })).await;
    h.read("t1", json!({ "chatSessionStatus": "error" })).await;
    let summary = h.tab("t1");
    assert_eq!(summary.status.as_str(), "running");
    assert_eq!(summary.chat.chat_session_status, Some(ThreadSessionStatus::Error));
    let activity = summary.activity.unwrap();
    assert_eq!((activity.state, activity.attention), (SessionActivityState::Idle, Some(SessionAttention::Finished)));
    h.close().await;
}

/// needsAttentionAt is stamped when attention rises and cleared when it clears
#[rt::test(paused)]
async fn needs_attention_at_is_stamped_when_attention_rises_and_cleared_when_it_clears() {
    let h = harness().await;
    seed_tab(&h.chat, "t1");
    h.read_at(1_000, "t1", json!({ "hasPendingApprovals": true })).await;
    assert_eq!(h.stamp("t1"), Some(iso(1_000)));
    h.read_at(9_999, "t1", json!({ "hasPendingApprovals": true })).await;
    assert_eq!(h.stamp("t1"), Some(iso(1_000)), "a still-raised attention keeps its original stamp: the Attention Center orders by it");
    h.read("t1", json!({ "chatSessionStatus": "running" })).await;
    assert_eq!(h.stamp("t1"), None);
    h.close().await;
}

// --- the stamp is the MCP wait's cursor ---
//
// `wait_for_session` reports a session only once its `needsAttentionAt` passes the caller's cursor, so the stamp must move whenever something
// NEW calls for the user, also when the attention VALUE stays the same.

fn approval(request_id: &str) -> Value {
    json!({ "requestId": request_id, "kind": "approval", "title": format!("Run {request_id}?") })
}
/// A Supervised turn parked on these approvals: the ladder's `needs-input`.
fn awaiting(request_ids: &[&str]) -> Value {
    let rows: Vec<Value> = request_ids.iter().map(|id| approval(id)).collect();
    json!({ "chatSessionStatus": "running", "hasPendingApprovals": true, "pendingRequests": rows })
}
fn settled_turn(turn_id: &str, state: &str, at: i64) -> Value {
    json!({
        "chatSessionStatus": "ready",
        "latestTurn": { "turnId": turn_id, "state": state, "startedAt": iso(at - 400), "completedAt": iso(at) }
    })
}

/// approval A answered and approval B raised inside one poll restamps, and says so on the bus
#[rt::test(paused)]
async fn approval_a_answered_and_b_raised_inside_one_poll_restamps_and_says_so_on_the_bus() {
    // A Supervised Claude session raises Edit/Bash approvals back to back. The attention stays `needs-input` throughout, so a value-change-only
    // stamp kept A's and the bus carried only `agentChat.pending`: a client looping on A's cursor never heard about B.
    let h = harness().await;
    seed_tab(&h.chat, "c1");
    h.read_at(1_000, "c1", json!({ "chatSessionStatus": "running" })).await;
    h.read_at(2_000, "c1", awaiting(&["A"])).await;
    assert_eq!(h.stamp("c1"), Some(iso(2_000)));
    let seen = h.events("session.activity").len();

    h.read_at(3_500, "c1", awaiting(&["B"])).await;
    let expected = json!({ "state": "waiting", "attention": "needs-input", "lastOutputAt": null, "needsAttentionAt": iso(3_500) });
    assert_eq!(json::to_value(&h.tab("c1").activity), expected, "the same attention, re-stamped: B is a new call");
    assert_eq!(h.events("session.activity")[seen..], [json!({ "id": "c1", "activity": expected })], "a stamp that moved alone is still published");
    h.close().await;
}

/// a turn that starts and settles inside one poll restamps; a turn that stays settled does not
#[rt::test(paused)]
async fn a_turn_that_starts_and_settles_inside_one_poll_restamps_a_turn_that_stays_settled_does_not() {
    // t2 fails fast (a usage limit, say) between two polls: `finished` stays `finished`, and only the latest turn moving says anything happened.
    let h = harness().await;
    seed_tab(&h.chat, "c1");
    h.read_at(1_000, "c1", settled_turn("t1", "completed", 900)).await;
    assert_eq!(h.stamp("c1"), Some(iso(1_000)));
    let seen = h.events("session.activity").len();

    h.read_at(2_500, "c1", settled_turn("t2", "failed", 2_400)).await;
    assert_eq!(h.attention("c1"), Some(SessionAttention::Finished), "the attention value never moved");
    assert_eq!(h.stamp("c1"), Some(iso(2_500)));
    assert_eq!(h.events("session.activity").len(), seen + 1, "session.activity carried the new stamp");

    h.read_at(4_000, "c1", settled_turn("t2", "failed", 2_400)).await;
    assert_eq!(h.stamp("c1"), Some(iso(2_500)), "a settled turn is reported once: restamping every poll is v1's busy loop");
    assert_eq!(h.events("session.activity").len(), seen + 1);
    h.close().await;
}

/// the same turn settling under a still-open question restamps too
#[rt::test(paused)]
async fn the_same_turn_settling_under_a_still_open_question_restamps_too() {
    // A message-mode question may outlive its turn: `needs-input` holds while the turn goes running → completed, and that settle is news for a
    // waiter.
    let h = harness().await;
    seed_tab(&h.chat, "c1");
    let read = |status: &str, state: &str, completed_at: Option<String>| {
        json!({
            "chatSessionStatus": status,
            "hasPendingUserInput": true,
            "latestTurn": { "turnId": "t1", "state": state, "startedAt": iso(500), "completedAt": completed_at },
            "pendingRequests": [{ "requestId": "q1", "kind": "question", "title": "Which branch?" }]
        })
    };
    h.read_at(1_000, "c1", read("running", "running", None)).await;
    assert_eq!(h.stamp("c1"), Some(iso(1_000)));

    h.read_at(2_500, "c1", read("ready", "completed", Some(iso(2_400)))).await;
    assert_eq!(h.attention("c1"), Some(SessionAttention::NeedsInput));
    assert_eq!(h.stamp("c1"), Some(iso(2_500)));
    h.close().await;
}

/// a turn that settles while its summary is still being read restamps on the next poll, once
#[rt::test(paused)]
async fn a_turn_that_settles_while_its_summary_is_still_being_read_restamps_on_the_next_poll_once() {
    let h = harness().await;
    seed_tab(&h.chat, "c1");
    let read = async |at: i64, state: &str, completed_at: Option<i64>| {
        h.answer_at.set(Some(at + 3));
        let fields = json!({
            "chatSessionStatus": "ready",
            "hasPendingUserInput": true,
            "latestTurn": { "turnId": "t1", "state": state, "startedAt": iso(500), "completedAt": completed_at.map(iso) },
            "pendingRequests": [{ "requestId": "q1", "kind": "question", "title": "Which branch?" }]
        });
        h.read_at(at, "c1", fields).await;
        h.stamp("c1")
    };
    // The host answers with the turn running, the turn settles at 1_001, the daemon folds the answer at 1_003.
    read(1_000, "running", None).await;
    assert_eq!(read(2_500, "completed", Some(1_001)).await, Some(iso(2_503)));
    // A settle inside a read whose answer already shows it is not news again.
    assert_eq!(read(4_000, "completed", Some(4_001)).await, Some(iso(4_003)));
    assert_eq!(read(5_500, "completed", Some(4_001)).await, Some(iso(4_003)));
    h.close().await;
}

/// a request that stays open keeps its stamp; only a request id the last poll lacked restamps
#[rt::test(paused)]
async fn a_request_that_stays_open_keeps_its_stamp_only_a_new_request_id_restamps() {
    let h = harness().await;
    seed_tab(&h.chat, "c1");
    h.read_at(1_000, "c1", json!({ "chatSessionStatus": "running" })).await;
    h.read_at(2_000, "c1", awaiting(&["A"])).await;
    let seen = h.events("session.activity").len();

    h.read_at(3_500, "c1", awaiting(&["A"])).await;
    assert_eq!(h.stamp("c1"), Some(iso(2_000)), "A still open: the same call keeps the same stamp");
    assert_eq!(h.events("session.activity").len(), seen, "and nothing is re-broadcast");

    h.read_at(5_000, "c1", awaiting(&["A", "B"])).await;
    assert_eq!(h.stamp("c1"), Some(iso(5_000)), "B opened beside A");
    let seen = h.events("session.activity").len();

    h.read_at(6_500, "c1", awaiting(&["B"])).await;
    assert_eq!(h.stamp("c1"), Some(iso(5_000)), "A closing while B stays open is not a new call");
    assert_eq!(h.events("session.activity").len(), seen);
    h.close().await;
}

/// a restamp alone never pushes: pushes stay gated on the attention VALUE changing
#[rt::test(paused)]
async fn a_restamp_alone_never_pushes() {
    let h = harness().await;
    seed_tab(&h.chat, "c1");
    h.read_at(1_000, "c1", json!({ "chatSessionStatus": "running" })).await;
    h.read_at(2_000, "c1", awaiting(&["A"])).await;
    assert_eq!(h.pushes(), [pushed("c1", "needs-input")]);

    h.read_at(3_500, "c1", awaiting(&["B"])).await;
    assert_eq!(h.stamp("c1"), Some(iso(3_500)), "B restamped");

    h.read_at(5_000, "c1", settled_turn("t1", "completed", 4_900)).await;
    h.read_at(6_500, "c1", settled_turn("t2", "failed", 6_400)).await;
    assert_eq!(h.stamp("c1"), Some(iso(6_500)), "t2 restamped");

    let expected = [pushed("c1", "needs-input"), pushed("c1", "finished")];
    assert_eq!(h.pushes(), expected, "one push per attention VALUE change; neither restamp pushed");
    h.close().await;
}

/// a chat that fails while background work is live pushes finished once that work ends
#[rt::test(paused)]
async fn a_chat_that_fails_while_background_work_is_live_pushes_finished_once_that_work_ends() {
    let h = harness().await;
    seed_tab(&h.chat, "t1");
    for status in ["running", "error", "error"] {
        h.read("t1", json!({ "chatSessionStatus": status, "backgroundLiveness": "monitoring" })).await;
    }
    assert_eq!(h.pushes(), [], "work is still live in the thread");
    for _ in 0..2 {
        h.read("t1", json!({ "chatSessionStatus": "error", "backgroundLiveness": null })).await;
    }
    assert_eq!(h.pushes(), [pushed("t1", "finished")]);
    h.close().await;
}

// A turn restamps only when it settled SINCE the last poll: its `completedAt` is later than that poll. "The latest turn moved onto a settled
// one" is not enough, because a rewind and a history replay both move it onto turns that settled long ago.

/// a rewind back onto a turn that settled long ago keeps the stamp
#[rt::test(paused)]
async fn a_rewind_back_onto_a_turn_that_settled_long_ago_keeps_the_stamp() {
    // `thread.reverted` truncates the turns, so `latestTurn` goes t3 → t2. A Codex rewind stays `finished`, and a client that called
    // `revert_session` itself must not be woken by its own rewind.
    let h = harness().await;
    seed_tab(&h.chat, "c1");
    h.read_at(1_000, "c1", settled_turn("t2", "completed", 900)).await;
    h.read_at(2_500, "c1", settled_turn("t3", "completed", 2_400)).await;
    assert_eq!(h.stamp("c1"), Some(iso(2_500)));
    let seen = h.events("session.activity").len();
    let turns_seen = h.events("agentChat.turn").len();

    h.read_at(4_000, "c1", settled_turn("t2", "completed", 900)).await;
    assert_eq!(h.attention("c1"), Some(SessionAttention::Finished));
    assert_eq!(h.stamp("c1"), Some(iso(2_500)), "t2 settled long before the last poll");
    assert_eq!(h.events("session.activity").len(), seen);
    assert_eq!(h.events("agentChat.turn").len(), turns_seen + 1, "agentChat.turn still reports the move");
    h.close().await;
}

/// a history replay committing settled rows one poll at a time keeps the stamp
#[rt::test(paused)]
async fn a_history_replay_committing_settled_rows_one_poll_at_a_time_keeps_the_stamp() {
    // A create-time resume opens the session at once and replays the provider's history while the head is still `idle`, i.e. `finished`.
    // `stampHistoryTimes` dates every replayed row before the thread was created, so each one is older than any poll of the thread.
    let h = harness().await;
    seed_tab(&h.chat, "c1");
    let replayed = |turn_id: &str, at: i64| {
        json!({
            "chatSessionStatus": "idle",
            "latestTurn": { "turnId": turn_id, "state": "completed", "startedAt": iso(at - 1), "completedAt": iso(at) }
        })
    };
    h.read_at(10_000, "c1", json!({ "chatSessionStatus": "idle", "latestTurn": null })).await;
    assert_eq!(h.stamp("c1"), Some(iso(10_000)));
    let seen = h.events("session.activity").len();

    h.read_at(11_500, "c1", replayed("h1", 9_997)).await;
    h.read_at(13_000, "c1", replayed("h2", 9_998)).await;
    assert_eq!(h.attention("c1"), Some(SessionAttention::Finished));
    assert_eq!(h.stamp("c1"), Some(iso(10_000)), "a replayed turn is the past");
    assert_eq!(h.events("session.activity").len(), seen);
    h.close().await;
}

/// two turns that fail before the provider names them, inside one poll, restamp
#[rt::test(paused)]
async fn two_turns_that_fail_before_the_provider_names_them_inside_one_poll_restamp() {
    // A turn that fails while still `pending` settles `failed` with a null id, so two in a row look alike to `turn_moved`. Only the second one's
    // `completedAt`, written once when it settled, says it is new.
    let h = harness().await;
    seed_tab(&h.chat, "c1");
    let failed_unnamed = |at: i64| {
        json!({
            "chatSessionStatus": "error",
            "latestTurn": { "turnId": null, "state": "failed", "startedAt": null, "completedAt": iso(at) }
        })
    };
    h.read_at(1_000, "c1", failed_unnamed(900)).await;
    assert_eq!(h.stamp("c1"), Some(iso(1_000)));
    let seen = h.events("session.activity").len();

    h.read_at(2_500, "c1", failed_unnamed(2_400)).await;
    assert_eq!(h.stamp("c1"), Some(iso(2_500)));
    assert_eq!(h.events("session.activity").len(), seen + 1);
    h.close().await;
}

/// a turn moving into pending or running never restamps, whatever its completedAt says
#[rt::test(paused)]
async fn a_turn_moving_into_pending_or_running_never_restamps_whatever_its_completed_at_says() {
    // Pins the "settled" half. The error rung outranks running, so the attention stays `finished` while a new turn is requested and runs. A
    // running turn's `completedAt` can hold a mid-turn placeholder-checkpoint stamp (`turn_state.rs`), so a `completedAt` later than the last
    // poll alone does not mean the turn settled since then.
    let h = harness().await;
    seed_tab(&h.chat, "c1");
    let errored = |turn: Value| json!({ "chatSessionStatus": "error", "latestTurn": turn });
    let failed = json!({ "turnId": "t1", "state": "failed", "startedAt": iso(500), "completedAt": iso(900) });
    h.read_at(1_000, "c1", errored(failed)).await;
    assert_eq!(h.stamp("c1"), Some(iso(1_000)));
    let seen = h.events("session.activity").len();

    h.read_at(2_500, "c1", errored(json!({ "turnId": null, "state": "pending", "startedAt": null, "completedAt": null }))).await;
    let running = json!({ "turnId": "t2", "state": "running", "startedAt": iso(3_000), "completedAt": iso(3_900) });
    h.read_at(4_000, "c1", errored(running)).await;
    assert_eq!(h.attention("c1"), Some(SessionAttention::Finished), "the error rung outranks running");
    assert_eq!(h.stamp("c1"), Some(iso(1_000)));
    assert_eq!(h.events("session.activity").len(), seen);
    h.close().await;
}

/// a turn transition becomes the coarse agentChat.turn bus event
#[rt::test(paused)]
async fn a_turn_transition_becomes_the_coarse_agent_chat_turn_bus_event() {
    let h = harness().await;
    seed_tab(&h.chat, "t1");
    for state in ["running", "running", "completed"] {
        let turn = json!({ "turnId": "a", "state": state, "startedAt": null, "completedAt": null });
        h.read("t1", json!({ "chatSessionStatus": "running", "latestTurn": turn })).await;
    }
    let states: Vec<Value> = h.events("agentChat.turn").iter().map(|payload| payload["state"].clone()).collect();
    assert_eq!(states, ["running", "completed"], "one event per transition, never per poll tick");
    h.close().await;
}

/// a settled turn reopens the version drain window
#[rt::test(paused)]
async fn a_settled_turn_reopens_the_version_drain_window() {
    let settled = Rc::new(Cell::new(0));
    let count = settled.clone();
    let h = harness_with(false, |opts| opts.on_turn_settled = Some(Rc::new(move |_| count.set(count.get() + 1)))).await;
    seed_tab(&h.chat, "t1");
    let turn = |status: &str, state: &str, completed_at: Value| {
        json!({
            "chatSessionStatus": status,
            "latestTurn": { "turnId": "a", "state": state, "startedAt": null, "completedAt": completed_at }
        })
    };
    h.read("t1", turn("running", "running", Value::Null)).await;
    assert_eq!(settled.get(), 0);
    h.read("t1", turn("ready", "completed", json!("1970-01-01T00:16:40.000Z"))).await;
    assert_eq!(settled.get(), 1);
    h.close().await;
}

/// agentChat.pending fires once per open and once per close, deduped across polls
#[rt::test(paused)]
async fn agent_chat_pending_fires_once_per_open_and_once_per_close_deduped_across_polls() {
    let h = harness().await;
    seed_tab(&h.chat, "t1");
    let approval = json!([{ "requestId": "r1", "kind": "approval", "title": "Run tests?" }]);
    let event = |open: bool| json!({ "id": "t1", "requestId": "r1", "kind": "approval", "title": "Run tests?", "open": open });

    // Three polls with the same open request → exactly one event.
    for _ in 0..3 {
        h.read_pending("t1", json!({ "hasPendingApprovals": true }), approval.clone()).await;
    }
    assert_eq!(h.events("agentChat.pending"), [event(true)]);

    // It is answered: one close event.
    h.read_pending("t1", json!({}), json!([])).await;
    assert_eq!(h.events("agentChat.pending"), [event(true), event(false)]);
    h.read_pending("t1", json!({}), json!([])).await;
    assert_eq!(h.events("agentChat.pending").len(), 2, "a closed request is never re-closed");
    h.close().await;
}

/// one request closing while another opens is TWO events, not silence
#[rt::test(paused)]
async fn one_request_closing_while_another_opens_is_two_events_not_silence() {
    // The booleans stay `true` across such a tick, so a diff on them alone would never tell the client the first request was answered.
    let h = harness().await;
    seed_tab(&h.chat, "t1");
    for (id, title) in [("r1", "first"), ("r2", "second")] {
        let rows = json!([{ "requestId": id, "kind": "approval", "title": title }]);
        h.read_pending("t1", json!({ "hasPendingApprovals": true }), rows).await;
    }
    let moves: Vec<Value> = h.events("agentChat.pending").iter().map(|payload| json!([payload["requestId"], payload["open"]])).collect();
    assert_eq!(moves, [json!(["r1", true]), json!(["r2", true]), json!(["r1", false])]);
    h.close().await;
}

/// pending rows are validated and duplicate request IDs keep the last row
#[rt::test(paused)]
async fn pending_rows_are_validated_and_duplicate_request_ids_keep_the_last_row() {
    let h = harness().await;
    seed_tab(&h.chat, "t1");
    h.read("t1", json!({ "pendingRequests": "nope" })).await;
    assert_eq!(h.events("agentChat.pending").len(), 0);
    let rows = json!([
        { "requestId": "", "kind": "approval", "title": "x" },
        { "requestId": "r1", "kind": "elsewhere", "title": "x" },
        { "requestId": "r2", "kind": "approval", "title": 7 },
        null,
        { "requestId": "r3", "kind": "approval", "title": "replaced" },
        { "requestId": "r3", "kind": "question", "title": "ok" }
    ]);
    h.read_pending("t1", json!({}), rows).await;
    let expected = [
        json!({ "id": "t1", "requestId": "r2", "kind": "approval", "title": "", "open": true }),
        json!({ "id": "t1", "requestId": "r3", "kind": "question", "title": "ok", "open": true }),
    ];
    assert_eq!(h.events("agentChat.pending"), expected);
    h.close().await;
}

/// a thread the host no longer has closes out its open requests
#[rt::test(paused)]
async fn a_thread_the_host_no_longer_has_closes_out_its_open_requests() {
    let h = harness().await;
    seed_tab(&h.chat, "t1");
    let rows = json!([{ "requestId": "r1", "kind": "approval", "title": "Run tests?" }]);
    h.read_pending("t1", json!({ "hasPendingApprovals": true }), rows).await;
    h.bus.0.borrow_mut().clear();
    h.read_status("t1", json!({}), 404).await;
    let expected = json!({ "id": "t1", "requestId": "r1", "kind": "approval", "title": "Run tests?", "open": false });
    assert_eq!(h.events("agentChat.pending"), [expected]);
    h.close().await;
}

/// a thread the host no longer has leaves nothing to answer on its tab
#[rt::test(paused)]
async fn a_thread_the_host_no_longer_has_leaves_nothing_to_answer_on_its_tab() {
    let h = harness().await;
    seed_tab(&h.chat, "t1");
    h.read("t1", awaiting(&["r1"])).await;
    h.bus.0.borrow_mut().clear();
    h.read_status("t1", json!({}), 404).await;
    h.read_status("t1", json!({}), 404).await;
    let tab = h.tab("t1");
    assert_eq!(tab.chat.has_pending_approvals, Some(false), "said, not left out: a client merges summaries field-wise");
    assert_eq!(tab.chat.chat_session_status, Some(ThreadSessionStatus::Stopped));
    let activity = json!({ "state": "idle", "attention": null, "lastOutputAt": null, "needsAttentionAt": null });
    assert_eq!(json::to_value(&tab.activity), activity);
    assert_eq!(h.events("session.activity"), [json!({ "id": "t1", "activity": activity })]);
    h.close().await;
}

/// a failed read leaves the last known state alone rather than blanking the tab
#[rt::test(paused)]
async fn a_failed_read_leaves_the_last_known_state_alone_rather_than_blanking_the_tab() {
    let h = harness().await;
    seed_tab(&h.chat, "t1");
    h.read("t1", json!({ "chatSessionStatus": "running" })).await;
    h.read_status("t1", json!({}), 503).await;
    assert_eq!(h.tab("t1").activity.unwrap().state, SessionActivityState::Working);
    h.close().await;
}

/// a summary body is validated field-wise before it reaches typed code
#[rt::test(paused)]
async fn a_summary_body_is_validated_field_wise_before_it_reaches_typed_code() {
    let h = harness().await;
    seed_tab(&h.chat, "t1");
    for body in [Value::Null, json!("nope"), json!([1, 2])] {
        h.read("t1", body).await;
        let activity = h.tab("t1").activity.expect("folded all the same");
        assert_eq!(activity.attention, None);
    }
    h.read(
        "t1",
        json!({
            "hasPendingApprovals": "yes",
            "hasPendingUserInput": true,
            "backgroundLiveness": "spinning",
            "chatSessionStatus": "ready",
            "latestTurn": { "turnId": 7, "state": "completed", "startedAt": null, "completedAt": null },
            "somethingElse": { "big": "payload" }
        }),
    )
    .await;
    let summary = h.tab("t1");
    assert_eq!(summary.chat.has_pending_approvals, None);
    assert_eq!(summary.chat.has_pending_user_input, Some(true));
    assert_eq!(summary.chat.background_liveness, None);
    assert_eq!(summary.chat.chat_session_status, Some(ThreadSessionStatus::Ready));
    assert_eq!(summary.chat.latest_turn.clone().flatten().expect("a turn").turn_id, None);
    assert_eq!(h.attention("t1"), Some(SessionAttention::NeedsInput));
    assert_eq!(json::to_value(&summary).get("somethingElse"), None);
    h.close().await;
}

/// the daemon's own background-liveness view feeds the drain, and its ending reopens the window
#[rt::test(paused)]
async fn the_daemons_own_background_liveness_view_feeds_the_drain_and_its_ending_reopens_the_window() {
    // The drain-restart also waits on subagent fleets and watch loops. A host from before `/health` reported them cannot say so itself, so
    // the supervisor reads the summary poll's `backgroundLiveness` too.
    let reopened = Rc::new(Cell::new(0));
    let count = reopened.clone();
    let h = harness_with(false, |opts| opts.on_background_work_ended = Some(Rc::new(move |_| count.set(count.get() + 1)))).await;
    let live = |h: &Harness| {
        let mut ids = h.service.threads_with_background_liveness();
        ids.sort();
        ids
    };
    seed_tab(&h.chat, "t1");
    seed_tab(&h.chat, "t2");
    h.read("t1", json!({ "chatSessionStatus": "ready", "backgroundLiveness": "working" })).await;
    h.read("t2", json!({ "chatSessionStatus": "ready", "backgroundLiveness": "monitoring" })).await;
    assert_eq!(live(&h), ["t1", "t2"]);
    assert_eq!(reopened.get(), 0, "work starting reopens nothing");
    h.read("t1", json!({ "chatSessionStatus": "ready", "backgroundLiveness": null })).await;
    assert_eq!(live(&h), ["t2"]);
    assert_eq!(reopened.get(), 1, "the fleet finishing reopens the drain window");
    h.read("t2", json!({ "chatSessionStatus": "ready" })).await;
    assert!(live(&h).is_empty(), "an absent field reads as none");
    assert_eq!(reopened.get(), 2);
    h.service.forget("t2");
    assert!(live(&h).is_empty());
    h.close().await;
}

/// hasPolled flips after the first completed poll round, even an empty one
#[rt::test(paused)]
async fn has_polled_flips_after_the_first_completed_poll_round_even_an_empty_one() {
    // The supervisor adopts a host at boot BEFORE the poll starts; until one round has run, the background-liveness view is unknown, not empty.
    let h = harness().await;
    assert!(!h.service.has_polled());
    h.service.refresh_all().await;
    assert!(h.service.has_polled(), "no tabs open is still a completed round");
    h.close().await;
}

/// Not in the TS suite: a dropped future cancels here, where a promise runs on.
#[rt::test(paused)]
async fn a_round_whose_caller_goes_away_still_ends() {
    let h = harness().await;
    seed_tab(&h.chat, "t1");
    let mut round = Box::pin(h.service.refresh_all());
    assert!(round.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_pending(), "the read is under way");
    drop(round);
    assert!(h.service.polling.get());
    h.service.stop_and_wait().await;
    assert!(h.service.has_polled());
    assert!(h.tab("t1").activity.is_some(), "the read was folded in");
    h.close().await;
}

/// Not in the TS suite: the timer behind `start`.
#[rt::test(paused)]
async fn start_polls_every_interval_until_stopped() {
    let h = harness().await;
    h.service.start();
    h.service.start();
    rt::time::sleep(SUMMARY_POLL_INTERVAL_MS - 1).await;
    assert!(!h.service.has_polled(), "the first round comes one interval after the start");
    rt::time::sleep(2).await;
    assert!(h.service.has_polled());
    h.service.stop_and_wait().await;
    seed_tab(&h.chat, "t1");
    rt::time::sleep(3 * SUMMARY_POLL_INTERVAL_MS).await;
    assert!(h.tab("t1").activity.is_none(), "no second timer, and none after the stop");
    h.close().await;
}

/// the goal is validated field-wise, with a fallback, before the ladder reads it
#[rt::test(paused)]
async fn the_goal_is_validated_field_wise_with_a_fallback_before_the_ladder_reads_it() {
    let h = harness().await;
    seed_tab(&h.chat, "t1");
    let goal_of = || h.tab("t1").chat.goal;
    let ship_it = |continuing: bool| {
        Some(Some(AgentChatGoalSummary { objective: "ship it".into(), status: AgentGoalStatus::Active, continuing }))
    };
    h.read("t1", json!({ "goal": { "objective": "ship it", "status": "active", "continuing": true, "extra": { "big": 1 } } })).await;
    assert_eq!(goal_of(), ship_it(true));
    h.read("t1", json!({ "goal": null })).await;
    assert_eq!(goal_of(), Some(None));
    for goal in [
        json!({ "objective": "", "status": "active", "continuing": true }),
        json!({ "objective": 7, "status": "active", "continuing": true }),
        json!({ "objective": "ship it", "status": "running", "continuing": true }),
        json!({ "objective": "ship it", "continuing": true }),
        json!("ship it"),
        json!(["ship it"]),
    ] {
        h.read("t1", json!({ "chatSessionStatus": "idle", "goal": goal })).await;
        assert_eq!(goal_of(), None, "{goal}");
        assert_eq!(h.attention("t1"), Some(SessionAttention::Finished));
    }
    for goal in [
        json!({ "objective": "ship it", "status": "active" }),
        json!({ "objective": "ship it", "status": "active", "continuing": "yes" }),
    ] {
        h.read("t1", json!({ "goal": goal })).await;
        assert_eq!(goal_of(), ship_it(false));
    }
    h.read("t1", json!({})).await;
    assert_eq!(goal_of(), None, "an older host can omit the goal field");
    h.close().await;
}

/// a thread's live usage reading is handed on once per new reading, with the tab's entry
#[rt::test(paused)]
async fn a_threads_live_usage_reading_is_handed_on_once_per_new_reading_with_the_tabs_entry() {
    let readings: Rows<ThreadUsageReading> = Rc::default();
    let taken = readings.clone();
    let listener = Rc::new(move |reading| {
        taken.borrow_mut().push(reading);
        Ok(())
    });
    let h = harness_with(false, |opts| opts.on_usage_limits = Some(listener)).await;
    seed_tab(&h.chat, "t1");
    let usage_limits = |observed_at: &str, home: &str| {
        json!({
            "usageLimits": {
                "observedAt": observed_at, "home": home, "accountId": "acc-1",
                "windows": [
                    { "id": "session", "kind": "session", "label": "Session", "usedPercent": 4 },
                    { "id": "junk", "kind": "weekly", "label": "x", "usedPercent": "12" }
                ]
            }
        })
    };
    h.read("t1", usage_limits("2026-09-28T14:00:00.000Z", "account")).await;
    h.read("t1", usage_limits("2026-09-28T14:00:00.000Z", "account")).await;
    let expected = ThreadUsageReading {
        thread_id: "t1".into(),
        ref_id: "claude".into(),
        limits: AgentHostThreadUsageLimits {
            observed_at: "2026-09-28T14:00:00.000Z".into(),
            home: AccountHomeKind::Account,
            account_id: "acc-1".into(),
            windows: vec![ProviderUsageWindow {
                id: "session".into(),
                kind: orq_api_agent_chat_13::api_pkg::agent_chat::ProviderUsageWindowKind::Session,
                label: "Session".into(),
                used_percent: 4.0,
                resets_at: None,
                window_duration_mins: None,
                origin: rt::Origin::new(),
            }],
        },
    };
    assert_eq!(*readings.borrow(), [expected]);
    h.read("t1", usage_limits("2026-09-28T14:00:05.000Z", "account")).await;
    assert_eq!(readings.borrow().len(), 2);
    for body in [json!({}), usage_limits("nope", "account"), usage_limits("2026-09-28T14:00:00.000Z", "elsewhere")] {
        h.read("t1", body).await;
        assert_eq!(readings.borrow().len(), 2);
    }
    h.chat.close("t1");
    h.read("t1", usage_limits("2026-09-28T14:00:10.000Z", "account")).await;
    assert_eq!(readings.borrow().len(), 2);
    h.close().await;
}

/// The `open` flags of the published `agentChat.pending` events.
fn open_flags(h: &Harness) -> Vec<bool> {
    h.events("agentChat.pending").iter().map(|payload| payload["open"].as_bool().unwrap()).collect()
}

/// a pending request_secret card is a pending question: tab, attention, agentChat.pending, push
#[rt::test(paused)]
async fn a_pending_request_secret_card_is_a_pending_question_tab_attention_agent_chat_pending_push() {
    let h = harness().await;
    // The card's prompt cannot reach the summary at all: `SummarySecretRequest` has no field for it.
    let cards = Rc::new(Cards::default());
    h.service.set_secret_requests(cards.clone());
    seed_tab(&h.chat, "t1");
    h.read("t1", working()).await;
    assert_eq!(h.attention("t1"), None, "working, nothing asked yet");

    // The card opens: no poll needed.
    cards.secrets.borrow_mut().insert("t1".into(), vec![("r1".into(), "DEPLOY_KEY".into())]);
    h.service.secret_requests_changed("t1");
    assert_eq!(h.tab("t1").chat.has_pending_user_input, Some(true));
    assert_eq!(h.attention("t1"), Some(SessionAttention::NeedsInput));
    assert_eq!(h.pushes(), [pushed("t1", "needs-input")]);
    let opened =
        json!({ "id": "t1", "requestId": "secret:r1", "kind": "question", "title": "Secret requested: DEPLOY_KEY", "open": true });
    assert_eq!(h.events("agentChat.pending"), [opened]);

    // A poll while it is open keeps it (the host knows nothing of it).
    h.read("t1", working()).await;
    assert_eq!(h.tab("t1").chat.has_pending_user_input, Some(true));
    assert_eq!(h.pushes().len(), 1, "no second push for the same card");

    // Answered: the attention clears at once.
    cards.secrets.borrow_mut().clear();
    h.service.secret_requests_changed("t1");
    assert_ne!(h.tab("t1").chat.has_pending_user_input, Some(true), "the host reports none");
    assert_ne!(h.attention("t1"), Some(SessionAttention::NeedsInput));
    assert_eq!(open_flags(&h), [true, false]);
    h.close().await;
}

/// The harness with the approval push, and the cards its service reads.
async fn approval_harness() -> (Harness, Rc<Cards>) {
    let h = harness_with(true, |_| {}).await;
    let cards = Rc::new(Cards::default());
    h.service.set_secret_requests(cards.clone());
    (h, cards)
}

const DEPLOY_CARD: &str = "Claude wants to run the workflow Deploy";
const DESKTOP_CARD: &str = "Claude wants to open a desktop";

/// a pending Orquester approval card is pending user input: tab, attention, agentChat.pending, one titled push
#[rt::test(paused)]
async fn a_pending_approval_card_is_pending_user_input_tab_attention_agent_chat_pending_one_titled_push() {
    let (h, cards) = approval_harness().await;
    seed_tab(&h.chat, "t1");
    h.read("t1", working()).await;

    cards.add_approval("t1", "a1", DEPLOY_CARD);
    h.service.secret_requests_changed("t1");
    assert_eq!(h.tab("t1").chat.has_pending_user_input, Some(true));
    assert_eq!(h.attention("t1"), Some(SessionAttention::NeedsInput));
    assert_eq!(h.approval_pushes(), [titled("t1", DEPLOY_CARD)]);
    assert_eq!(h.pushes(), [], "the card's own push replaces the generic needs-input one");
    let opened = json!({
        "id": "t1", "requestId": "approval:a1", "kind": "question",
        "title": "Approval needed: Claude wants to run the workflow Deploy", "open": true
    });
    assert_eq!(h.events("agentChat.pending"), [opened]);

    // A poll keeps it; a second card pushes once more; nothing pushes twice for the same card.
    h.read("t1", working()).await;
    cards.add_approval("t1", "a2", DESKTOP_CARD);
    h.service.secret_requests_changed("t1");
    assert_eq!(h.approval_pushes(), [titled("t1", DEPLOY_CARD), titled("t1", DESKTOP_CARD)]);

    // Answered: the attention clears at once.
    cards.approvals.borrow_mut().clear();
    h.service.secret_requests_changed("t1");
    assert_ne!(h.tab("t1").chat.has_pending_user_input, Some(true));
    assert_eq!(open_flags(&h), [true, true, false, false]);
    h.close().await;
}

/// without an approval push the card's needs-input transition pushes the structural one
#[rt::test(paused)]
async fn without_an_approval_push_the_cards_needs_input_transition_pushes_the_structural_one() {
    let h = harness().await;
    let cards = Rc::new(Cards::default());
    h.service.set_secret_requests(cards.clone());
    seed_tab(&h.chat, "t1");
    h.read("t1", working()).await;
    cards.add_approval("t1", "a1", DESKTOP_CARD);
    h.service.secret_requests_changed("t1");
    assert_eq!(h.pushes(), [pushed("t1", "needs-input")]);
    h.close().await;
}

/// an approval card on a knowledge indexer's worker chat pushes nothing (neither the card's push nor the structural one)
#[rt::test(paused)]
async fn an_approval_card_on_a_knowledge_indexers_worker_chat_pushes_nothing() {
    let (h, cards) = approval_harness().await;
    seed_worker(&h.chat, "w1");
    seed_tab(&h.chat, "t1");
    for id in ["w1", "t1"] {
        h.read(id, working()).await;
    }
    for id in ["w1", "t1"] {
        cards.add_approval(id, &format!("a-{id}"), DESKTOP_CARD);
        h.service.secret_requests_changed(id);
    }
    assert_eq!(h.attention("w1"), Some(SessionAttention::NeedsInput), "the tab still shows it");
    assert_eq!(h.approval_pushes(), [titled("t1", DESKTOP_CARD)], "only the ordinary chat's card pushes");
    assert_eq!(h.pushes(), []);
    h.close().await;
}

/// an approval card pushes once for its life, even when its thread is forgotten and re-adopted
#[rt::test(paused)]
async fn an_approval_card_pushes_once_for_its_life_even_when_its_thread_is_forgotten_and_re_adopted() {
    let (h, cards) = approval_harness().await;
    cards.add_approval("t1", "a1", DESKTOP_CARD);
    seed_tab(&h.chat, "t1");
    h.read("t1", working()).await;
    assert_eq!(h.approval_pushes().len(), 1);
    // The host answers 404 once (state dropped), then the thread is re-adopted; and a forget/re-read.
    h.read_status("t1", json!({}), 404).await;
    h.read("t1", working()).await;
    h.service.forget("t1");
    h.read("t1", working()).await;
    assert_eq!(h.approval_pushes().len(), 1, "no duplicate push for the same card");
    // A new card still pushes.
    cards.add_approval("t1", "a2", DEPLOY_CARD);
    h.service.secret_requests_changed("t1");
    assert_eq!(h.approval_pushes(), [titled("t1", DESKTOP_CARD), titled("t1", DEPLOY_CARD)]);
    h.close().await;
}

type Notices = Rows<(String, Option<ThreadUsageLimitNotice>)>;

fn on_notice(notices: &Notices) -> Option<Rc<dyn Fn(&str, Option<ThreadUsageLimitNotice>) -> rt::Result<()>>> {
    let notices = notices.clone();
    Some(Rc::new(move |thread_id: &str, notice| {
        notices.borrow_mut().push((thread_id.into(), notice));
        Ok(())
    }))
}

/// a thread's usage-limit notice is handed on when it moves, never for a host without the field
#[rt::test(paused)]
async fn a_threads_usage_limit_notice_is_handed_on_when_it_moves_never_for_a_host_without_the_field() {
    let notices: Notices = Rc::default();
    let h = harness_with(false, |opts| opts.on_usage_limit_notice = on_notice(&notices)).await;
    seed_tab(&h.chat, "t1");
    h.read("t1", json!({})).await;
    assert_eq!(notices.borrow().len(), 0, "an older host sends no field: nothing is said");
    h.read("t1", json!({ "usageLimit": null })).await;
    assert_eq!(*notices.borrow(), [("t1".to_owned(), None)], "the first read says it, even when not limited");
    let usage_limit = |parked: bool| ThreadUsageLimitNotice {
        activity_id: "a1".into(),
        turn_id: Some("turn-1".into()),
        resets_at: Some("2026-10-20T15:40:00.000Z".into()),
        message: "limit".into(),
        at: "2026-10-20T12:00:00.000Z".into(),
        parked,
        kind: None,
    };
    h.read("t1", json!({ "usageLimit": usage_limit(true) })).await;
    h.read("t1", json!({ "usageLimit": usage_limit(true) })).await;
    assert_eq!(notices.borrow().len(), 2, "once per change");
    assert_eq!(notices.borrow()[1], ("t1".to_owned(), Some(usage_limit(true))));
    h.read("t1", json!({ "usageLimit": usage_limit(false) })).await;
    h.read("t1", json!({ "usageLimit": null })).await;
    let parked: Vec<Option<bool>> = notices.borrow().iter().map(|(_, notice)| notice.as_ref().map(|notice| notice.parked)).collect();
    assert_eq!(parked, [None, Some(true), Some(false), None]);
    h.close().await;
}

/// A fake host: answers only the thread it owns, and nothing while it is down.
struct OwningHost {
    owned: &'static str,
    down: Rc<Cell<bool>>,
    summaries: Rc<RefCell<IndexMap<&'static str, Value>>>,
}
#[async_trait(?Send)]
impl HostClient for OwningHost {
    async fn open(&self, _method: &str, _path: &str, _init: HostOpenInit) -> rt::Result<HostStream> {
        Err(rt::Error::new("the summary poll never opens a stream"))
    }
    async fn json(&self, _method: &str, path: &str, _body: Option<Value>, _init: HostJsonInit) -> rt::Result<HostJsonResponse> {
        if self.down.get() {
            return Err(HostUnavailableError::new("connect ENOENT agent-host-2.sock").into());
        }
        let (status, value) = if path == format!("/threads/{}/summary", self.owned) {
            (200, self.summaries.borrow().get(self.owned).cloned().unwrap_or_else(|| json!({})))
        } else {
            (409, json!({ "error": { "code": "THREAD_NOT_OWNED", "message": "another host's" } }))
        };
        Ok(HostJsonResponse { status, raw: json::stringify(&value), value: Some(value) })
    }
}

/// The primary first, then the retiring host, which owns `t-old`.
struct TwoHosts([HostEndpoint; 2]);
#[async_trait(?Send)]
impl HostDirectory for TwoHosts {
    fn primary(&self) -> Option<HostEndpoint> {
        Some(self.0[0].clone())
    }
    fn hosts(&self) -> Vec<HostEndpoint> {
        self.0.to_vec()
    }
    async fn host_for_thread(&self, thread_id: &str) -> rt::Result<Option<HostEndpoint>> {
        Ok(Some(self.0[usize::from(thread_id == "t-old")].clone()))
    }
    async fn ownership_stale(&self, _thread_id: &str, _generation: i64) -> rt::Result<()> {
        Ok(())
    }
}

/// during an update every thread is read from its own host: liveness is the union, and a retiring host's thread fires every listener
#[rt::test]
async fn during_an_update_every_thread_is_read_from_its_own_host() {
    // Host updates. Each fake host answers only the threads it owns.
    let summaries: Rc<RefCell<IndexMap<&'static str, Value>>> = Rc::default();
    let primary_down = Rc::new(Cell::new(false));
    let host = |generation, role, owned, down: Rc<Cell<bool>>| {
        let client = Rc::new(OwningHost { owned, down, summaries: summaries.clone() });
        HostEndpoint { generation, role, client }
    };
    let directory: Rc<dyn HostDirectory> =
        Rc::new(TwoHosts([host(2, HostRole::Primary, "t-new", primary_down.clone()), host(1, HostRole::Retiring, "t-old", Rc::default())]));
    let settled: Rows<String> = Rc::default();
    let background_ended: Rows<String> = Rc::default();
    let candidates: Rows<String> = Rc::default();
    let notices: Notices = Rc::default();
    let chat = ChatSessionManager::new(ChatSessionManagerOptions::default());
    let listed = |rows: &Rows<String>| -> Option<Rc<dyn Fn(&str)>> {
        let rows = rows.clone();
        Some(Rc::new(move |thread_id: &str| rows.borrow_mut().push(thread_id.into())))
    };
    let (down, candidate_rows) = (primary_down.clone(), candidates.clone());
    let service = AgentChatSummaryService::new(AgentChatSummaryOptions {
        is_host_healthy: Some(Rc::new(move || !down.get())),
        directory: Some(directory.clone()),
        on_turn_settled: listed(&settled),
        on_background_work_ended: listed(&background_ended),
        on_usage_limit_notice: on_notice(&notices),
        on_idle_compaction_candidate: Some(Rc::new(move |thread_id: &str, candidate| {
            if candidate.is_some() {
                candidate_rows.borrow_mut().push(thread_id.into());
            }
            Ok(())
        })),
        ..AgentChatSummaryOptions::new(
            Rc::new(RoutingHostClient::new(directory)),
            chat.clone(),
            Rc::new(Bus::default()),
            Rc::new(Pushes::default()),
        )
    });
    seed_tab(&chat, "t-old");
    seed_tab(&chat, "t-new");

    let turn = |state: &str, completed_at: Value| {
        json!({ "turnId": "u1", "state": state, "startedAt": "2026-11-01T10:00:00.000Z", "completedAt": completed_at })
    };
    summaries.borrow_mut().insert(
        "t-old",
        json!({
            "chatSessionStatus": "running",
            "latestTurn": turn("running", Value::Null),
            "backgroundLiveness": "working",
            "usageLimit": { "activityId": "a1", "turnId": "u1", "at": "2026-11-01T10:01:00.000Z", "message": "limit", "parked": true }
        }),
    );
    summaries.borrow_mut().insert("t-new", json!({ "chatSessionStatus": "ready", "backgroundLiveness": "monitoring" }));
    service.refresh_all().await;
    let mut live = service.threads_with_background_liveness();
    live.sort();
    assert_eq!(live, ["t-new", "t-old"]);
    assert_eq!(chat.get("t-old").unwrap().chat.chat_session_status, Some(ThreadSessionStatus::Running), "the retiring host's own state");
    assert_eq!(notices.borrow().iter().map(|(thread_id, _)| thread_id.as_str()).collect::<Vec<_>>(), ["t-old"]);

    // The primary goes down for a restart; the retiring host's thread finishes meanwhile.
    primary_down.set(true);
    summaries.borrow_mut().insert(
        "t-old",
        json!({
            "chatSessionStatus": "ready",
            "latestTurn": turn("completed", json!("2026-11-01T10:05:00.000Z")),
            "backgroundLiveness": null,
            "usageLimit": null,
            "idleCompaction": { "turnId": "u1", "usedTokens": 120_000, "promptCacheExpiresAt": "2026-11-01T11:05:00.000Z" }
        }),
    );
    service.refresh_all().await;
    assert_eq!(*settled.borrow(), ["t-old"]);
    assert_eq!(*background_ended.borrow(), ["t-old"]);
    let parked: Vec<_> =
        notices.borrow().iter().map(|(thread_id, notice)| (thread_id.clone(), notice.as_ref().map(|notice| notice.parked))).collect();
    assert_eq!(parked, [("t-old".to_owned(), Some(true)), ("t-old".to_owned(), None)]);
    assert_eq!(*candidates.borrow(), ["t-old"]);
    assert_eq!(service.threads_with_background_liveness(), ["t-new"], "the unreachable primary's thread keeps its last state");
}
