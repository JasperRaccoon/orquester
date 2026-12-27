//! Port of apps/daemon/src/agent-chat/idle-compaction.test.ts
use super::support::{FakeClock, Posted, idle_fields, iso, ok, posts, refusal};
use indexmap::IndexMap;
use orq_agent_chat_3::agent_chat::idle_compaction::{ChatIdleCompaction, IdleCompactionChat, IdleCompactionOptions, IdleCompactionPrefs};
use orq_agent_chat_4::agent_chat::summary::sanitize_idle_compaction_candidate;
use orq_api_5::api_pkg::{RegistryKind, SessionOwner, SessionStatus, SessionSummary, WorkflowSessionOwner};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentAdapterId, AgentChatGoalSummary, AgentChatSessionSummaryFields, AgentGoalStatus, BackgroundLiveness, ChatBusySwitchState,
    ChatBusySwitchStep, IDLE_COMPACTION_LEAD_MS, IdleCompactionCandidate, LatestTurnSummary, ThreadLineage, ThreadLineageRelation,
    ThreadSessionStatus, TurnState,
};
use orq_config_3::config_pkg::{AGENT_PREFS_SCHEMA, IdleCompactionMode};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonMethod, DaemonResponse};
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_root_6::sessions::{SessionClosed, SessionLifecycle};
use rt::json;
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

/// 2026-10-22T12:00:00.000Z
const T0: i64 = 1_792_670_400_000;
const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;
/// When a one-hour cache's window begins.
const WINDOW: i64 = HOUR - IDLE_COMPACTION_LEAD_MS;

/// The host behind the daemon's compact route, faked: receipts by command id, one compaction each.
struct FakeHost {
    api: Rc<FakeDaemonApi>,
    /// Compactions the host actually ran (a repeated command id answers its receipt instead).
    compactions: Rc<RefCell<Vec<String>>>,
    answer: Rc<RefCell<Option<DaemonResponse>>>,
}
impl FakeHost {
    fn new() -> Rc<Self> {
        let (compactions, answer) = (Rc::<RefCell<Vec<String>>>::default(), Rc::<RefCell<Option<DaemonResponse>>>::default());
        let (ran, canned) = (compactions.clone(), answer.clone());
        let api = FakeDaemonApi::new().on_fn(DaemonMethod::Post, "*", move |call| {
            if let Some(answer) = &*canned.borrow() {
                return Ok(answer.clone());
            }
            let command_id = call.body.as_ref().unwrap()["commandId"].as_str().unwrap();
            let mut ran = ran.borrow_mut();
            let seen = ran.iter().position(|seen| seen == command_id).unwrap_or_else(|| {
                ran.push(command_id.into());
                ran.len() - 1
            });
            Ok(ok(seen as i64 + 10))
        });
        Rc::new(Self { api, compactions, answer })
    }
    fn posts(&self) -> Vec<Posted> {
        posts(&self.api)
    }
    fn compactions(&self) -> Vec<String> {
        self.compactions.borrow().clone()
    }
}

#[derive(Default)]
struct FakeChat {
    lifecycle: SessionLifecycle,
    tabs: RefCell<IndexMap<String, SessionSummary>>,
}
impl IdleCompactionChat for FakeChat {
    fn get(&self, id: &str) -> Option<SessionSummary> {
        self.tabs.borrow().get(id).cloned()
    }
    fn list(&self) -> Vec<SessionSummary> {
        self.tabs.borrow().values().cloned().collect()
    }
    fn lifecycle(&self) -> &SessionLifecycle {
        &self.lifecycle
    }
}
impl FakeChat {
    fn set(&self, tab: SessionSummary) {
        self.tabs.borrow_mut().insert(tab.id.clone(), tab);
    }
    fn close(&self, id: &str) {
        self.tabs.borrow_mut().shift_remove(id);
        self.lifecycle.closed.emit(&SessionClosed { id: id.into(), ..Default::default() });
    }
}

fn completed_turn() -> Option<Option<LatestTurnSummary>> {
    latest_turn("t1", TurnState::Completed, Some(iso(T0 - MINUTE)), Some(iso(T0)))
}
fn latest_turn(id: &str, state: TurnState, started_at: Option<String>, completed_at: Option<String>) -> Option<Option<LatestTurnSummary>> {
    Some(Some(LatestTurnSummary { turn_id: Some(id.into()), state, started_at, completed_at, origin: rt::Origin::new() }))
}
fn chat_tab() -> SessionSummary {
    SessionSummary {
        id: "s1".into(),
        kind: RegistryKind::AgentChat,
        ref_id: "claude".into(),
        account_id: Some("acc1".into()),
        title: "chat".into(),
        project_path: "/w/p".into(),
        cwd: "/w/p".into(),
        cols: 80,
        rows: 24,
        status: SessionStatus::Running,
        created_at: iso(T0 - HOUR),
        chat: AgentChatSessionSummaryFields { latest_turn: completed_turn(), ..idle_fields() },
        ..Default::default()
    }
}
/// `chat_tab` reading `fields` of its idle ones.
fn tab_of(fields: impl FnOnce(&mut AgentChatSessionSummaryFields)) -> SessionSummary {
    let mut tab = chat_tab();
    fields(&mut tab.chat);
    tab
}

/// The host's candidate after turn `turn_id`, its cache written at `written_at` with `ttl`.
fn candidate_of(turn_id: &str, ttl: i64, used_tokens: i64, written_at: i64) -> Option<IdleCompactionCandidate> {
    Some(IdleCompactionCandidate {
        turn_id: turn_id.into(),
        used_tokens,
        prompt_cache_expires_at: iso(written_at + ttl),
        prompt_cache_ttl_ms: Some(ttl),
    })
}
/// Turn t1's, of a one-hour cache written at T0.
fn candidate() -> Option<IdleCompactionCandidate> {
    candidate_of("t1", HOUR, 250_000, T0)
}

struct Harness {
    clock: Rc<FakeClock>,
    chat: Rc<FakeChat>,
    host: Rc<FakeHost>,
    prefs: Rc<RefCell<IdleCompactionPrefs>>,
    service: Rc<ChatIdleCompaction>,
}

fn harness() -> Harness {
    harness_with(FakeClock::at(T0), FakeHost::new())
}
/// A daemon started at the clock's time, before its API is bound.
fn unattached(clock: Rc<FakeClock>, host: Rc<FakeHost>) -> Harness {
    let chat = Rc::new(FakeChat::default());
    chat.set(chat_tab());
    let prefs = json::from_value(AGENT_PREFS_SCHEMA.parse(&json!({ "claudeIdleCompaction": "beforeCacheExpires" })).unwrap()).unwrap();
    let prefs: Rc<RefCell<IdleCompactionPrefs>> = Rc::new(RefCell::new(prefs));
    let current = prefs.clone();
    let service = ChatIdleCompaction::new(IdleCompactionOptions {
        chat: chat.clone(),
        prefs: Rc::new(move || {
            let prefs = current.borrow().clone();
            Box::pin(async { Ok(prefs) })
        }),
        adapter_of: Rc::new(|ref_id| match ref_id {
            "claude" => Some(AgentAdapterId::Claude),
            "codex" => Some(AgentAdapterId::Codex),
            _ => None,
        }),
        clock: clock.clone(),
        logger: None,
        retry_ms: Some(15_000),
    });
    service.start();
    Harness { clock, chat, host, prefs, service }
}
fn harness_with(clock: Rc<FakeClock>, host: Rc<FakeHost>) -> Harness {
    let h = unattached(clock, host);
    h.service.attach_api(h.host.api.clone());
    h
}

impl Harness {
    /// The poll reports `candidate`, and what it changes is decided.
    async fn report(&self, candidate: Option<IdleCompactionCandidate>) {
        self.service.on_candidate("s1", candidate);
        self.service.idle().await;
    }
    async fn prefs_changed(&self, mode: IdleCompactionMode) {
        self.prefs.borrow_mut().claude_idle_compaction = mode;
        self.service.prefs_changed();
        self.service.idle().await;
    }
    async fn advance(&self, ms: i64) {
        self.clock.advance(ms);
        self.service.idle().await;
    }
    fn posted(&self) -> usize {
        self.host.posts().len()
    }
}

/// a 1h cache is compacted two minutes before it expires, once, under the turn's command id
#[rt::test]
async fn a_1h_cache_is_compacted_once_two_minutes_before_it_expires() {
    let h = harness();
    h.report(candidate()).await;
    assert_eq!(h.clock.next_at(), Some(T0 + HOUR - IDLE_COMPACTION_LEAD_MS));
    h.advance(WINDOW - 1).await;
    assert_eq!(h.posted(), 0);
    h.advance(1).await;
    let body = json!({ "commandId": "idle-compact:s1:t1", "idle": { "turnId": "t1" } });
    assert_eq!(h.host.posts(), [Posted { path: "/api/sessions/s1/compact".into(), body }]);
    // Polls that report the same thing again never post again.
    h.service.on_candidate("s1", candidate());
    h.service.prefs_changed();
    h.advance(MINUTE).await;
    assert_eq!(h.posted(), 1);
}

/// a 5m cache is compacted at minute 3
#[rt::test]
async fn a_5m_cache_is_compacted_at_minute_3() {
    let h = harness();
    h.report(candidate_of("t1", 5 * MINUTE, 250_000, T0)).await;
    assert_eq!(h.clock.next_at(), Some(T0 + 3 * MINUTE));
    h.advance(3 * MINUTE).await;
    assert_eq!(h.host.compactions().len(), 1);
}

/// only 'before the cache expires' compacts; an account's override wins over the default
#[rt::test]
async fn only_before_the_cache_expires_compacts() {
    use IdleCompactionMode::{BeforeCacheExpires, Off, OnReturn};
    for mode in [OnReturn, Off] {
        let h = harness();
        h.prefs.borrow_mut().claude_idle_compaction = mode;
        h.service.on_candidate("s1", candidate());
        h.advance(WINDOW).await;
        assert_eq!(h.posted(), 0, "{mode:?}");
    }
    let overridden = harness();
    overridden.prefs.borrow_mut().claude_idle_compaction_by_account = [("acc1".into(), Off)].into();
    overridden.service.on_candidate("s1", candidate());
    overridden.advance(WINDOW).await;
    assert_eq!(overridden.posted(), 0);
    let opted_in = harness();
    opted_in.prefs.borrow_mut().claude_idle_compaction = Off;
    opted_in.prefs.borrow_mut().claude_idle_compaction_by_account = [("system".into(), BeforeCacheExpires)].into();
    opted_in.chat.set(SessionSummary { account_id: Some(String::new()), ..chat_tab() });
    opted_in.service.on_candidate("s1", candidate());
    opted_in.advance(WINDOW).await;
    assert_eq!(opted_in.host.compactions().len(), 1, "the system login's override");
}

/// never another agent's chat
#[rt::test]
async fn never_another_agents_chat() {
    let h = harness();
    h.chat.set(SessionSummary { ref_id: "codex".into(), ..chat_tab() });
    h.service.on_candidate("s1", candidate());
    h.advance(WINDOW).await;
    assert_eq!(h.posted(), 0);
}

/// each guard on the tab keeps it from compacting
#[rt::test]
async fn each_guard_on_the_tab_keeps_it_from_compacting() {
    let lineage = ThreadLineage {
        parent_thread_id: "p".into(),
        relation: ThreadLineageRelation::Delegate,
        forked_from: None,
        created_at: iso(T0),
        delegation_depth: None,
        agent_created: false,
        workflow_owned: false,
        source_agent: None,
        source_model: None,
        origin: rt::Origin::new(),
    };
    let owner = WorkflowSessionOwner { workflow_id: "w".into(), run_id: "r".into(), node_id: "n".into() };
    // A busy account switch in flight: a compaction now would fail it after its stop.
    let switch = ChatBusySwitchState {
        command_id: "sw-1".into(),
        from_account_id: "acc1".into(),
        to_account_id: "acc2".into(),
        started_at: iso(T0),
        step: ChatBusySwitchStep::Settling,
        goal: None,
    };
    let goal = AgentChatGoalSummary { objective: "ship".into(), status: AgentGoalStatus::Active, continuing: true };
    let guards = [
        tab_of(|tab| tab.has_pending_approvals = Some(true)),
        tab_of(|tab| tab.has_pending_user_input = Some(true)),
        tab_of(|tab| tab.has_actionable_proposed_plan = Some(true)),
        tab_of(|tab| tab.background_liveness = Some(Some(BackgroundLiveness::Working))),
        tab_of(|tab| tab.chat_session_status = Some(ThreadSessionStatus::Running)),
        tab_of(|tab| tab.goal = Some(Some(goal))),
        SessionSummary { lineage: Some(lineage), ..chat_tab() },
        SessionSummary { owner: Some(SessionOwner::Workflow(owner)), ..chat_tab() },
        tab_of(|tab| tab.latest_turn = latest_turn("t1", TurnState::Interrupted, None, Some(iso(T0)))),
        SessionSummary { account_switch: Some(Some(switch)), ..chat_tab() },
    ];
    for guard in guards {
        let h = harness();
        h.chat.set(guard.clone());
        h.service.on_candidate("s1", candidate());
        h.advance(WINDOW).await;
        assert_eq!(h.posted(), 0, "{guard:?}");
    }
    let small = harness();
    small.service.on_candidate("s1", candidate_of("t1", HOUR, 199_999, T0));
    small.advance(WINDOW).await;
    assert_eq!(small.posted(), 0, "under 200k tokens");
}

/// a guard that clears inside the window lets it go out; one that appears cancels it
#[rt::test]
async fn a_guard_that_clears_lets_it_go_out() {
    let h = harness();
    h.chat.set(tab_of(|tab| tab.background_liveness = Some(Some(BackgroundLiveness::Working))));
    h.service.on_candidate("s1", candidate());
    h.advance(WINDOW).await;
    assert_eq!(h.posted(), 0);
    // The background work ends inside the window: the next poll moves the inputs.
    h.chat.set(chat_tab());
    h.report(candidate()).await;
    assert_eq!(h.host.compactions().len(), 1);

    let later = harness();
    later.report(candidate()).await;
    assert_eq!(later.clock.pending(), 1);
    later.chat.set(tab_of(|tab| tab.has_pending_user_input = Some(true)));
    later.report(candidate()).await;
    assert_eq!(later.clock.pending(), 0);
    later.advance(WINDOW).await;
    assert_eq!(later.posted(), 0);
}

/// the user sending (a new turn) cancels the timer, and the next turn's own window replaces it
#[rt::test]
async fn a_new_turn_replaces_the_window() {
    let h = harness();
    h.report(candidate()).await;
    // The message went out: the turn runs, the host reports no candidate.
    h.chat.set(tab_of(|tab| {
        tab.latest_turn = latest_turn("t2", TurnState::Running, Some(iso(T0)), None);
        tab.chat_session_status = Some(ThreadSessionStatus::Running);
    }));
    h.report(None).await;
    assert_eq!(h.clock.pending(), 0);
    // The new turn completes ten minutes in: its cache expires an hour after its own request.
    h.advance(10 * MINUTE).await;
    let now = h.clock.t.get();
    h.chat.set(tab_of(|tab| tab.latest_turn = latest_turn("t2", TurnState::Completed, None, Some(iso(now)))));
    h.report(candidate_of("t2", HOUR, 250_000, now)).await;
    assert_eq!(h.clock.next_at(), Some(T0 + 10 * MINUTE + HOUR - IDLE_COMPACTION_LEAD_MS));
    h.advance(WINDOW).await;
    assert_eq!(h.host.compactions(), ["idle-compact:s1:t2"]);
}

/// closing the tab or turning the setting off cancels it
#[rt::test]
async fn closing_the_tab_or_the_setting_cancels_it() {
    let closed = harness();
    closed.report(candidate()).await;
    closed.chat.close("s1");
    assert_eq!(closed.clock.pending(), 0);
    closed.advance(WINDOW).await;
    assert_eq!(closed.posted(), 0);

    let switched = harness();
    switched.report(candidate()).await;
    switched.prefs_changed(IdleCompactionMode::OnReturn).await;
    assert_eq!(switched.clock.pending(), 0);
    switched.advance(WINDOW).await;
    assert_eq!(switched.posted(), 0);
    // And back on: armed again, from the same log-derived window.
    switched.clock.t.set(T0);
    switched.prefs_changed(IdleCompactionMode::BeforeCacheExpires).await;
    assert_eq!(switched.clock.pending(), 1);
}

/// a restart re-arms from the host's candidate alone; one inside the window fires at once, one past it never
#[rt::test]
async fn a_restart_re_arms_from_the_candidate_alone() {
    // Before the window: the new process arms the same timer.
    let first = harness();
    first.report(candidate()).await;
    first.service.stop();
    assert_eq!(first.clock.pending(), 0);
    first.clock.t.set(T0 + 30 * MINUTE);
    let second = harness_with(first.clock.clone(), first.host.clone());
    second.report(candidate()).await;
    assert_eq!(first.clock.next_at(), Some(T0 + HOUR - IDLE_COMPACTION_LEAD_MS));

    // Down across the window's start: compacts the moment the first poll reports it.
    let late = harness_with(FakeClock::at(T0 + HOUR - MINUTE), FakeHost::new());
    late.report(candidate()).await;
    assert_eq!(late.host.compactions(), ["idle-compact:s1:t1"]);

    // Down past the expiry: the cache is gone, nothing is sent.
    let gone = harness_with(FakeClock::at(T0 + HOUR), FakeHost::new());
    gone.service.on_candidate("s1", candidate());
    gone.advance(HOUR).await;
    assert_eq!(gone.posted(), 0);
}

/// no double compaction: a restart in the window re-posts the same command id, which the host answers from its receipt
#[rt::test]
async fn no_double_compaction_after_a_restart() {
    let first = harness_with(FakeClock::at(T0 + HOUR - MINUTE), FakeHost::new());
    first.report(candidate()).await;
    first.service.stop();
    // A restart before the host's next summary moved on (the compaction still starting).
    let second = harness_with(first.clock.clone(), first.host.clone());
    second.report(candidate()).await;
    let posts = first.host.posts();
    assert_eq!(posts.len(), 2);
    assert_eq!(posts[0].body["commandId"], posts[1].body["commandId"]);
    assert_eq!(first.host.compactions(), ["idle-compact:s1:t1"]);
}

/// an unavailable host is tried again until the window closes; a refusal waits for the chat to change
#[rt::test]
async fn an_unavailable_host_is_tried_again() {
    let h = harness();
    h.host.answer.replace(Some(refusal(503, "HOST_UNAVAILABLE", "restarting")));
    h.service.on_candidate("s1", candidate());
    h.advance(WINDOW).await;
    assert_eq!(h.posted(), 1);
    h.advance(15_000).await;
    assert_eq!(h.posted(), 2);
    h.host.answer.replace(None);
    h.advance(15_000).await;
    assert_eq!(h.host.compactions(), ["idle-compact:s1:t1"]);

    let refused = harness();
    refused.host.answer.replace(Some(refusal(409, "TURN_NOT_IDLE", "moved on")));
    refused.service.on_candidate("s1", candidate());
    refused.advance(WINDOW).await;
    refused.advance(IDLE_COMPACTION_LEAD_MS).await;
    assert_eq!(refused.posted(), 1);
}

/// before the daemon's API is bound it waits; binding it sends a compaction that came due
#[rt::test]
async fn binding_the_api_sends_a_due_compaction() {
    let h = unattached(FakeClock::at(T0), FakeHost::new());
    h.service.on_candidate("s1", candidate());
    h.advance(WINDOW).await;
    assert_eq!(h.posted(), 0);
    h.service.attach_api(h.host.api.clone());
    h.service.idle().await;
    assert_eq!(h.host.compactions(), ["idle-compact:s1:t1"]);
}

/// the summary's candidate is validated field-wise
#[test]
fn the_summarys_candidate_is_validated_field_wise() {
    let read = |candidate: rt::json::Value| sanitize_idle_compaction_candidate(&json!({ "idleCompaction": candidate }));
    assert_eq!(sanitize_idle_compaction_candidate(&json!({ "pendingRequests": [] })), None);
    assert_eq!(read(json!(null)), Some(None));
    assert_eq!(read(json!({ "turnId": "t1", "usedTokens": "lots", "promptCacheExpiresAt": iso(T0) })), Some(None));
    assert_eq!(read(json!({ "turnId": "t1", "usedTokens": 5, "promptCacheExpiresAt": "later" })), Some(None));
    let extra = json!({ "turnId": "t1", "usedTokens": 5, "promptCacheExpiresAt": iso(T0), "promptCacheTtlMs": -1, "extra": true });
    let kept = IdleCompactionCandidate { turn_id: "t1".into(), used_tokens: 5, prompt_cache_expires_at: iso(T0), prompt_cache_ttl_ms: None };
    assert_eq!(read(extra), Some(Some(kept)));
}
