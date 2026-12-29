//! Port of apps/daemon/src/agent-chat/limit-recovery.test.ts
use super::support::{FakeApi, FakeClock, chat_input, chat_with, iso, refusal, turn_of};
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_agent_chat_3::agent_chat::chat_sessions::{ChatSessionCreateInput, ChatSessionManager};
use orq_agent_chat_3::agent_chat::limit_recovery::{
    ChatLimitRecovery, LimitRecoveryOptions, LimitRecoveryPrefs, STALE_LIMIT_MS, SwitchAndContinueInput, limit_command_id,
};
use orq_agent_chat_4::agent_chat::summary::sanitize_usage_limit_notice;
use orq_api_5::api_pkg::{
    AgentAccount, AgentAccountAgent, AgentAccountsResponse, AgentFailureReason, SessionOwner, UsageResponse, WorkflowSessionOwner,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentAdapterId, AgentChatSessionSummaryFields, ChatAutoResumeStatus, ChatBusySwitchState, ChatBusySwitchStep, ChatLimitFailover,
    ChatUsageLimitState, ThreadSessionStatus, ThreadUsageLimitNotice, TurnState, USAGE_LIMIT_CONTINUE_MESSAGE, USAGE_LIMIT_RESUME_MARGIN_MS,
    UsageLimitActionResponse, UsageLimitKind,
};
use orq_config_3::config_pkg::{AccountCooldown, AccountCooldownReason, AgentChatHome, ChatUsageLimitActionKind, parse_sessions_config};
use orq_contracts_1::mcp::daemon_api_contract::DaemonChatBox;
use orq_workflows_1::workflows::contracts::{AccountsReader, CooldownStore, UsageReader};
use orq_workflows_agent_1::workflows::agent::prompt::continue_message;
use rt::promise::after_microtasks;
use rt::{Result, json};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// 2026-10-20T12:00:00.000Z
const T0: i64 = 1_792_497_600_000;
const HOUR: i64 = 60 * 60_000;
const MARGIN: i64 = USAGE_LIMIT_RESUME_MARGIN_MS;

struct MemoryCooldowns {
    clock: Rc<FakeClock>,
    data: RefCell<IndexMap<String, AccountCooldown>>,
}
#[async_trait(?Send)]
impl CooldownStore for MemoryCooldowns {
    fn get(&self, family: &str, account_id: &str) -> Option<AccountCooldown> {
        self.data.borrow().get(&format!("{family}:{account_id}")).cloned()
    }
    async fn set(&self, family: &str, account_id: &str, cooldown: AccountCooldown) -> Result<()> {
        self.data.borrow_mut().insert(format!("{family}:{account_id}"), cooldown);
        Ok(())
    }
    fn list(&self) -> IndexMap<String, AccountCooldown> {
        let active = |cooldown: &AccountCooldown| rt::date::parse(&cooldown.until) > self.clock.t.get() as f64;
        self.data.borrow().iter().filter(|(_, cooldown)| active(cooldown)).map(|(key, cooldown)| (key.clone(), cooldown.clone())).collect()
    }
}

fn account(id: &str, agent: AgentAccountAgent) -> AgentAccount {
    AgentAccount { id: id.into(), agent, label: id.to_uppercase(), created_at: iso(T0), imported_at: iso(T0), ..Default::default() }
}

/// The managed accounts and the usage reading, as a test sets them.
#[derive(Default)]
struct Readers {
    accounts: RefCell<Vec<AgentAccount>>,
    usage: RefCell<UsageResponse>,
}
impl AccountsReader for Readers {
    fn list(&self) -> AgentAccountsResponse {
        AgentAccountsResponse { accounts: self.accounts.borrow().clone(), ..Default::default() }
    }
}
impl UsageReader for Readers {
    fn snapshot(&self) -> UsageResponse {
        self.usage.borrow().clone()
    }
}

struct Harness {
    clock: Rc<FakeClock>,
    chat: Rc<ChatSessionManager>,
    api: Rc<FakeApi>,
    cooldowns: Rc<MemoryCooldowns>,
    recovery: Rc<ChatLimitRecovery>,
    readers: Rc<Readers>,
}

const RESUME_ONLY: LimitRecoveryPrefs = LimitRecoveryPrefs { auto_resume: true, switch_account: false };
const FAILOVER: LimitRecoveryPrefs = LimitRecoveryPrefs { auto_resume: true, switch_account: true };

/// A Claude chat on acc1.
fn harness() -> Harness {
    harness_with(chat_input("claude", "acc1"), RESUME_ONLY)
}
fn codex() -> Harness {
    harness_with(chat_input("codex", "acc1"), RESUME_ONLY)
}
/// [`harness`] with the account switch on.
fn failover() -> Harness {
    harness_with(chat_input("claude", "acc1"), FAILOVER)
}
fn harness_with(input: ChatSessionCreateInput, prefs: LimitRecoveryPrefs) -> Harness {
    let h = unattached(chat_with(input), FakeClock::at(T0), FakeApi::new(), prefs);
    h.recovery.attach_api(h.api.api.clone());
    h
}
/// A daemon that started with `chat`'s tabs, before its API is bound.
fn unattached(chat: Rc<ChatSessionManager>, clock: Rc<FakeClock>, api: Rc<FakeApi>, prefs: LimitRecoveryPrefs) -> Harness {
    let cooldowns = Rc::new(MemoryCooldowns { clock: clock.clone(), data: RefCell::default() });
    let readers = Rc::new(Readers::default());
    readers.accounts.replace(["acc1", "acc2"].map(|id| account(id, AgentAccountAgent::Claude)).into());
    let recovery = ChatLimitRecovery::new(LimitRecoveryOptions {
        chat: chat.clone(),
        cooldowns: cooldowns.clone(),
        usage: readers.clone(),
        accounts: readers.clone(),
        prefs: Rc::new(move || Box::pin(async move { Ok(prefs) })),
        adapter_of: Rc::new(|ref_id| {
            Some(match ref_id {
                "opencode" => AgentAdapterId::Opencode,
                "codex" => AgentAdapterId::Codex,
                _ => AgentAdapterId::Claude,
            })
        }),
        clock: clock.clone(),
        logger: None,
        retry_ms: Some(30_000),
        settle_timeout_ms: Some(10_000),
    });
    recovery.start();
    Harness { clock, chat, api, cooldowns, recovery, readers }
}

fn notice() -> ThreadUsageLimitNotice {
    ThreadUsageLimitNotice {
        activity_id: "a1".into(),
        turn_id: Some("turn-1".into()),
        resets_at: Some(iso(T0 + HOUR)),
        message: "Usage limit reached".into(),
        at: iso(T0),
        parked: false,
        kind: None,
    }
}
fn overload() -> ThreadUsageLimitNotice {
    ThreadUsageLimitNotice {
        activity_id: "o1".into(),
        resets_at: None,
        message: "Selected model is at capacity. Please try a different model.".into(),
        kind: Some(UsageLimitKind::Overloaded),
        ..notice()
    }
}
/// The tab's switch to acc2, under way.
fn switching() -> ChatBusySwitchState {
    ChatBusySwitchState {
        command_id: "sw-1".into(),
        from_account_id: "acc1".into(),
        to_account_id: "acc2".into(),
        started_at: iso(T0),
        step: ChatBusySwitchStep::Settling,
        goal: None,
    }
}

impl Harness {
    async fn report(&self, notice: Option<ThreadUsageLimitNotice>) {
        self.recovery.on_notice("s1", notice);
        self.recovery.idle().await;
    }
    async fn advance(&self, ms: i64) {
        self.clock.advance(ms);
        self.recovery.idle().await;
    }
    /// The tab's `usageLimit`, as published.
    fn published(&self) -> Option<Option<ChatUsageLimitState>> {
        self.chat.get("s1").unwrap().usage_limit
    }
    #[track_caller]
    fn limit(&self) -> ChatUsageLimitState {
        self.published().flatten().expect("the chat is limited")
    }
    fn account(&self) -> Option<String> {
        self.chat.get("s1").unwrap().account_id
    }
    /// The host's account switch reaches the tab.
    fn switches_apply(&self) {
        let chat = self.chat.clone();
        self.api.on_account.replace(Some(Rc::new(move |body| {
            chat.set_account("s1", body["accountId"].as_str().unwrap(), AgentChatHome::Account);
        })));
    }
    /// The chat has a VM whose accounts are those `uses` takes.
    fn has_a_vm(&self, uses: impl Fn(&str) -> bool + 'static) {
        let vm = DaemonChatBox { box_id: "box-1".into(), label: "p".into(), uses_account: Rc::new(uses) };
        self.api.api.optional.borrow_mut().boxes_of_chat = Some(Rc::new(move |_| vec![vm.clone()]));
    }
    async fn set_auto_resume(&self, armed: bool) -> Result<UsageLimitActionResponse> {
        self.recovery.set_auto_resume("s1", armed).await
    }
    async fn switch_and_continue(&self, command_id: &str, account_id: Option<&str>) -> Result<UsageLimitActionResponse> {
        let input = SwitchAndContinueInput { command_id: command_id.into(), account_id: account_id.map(Into::into) };
        self.recovery.switch_and_continue("s1", input).await
    }
}

/// a limit with a provider reset is recorded, armed and cools the account down
#[rt::test]
async fn a_limit_with_a_reset_is_recorded_armed_and_cools_down() {
    let h = harness();
    h.report(Some(notice())).await;
    let state = h.limit();
    assert_eq!(state.reset_at, Some(iso(T0 + HOUR)));
    assert_eq!(state.account_id, "acc1");
    assert_eq!(state.turn_id.as_deref(), Some("turn-1"));
    assert_eq!(state.auto_resume, ChatAutoResumeStatus::Armed);
    assert_eq!(state.resume_at, Some(iso(T0 + HOUR + MARGIN)));
    let cooldown = h.cooldowns.get("claude", "acc1").unwrap();
    assert_eq!((cooldown.until, cooldown.reason), (iso(T0 + HOUR), AccountCooldownReason::UsageLimit));
    // Persisted on the tab record, so a restart rebuilds it.
    assert_eq!(json::to_value(&h.chat.records()[0])["chat"]["usageLimit"]["autoResume"], "armed");
    assert_eq!(h.clock.pending(), 1);
}

/// at the reset plus the margin the continue message goes out, under the idempotent command id
#[rt::test]
async fn at_the_reset_plus_the_margin_the_continue_message_goes_out() {
    let h = harness();
    h.api.head.replace(json!({ "interactionMode": "plan" }));
    h.report(Some(notice())).await;
    h.advance(HOUR).await;
    assert_eq!(h.api.turns().len(), 0, "not before the margin");
    h.advance(MARGIN).await;
    let turn = &h.api.turns()[0];
    assert_eq!(turn["input"], USAGE_LIMIT_CONTINUE_MESSAGE);
    let revives = rt::re!(r"subagents .* relaunch");
    assert!(revives.test(turn["input"].as_str().unwrap()), "the agent is told to revive the subagents the limit stopped");
    assert_eq!(turn["commandId"], format!("limit-resume:s1:turn-1:{}", T0 + HOUR));
    assert_eq!(turn["ifIdle"], true);
    assert_eq!(turn["interactionMode"], "plan", "the chat keeps its mode");
    assert_eq!(h.limit().auto_resume, ChatAutoResumeStatus::Resuming);
    // The resume's own message clears the limit.
    h.report(None).await;
    assert_eq!(h.published(), Some(None));
}

/// a busy account switch in flight defers the automatic resume instead of meeting its fence and disarming
#[rt::test]
async fn a_busy_switch_in_flight_defers_the_resume() {
    let h = harness();
    h.report(Some(notice())).await;
    h.chat.set_account_switch("s1", Some(switching().into()));
    h.advance(HOUR + MARGIN).await;
    assert_eq!(h.api.turns().len(), 0);
    assert_eq!(h.limit().auto_resume, ChatAutoResumeStatus::Armed, "still armed, for after the switch");
    h.chat.set_account_switch("s1", None);
    h.advance(30_000).await;
    assert_eq!(h.api.turns().len(), 1);
}

/// a resume that hits the limit again re-arms with the new reset
#[rt::test]
async fn a_resume_that_hits_the_limit_again_re_arms() {
    let h = harness();
    h.report(Some(notice())).await;
    h.advance(HOUR + MARGIN).await;
    assert_eq!(h.api.turns().len(), 1);
    h.report(None).await;
    let again = ThreadUsageLimitNotice {
        activity_id: "a2".into(),
        turn_id: Some("turn-2".into()),
        resets_at: Some(iso(T0 + 3 * HOUR)),
        at: iso(h.clock.t.get()),
        ..notice()
    };
    h.report(Some(again)).await;
    let state = h.limit();
    assert_eq!(state.auto_resume, ChatAutoResumeStatus::Armed);
    assert_eq!(state.resume_at, Some(iso(T0 + 3 * HOUR + MARGIN)));
    h.advance(2 * HOUR).await;
    assert_eq!(h.api.turns().len(), 2);
    assert_eq!(h.api.turns()[1]["commandId"], format!("limit-resume:s1:turn-2:{}", T0 + 3 * HOUR));
}

/// the same limit seen again (a later row of the same turn) keeps the user's choice
#[rt::test]
async fn the_same_limit_seen_again_keeps_the_users_choice() {
    let h = harness();
    h.report(Some(ThreadUsageLimitNotice { parked: true, ..notice() })).await;
    h.set_auto_resume(false).await.unwrap();
    h.report(Some(ThreadUsageLimitNotice { activity_id: "a9".into(), ..notice() })).await;
    let state = h.limit();
    assert_eq!(state.auto_resume, ChatAutoResumeStatus::Off);
    assert!(state.user_cancelled);
    assert_eq!(state.notice_id, "a9");
    assert!(!state.parked);
}

/// no reset from the provider: the usage reading's reset of the burnt window is used
#[rt::test]
async fn without_a_reset_the_usage_readings_is_used() {
    let h = harness();
    let session = json!({ "percent": 100, "resetsAt": iso(T0 + 2 * HOUR) });
    let account = json!({ "id": "acc1", "available": true, "stale": false, "asOf": iso(T0), "session": session, "weekly": { "percent": 40 } });
    let agent = json!({ "id": "claude", "available": true, "stale": false, "session": null, "weekly": null, "accounts": [account] });
    h.readers.usage.replace(json::from_value(json!({ "agents": [agent] })).unwrap());
    h.report(Some(ThreadUsageLimitNotice { resets_at: None, ..notice() })).await;
    assert_eq!(h.limit().reset_at, Some(iso(T0 + 2 * HOUR)));
    assert_eq!(h.limit().auto_resume, ChatAutoResumeStatus::Armed);
}

/// no reset known at all: limited, never scheduled; an old one or a past reset is history
#[rt::test]
async fn no_reset_at_all_is_never_scheduled() {
    let unknown = ThreadUsageLimitNotice { resets_at: None, ..notice() };
    let h = harness();
    h.report(Some(unknown.clone())).await;
    assert_eq!(h.limit().auto_resume, ChatAutoResumeStatus::Unscheduled);
    assert_eq!(h.limit().resume_at, None);
    assert_eq!(h.clock.pending(), 0);
    h.advance(10 * HOUR).await;
    assert_eq!(h.api.turns().len(), 0);

    let old = harness();
    old.report(Some(ThreadUsageLimitNotice { at: iso(T0 - STALE_LIMIT_MS - 1), ..unknown })).await;
    assert_eq!(old.published(), None);
    let expired = ThreadUsageLimitNotice { resets_at: Some(iso(T0 - 60_000)), ..notice() };
    let past = harness();
    past.report(Some(ThreadUsageLimitNotice { at: iso(T0 - 8 * HOUR), ..expired.clone() })).await;
    assert_eq!(past.published(), None, "a reset already past at detection never resumes");
    let fresh = harness();
    fresh.report(Some(expired)).await;
    assert_eq!(fresh.limit().auto_resume, ChatAutoResumeStatus::Off, "a fresh limit with an expired reset is shown, not resumed");
    assert_eq!(fresh.limit().reset_at, Some(iso(T0 - 60_000)));
    assert_eq!(fresh.clock.pending(), 0);
}

/// skip rules: the user writing, a pending approval, a cancelled resume, a closed chat, a busy chat
#[rt::test]
async fn skip_rules() {
    let wrote = harness();
    wrote.report(Some(notice())).await;
    wrote.report(None).await;
    wrote.advance(2 * HOUR).await;
    assert_eq!(wrote.api.turns().len(), 0);
    assert_eq!(wrote.published(), Some(None));

    let approval = harness();
    approval.report(Some(notice())).await;
    approval.chat.apply_fields("s1", &AgentChatSessionSummaryFields { has_pending_approvals: Some(true), ..Default::default() });
    approval.advance(2 * HOUR).await;
    assert_eq!(approval.api.turns().len(), 0);
    assert_eq!(approval.limit().auto_resume, ChatAutoResumeStatus::Off, "disarmed");

    let cancelled = harness();
    cancelled.report(Some(notice())).await;
    cancelled.set_auto_resume(false).await.unwrap();
    cancelled.advance(2 * HOUR).await;
    assert_eq!(cancelled.api.turns().len(), 0);

    let closed = harness();
    closed.report(Some(notice())).await;
    closed.chat.close("s1");
    closed.advance(2 * HOUR).await;
    assert_eq!(closed.api.turns().len(), 0);
    assert_eq!(closed.clock.pending(), 0);

    let busy = harness();
    busy.report(Some(notice())).await;
    busy.api.turn_answer.replace(refusal(409, "TURN_NOT_IDLE", "busy"));
    busy.advance(2 * HOUR).await;
    assert_eq!(busy.api.turns().len(), 1);
    assert_eq!(busy.limit().auto_resume, ChatAutoResumeStatus::Off, "a busy chat is not resumed and not retried");
    assert_eq!(busy.clock.pending(), 0);
}

/// the host restarting at the resume retries it later, under the same command id
#[rt::test]
async fn a_restarting_host_is_retried_under_the_same_id() {
    let h = harness();
    h.report(Some(notice())).await;
    h.api.turn_answer.replace(refusal(503, "HOST_UNAVAILABLE", "restarting"));
    h.advance(HOUR + MARGIN).await;
    assert_eq!(h.limit().auto_resume, ChatAutoResumeStatus::Armed);
    h.api.turn_answer.replace(super::support::ok(9));
    h.advance(30_000).await;
    let turns = h.api.turns();
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[0]["commandId"], turns[1]["commandId"]);
}

/// re-arm after cancelling, and the setting turning off disarms every armed chat
#[rt::test]
async fn re_arming_and_the_setting() {
    let h = harness();
    h.report(Some(notice())).await;
    h.set_auto_resume(false).await.unwrap();
    assert_eq!(h.clock.pending(), 0);
    h.set_auto_resume(true).await.unwrap();
    assert_eq!(h.limit().auto_resume, ChatAutoResumeStatus::Armed);
    assert!(!h.limit().user_cancelled);
    h.recovery.prefs_changed(LimitRecoveryPrefs { auto_resume: false, switch_account: false });
    h.recovery.idle().await;
    assert_eq!(h.limit().auto_resume, ChatAutoResumeStatus::Off);
    h.recovery.prefs_changed(RESUME_ONLY);
    h.recovery.idle().await;
    assert_eq!(h.limit().auto_resume, ChatAutoResumeStatus::Armed, "the setting re-arms what it disarmed");
    let unknown = harness();
    unknown.report(Some(ThreadUsageLimitNotice { resets_at: None, ..notice() })).await;
    let error = unknown.set_auto_resume(true).await.unwrap_err();
    assert!(error.message().contains("reset time is unknown"), "{error}");
}

/// The tabs of `h`, as the next boot adopts them.
fn adopted(h: &Harness) -> Rc<ChatSessionManager> {
    let chat = ChatSessionManager::new(Default::default());
    chat.adopt(&h.chat.records());
    chat
}

/// boot: a persisted schedule is rebuilt, and a reset that passed while the daemon was down resumes at once
#[rt::test]
async fn boot_rebuilds_a_persisted_schedule() {
    let first = harness();
    first.report(Some(notice())).await;
    first.recovery.stop();
    // The daemon is down past the reset; the next boot adopts the same records.
    let next = unattached(adopted(&first), FakeClock::at(T0 + 3 * HOUR), FakeApi::new(), RESUME_ONLY);
    assert_eq!(next.api.turns().len(), 0, "nothing goes out before the daemon's API is bound");
    next.recovery.attach_api(next.api.api.clone());
    next.advance(0).await;
    assert_eq!(next.api.turns().len(), 1);
    assert_eq!(next.api.turns()[0]["commandId"], format!("limit-resume:s1:turn-1:{}", T0 + HOUR));
}

/// boot: an action cut short by a restart runs again under its own command id (receipts dedupe it)
#[rt::test]
async fn boot_runs_an_action_cut_short_again() {
    let first = harness();
    first.report(Some(notice())).await;
    first.advance(HOUR + MARGIN).await;
    assert_eq!(first.limit().auto_resume, ChatAutoResumeStatus::Resuming);
    let host = FakeApi::with_receipts(first.api.receipts.clone());
    let next = unattached(adopted(&first), FakeClock::at(T0), host, RESUME_ONLY);
    next.recovery.attach_api(next.api.api.clone());
    next.recovery.idle().await;
    assert_eq!(next.api.turns().len(), 1);
    assert_eq!(next.api.turns()[0]["commandId"], first.api.turns()[0]["commandId"]);
}

/// boot: an automatic switch that no longer goes out leaves the resume as the setting has it
#[rt::test]
async fn boot_leaves_the_resume_as_the_setting_has_it() {
    for (auto_resume, older_record, stands) in
        [(false, false, ChatAutoResumeStatus::Off), (false, true, ChatAutoResumeStatus::Off), (true, true, ChatAutoResumeStatus::Armed)]
    {
        let prefs = LimitRecoveryPrefs { auto_resume, switch_account: true };
        let first = harness_with(chat_input("claude", "acc1"), prefs);
        first.switches_apply();
        first.report(Some(notice())).await;
        let mut records = first.chat.records();
        let action = records[0].chat.as_mut().unwrap().usage_limit.as_mut().unwrap().action.as_mut().unwrap();
        assert_eq!(action.kind, ChatUsageLimitActionKind::Switch);
        if older_record {
            action.replaced = None;
        }
        let chat = ChatSessionManager::new(Default::default());
        chat.adopt(&records);
        let next = unattached(chat, FakeClock::at(T0), FakeApi::new(), prefs);
        next.api.turn_answer.replace(refusal(409, "COMMAND_REJECTED", "no"));
        next.recovery.attach_api(next.api.api.clone());
        next.recovery.idle().await;
        assert_eq!(next.api.turns().len(), 1);
        assert_eq!(next.limit().auto_resume, stands);
        assert_eq!(next.clock.pending(), usize::from(stands == ChatAutoResumeStatus::Armed));
    }
}

/// boot: a user's action that no longer goes out leaves the resume scheduled as it was
#[rt::test]
async fn boot_leaves_the_resume_scheduled_after_a_users_action() {
    let first = harness();
    first.report(Some(notice())).await;
    let scheduled = first.limit().resume_at;
    first.recovery.resume_now("s1", "c1").await.unwrap();
    let stored = parse_sessions_config(&json!({ "sessions": json::to_value(&first.chat.records()) })).unwrap();
    let chat = ChatSessionManager::new(Default::default());
    chat.adopt(&stored.sessions);
    let next = unattached(chat, FakeClock::at(T0), FakeApi::new(), RESUME_ONLY);
    next.api.turn_answer.replace(refusal(409, "COMMAND_REJECTED", "no"));
    next.recovery.attach_api(next.api.api.clone());
    next.recovery.idle().await;
    assert_eq!(next.api.turns().len(), 1);
    assert_eq!((next.limit().auto_resume, next.limit().resume_at), (ChatAutoResumeStatus::Armed, scheduled));
    assert_eq!(next.clock.pending(), 1);
}

/// failover (opt-in): moves to the least-used other account and continues with the workflows' message
#[rt::test]
async fn failover_moves_to_another_account_and_continues() {
    let h = failover();
    h.switches_apply();
    h.report(Some(notice())).await;
    assert_eq!(h.api.sent("account")[0]["accountId"], "acc2");
    let input = h.api.turns()[0]["input"].as_str().unwrap().to_owned();
    assert_eq!(input, continue_message(false, Some(AgentFailureReason::UsageLimit)));
    assert!(rt::re!(r"subagents .* relaunch").test(&input), "the move revives stopped subagents too");
    let moved = ChatLimitFailover { from_account_id: "acc1".into(), to_account_id: "acc2".into(), at: iso(T0), automatic: true };
    assert_eq!(h.chat.get("s1").unwrap().limit_failover, Some(Some(moved)));
    h.recovery.dismiss_failover("s1").await.unwrap();
    assert_eq!(h.chat.get("s1").unwrap().limit_failover, Some(None));
}

/// failover with every other account cooling down falls back to the resume at the earliest reset
#[rt::test]
async fn failover_with_every_account_cooling_down_falls_back() {
    let h = failover();
    let cooldown = AccountCooldown {
        until: iso(T0 + 30 * 60_000),
        reason: AccountCooldownReason::UsageLimit,
        set_at: iso(T0),
        detail: None,
        extra: Default::default(),
    };
    h.cooldowns.set("claude", "acc2", cooldown).await.unwrap();
    h.report(Some(notice())).await;
    assert_eq!(h.api.sent("account").len(), 0);
    assert_eq!(h.limit().auto_resume, ChatAutoResumeStatus::Armed);
    assert_eq!(h.limit().resume_at, Some(iso(T0 + 30 * 60_000 + MARGIN)));
    // At acc2's reset the chat moves to it.
    h.switches_apply();
    h.advance(30 * 60_000 + MARGIN).await;
    assert_eq!(h.api.sent("account")[0]["accountId"], "acc2");
    assert_eq!(h.api.turns().len(), 1);
}

/// a chat that moved but could not be told to continue is told once the host is back, under the same command id
#[rt::test]
async fn a_chat_that_moved_but_was_not_told_is_told_once_the_host_is_back() {
    let h = harness_with(chat_input("claude", "acc1"), LimitRecoveryPrefs { auto_resume: false, switch_account: true });
    h.readers.accounts.borrow_mut().push(account("acc3", AgentAccountAgent::Claude));
    h.switches_apply();
    h.api.turn_answer.replace(refusal(503, "HOST_UNAVAILABLE", "restarting"));
    h.report(Some(notice())).await;
    assert_eq!(h.account().as_deref(), Some("acc2"));
    h.api.turn_answer.replace(super::support::ok(9));
    h.advance(30_000).await;
    assert_eq!(h.api.sent("account").len(), 1, "the account is switched once");
    let turns = h.api.turns();
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[0]["commandId"], turns[1]["commandId"]);
    assert_eq!(turns[1]["input"], continue_message(false, Some(AgentFailureReason::UsageLimit)));
    let moved = h.chat.get("s1").unwrap().limit_failover.flatten().unwrap();
    assert_eq!((moved.from_account_id.as_str(), moved.to_account_id.as_str()), ("acc1", "acc2"));
    h.advance(HOUR).await;
    assert_eq!(h.api.turns().len(), 2, "sent once the host took it, and not again");
}

/// never fails over for OpenCode: it only resumes
#[rt::test]
async fn never_fails_over_for_opencode() {
    let h = harness_with(chat_input("opencode", ""), FAILOVER);
    h.report(Some(notice())).await;
    assert_eq!(h.api.sent("account").len(), 0);
    assert_eq!(h.limit().auto_resume, ChatAutoResumeStatus::Armed);
    let error = h.switch_and_continue("c1", None).await.unwrap_err();
    assert!(error.message().contains("cannot be switched"), "{error}");
}

/// a chat with a VM moves only to an account that VM already has, and otherwise waits with the usual limit message
#[rt::test]
async fn a_chat_with_a_vm_waits_when_the_vm_has_no_other_account() {
    let h = failover();
    h.has_a_vm(|_| false);
    h.switches_apply();
    h.report(Some(notice())).await;
    assert_eq!(h.account().as_deref(), Some("acc1"), "no account moved, so the VM gained no login");
    assert!(!h.api.posts().iter().any(|post| post.body.to_string().contains("acc2")));
    let state = h.chat.usage_limit_of("s1").unwrap();
    assert_eq!(state.message.as_deref(), Some("Usage limit reached"));
    assert_eq!(state.auto_resume, ChatAutoResumeStatus::Armed);
    assert_eq!(state.resume_at, Some(iso(T0 + HOUR + MARGIN)), "it resumes at its own reset, not on the switch's retry");

    // A person's switch is their own decision, to any account.
    let answer = h.switch_and_continue("c1", Some("acc2")).await.unwrap();
    assert_eq!(answer.limit_failover.unwrap().to_account_id, "acc2");
}

/// a chat with a VM fails over by itself to an account that VM already has
#[rt::test]
async fn a_chat_with_a_vm_fails_over_to_an_account_the_vm_has() {
    let h = failover();
    h.readers.accounts.borrow_mut().push(account("acc3", AgentAccountAgent::Claude));
    h.has_a_vm(|account_id| account_id == "acc3");
    h.switches_apply();
    h.report(Some(notice())).await;
    assert_eq!(h.account().as_deref(), Some("acc3"));
}

/// a moved chat whose VM cannot use its new account keeps the resume at the reset
#[rt::test]
async fn a_moved_chat_whose_vm_cannot_use_its_new_account_keeps_the_resume_at_the_reset() {
    let h = failover();
    h.switches_apply();
    h.api.turn_answer.replace(refusal(503, "HOST_UNAVAILABLE", "restarting"));
    h.report(Some(notice())).await;
    h.api.turn_answer.replace(super::support::ok(9));
    h.has_a_vm(|_| false);
    h.advance(30_000).await;
    assert_eq!(h.api.turns().len(), 1);
    h.advance(HOUR + MARGIN).await;
    assert_eq!(h.api.turns()[1]["commandId"], format!("limit-resume:s1:turn-1:{}", T0 + HOUR));
}

/// manual switch and resume now: idempotent by the client's command id, refused when nothing is limited
#[rt::test]
async fn manual_switch_and_resume_now() {
    let h = harness();
    let error = h.recovery.resume_now("s1", "c0").await.unwrap_err();
    assert!(error.message().contains("not stopped on a usage limit"), "{error}");
    h.report(Some(notice())).await;
    h.switches_apply();
    let moved = h.switch_and_continue("c1", None).await.unwrap().limit_failover.unwrap();
    assert_eq!((moved.to_account_id.as_str(), moved.automatic), ("acc2", false));
    assert_eq!(h.api.turns()[0]["commandId"], "c1:turn");

    let now = harness();
    now.report(Some(notice())).await;
    now.recovery.resume_now("s1", "c2").await.unwrap();
    assert_eq!(now.api.turns()[0]["commandId"], "c2");
    assert_eq!(now.api.turns()[0]["input"], USAGE_LIMIT_CONTINUE_MESSAGE);
    assert_eq!(now.clock.pending(), 0, "the schedule is gone once resumed");
}

/// a parked turn is interrupted, and the resume waits for it to settle on the bus
#[rt::test]
async fn a_parked_turn_is_interrupted_first() {
    let turn = |state, status| AgentChatSessionSummaryFields {
        latest_turn: turn_of("turn-1", state),
        chat_session_status: Some(status),
        ..Default::default()
    };
    let h = harness();
    h.chat.apply_fields("s1", &turn(TurnState::Running, ThreadSessionStatus::Running));
    let (chat, bus) = (h.chat.clone(), Rc::downgrade(&h.api));
    let turns_before_settling = Rc::new(Cell::new(None));
    let seen = turns_before_settling.clone();
    h.api.on_interrupt.replace(Some(Rc::new(move |_| {
        let (chat, bus, seen) = (chat.clone(), bus.clone(), seen.clone());
        let settled = turn(TurnState::Interrupted, ThreadSessionStatus::Ready);
        rt::spawn(async move {
            after_microtasks(16).await;
            let bus = bus.upgrade().unwrap();
            seen.set(Some(bus.turns().len()));
            chat.apply_fields("s1", &settled);
            bus.emit("s1");
        })
        .detach();
    })));
    h.report(Some(ThreadUsageLimitNotice { parked: true, ..notice() })).await;
    h.recovery.resume_now("s1", "c3").await.unwrap();
    let interrupt = &h.api.interrupts()[0];
    assert_eq!(interrupt["commandId"], "c3:interrupt");
    assert_eq!(interrupt["turnId"], "turn-1");
    assert_eq!(turns_before_settling.get(), Some(0), "nothing was sent before the turn settled");
    assert_eq!(h.api.turns()[0]["commandId"], "c3");
}

/// workflow-owned chats are left to the workflow engine
#[rt::test]
async fn workflow_owned_chats_are_left_alone() {
    let owner = WorkflowSessionOwner { workflow_id: "w".into(), run_id: "r".into(), node_id: "n".into() };
    let input = ChatSessionCreateInput { owner: Some(SessionOwner::Workflow(owner)), ..chat_input("claude", "acc1") };
    let h = harness_with(input, RESUME_ONLY);
    h.report(Some(notice())).await;
    assert_eq!(h.published(), None);
}

/// command ids stay within the route's bound
#[test]
fn command_ids_stay_within_the_routes_bound() {
    let id = limit_command_id("limit-resume", &"s".repeat(40), &[&"t".repeat(400), "123"]);
    assert!(id.len() <= 160);
    assert!(id.starts_with("limit-resume:"));
    assert_eq!(limit_command_id("limit-resume", "s1", &["turn-1", "5"]), "limit-resume:s1:turn-1:5");
}

/// the summary's usageLimit is read tolerantly
#[test]
fn the_summarys_usage_limit_is_read_tolerantly() {
    let read = |limit: json::Value| sanitize_usage_limit_notice(&json!({ "usageLimit": limit }));
    let at = iso(T0);
    assert_eq!(sanitize_usage_limit_notice(&json!({})), None, "an older host sends no field");
    assert_eq!(read(json!(null)), Some(None));
    assert_eq!(read(json!({ "activityId": 3 })), Some(None), "malformed is none");
    let kept = ThreadUsageLimitNotice {
        activity_id: "a".into(),
        turn_id: None,
        resets_at: None,
        message: String::new(),
        at: at.clone(),
        parked: false,
        kind: None,
    };
    assert_eq!(read(json!({ "activityId": "a", "turnId": null, "at": at, "resetsAt": "soon", "parked": "yes" })), Some(Some(kept)));
    let unknown = json!({ "activityId": "a", "turnId": null, "at": at, "kind": "solar-flare" });
    assert_eq!(read(unknown), Some(None), "an unknown kind is not acted on");
    let overloaded = read(json!({ "activityId": "a", "turnId": null, "at": at, "kind": "overloaded" }));
    assert_eq!(overloaded.flatten().unwrap().kind, Some(UsageLimitKind::Overloaded));
}

/// an overload is retried shortly: no cooldown, no account switch, the continue message after the base wait
#[rt::test]
async fn an_overload_is_retried_shortly() {
    let h = harness_with(chat_input("codex", "acc1"), FAILOVER);
    h.readers.accounts.replace(["acc1", "acc2"].map(|id| account(id, AgentAccountAgent::Codex)).into());
    h.report(Some(overload())).await;
    let state = h.limit();
    assert_eq!(state.kind, Some(UsageLimitKind::Overloaded));
    assert_eq!(state.auto_resume, ChatAutoResumeStatus::Armed);
    assert_eq!(state.reset_at, Some(iso(T0 + 30_000)));
    assert_eq!(state.resume_at, Some(iso(T0 + 30_000)), "no reset margin");
    assert!(h.cooldowns.data.borrow().is_empty(), "the account is not cooled down");
    assert_eq!(json::to_value(&h.chat.records()[0])["chat"]["usageLimit"]["kind"], "overloaded", "persisted");
    h.advance(28_500).await;
    assert_eq!(h.api.turns().len(), 0);
    h.advance(1_500).await;
    assert_eq!(h.api.sent("account").len(), 0, "never switches accounts");
    let turn = &h.api.turns()[0];
    assert_eq!(turn["input"], USAGE_LIMIT_CONTINUE_MESSAGE);
    assert_eq!(turn["commandId"], format!("limit-resume:s1:turn-1:{}", T0 + 30_000));
}

/// an overload met again after a retry waits twice as long, up to the cap; a quiet spell starts over
#[rt::test]
async fn an_overload_met_again_waits_twice_as_long() {
    let h = codex();
    let met = |n: usize| ThreadUsageLimitNotice {
        activity_id: format!("o{n}"),
        turn_id: Some(format!("turn-{n}")),
        at: iso(h.clock.t.get()),
        ..overload()
    };
    let wait = || rt::date::parse(&h.limit().resume_at.unwrap()) as i64 - h.clock.t.get();
    let mut waits = Vec::new();
    for n in 1..=6 {
        h.report(Some(met(n))).await;
        waits.push(wait());
        h.advance(wait()).await;
        assert_eq!(h.api.turns().len(), n);
        h.report(None).await;
    }
    assert_eq!(waits, [30_000, 60_000, 120_000, 240_000, 300_000, 300_000]);
    h.advance(HOUR).await;
    h.report(Some(met(9))).await;
    assert_eq!(wait(), 30_000);
}

/// an overload that blocked a Codex goal is retried with /goal resume
#[rt::test]
async fn an_overload_that_blocked_a_goal_resumes_the_goal() {
    let h = codex();
    h.api.head.replace(json!({ "goal": { "objective": "ship it", "status": "blocked", "updatedAt": iso(T0) } }));
    h.report(Some(overload())).await;
    h.advance(30_000).await;
    assert_eq!(h.api.turns()[0]["input"], "/goal resume");
}

/// an overload seen late (a daemon restart) is retried at once; with the setting off it is only recorded
#[rt::test]
async fn an_overload_seen_late_is_retried_at_once() {
    let late = codex();
    late.clock.advance(10 * 60_000);
    late.report(Some(overload())).await;
    assert_eq!(late.limit().resume_at, Some(iso(late.clock.t.get())));
    late.advance(0).await;
    assert_eq!(late.api.turns().len(), 1);

    let off = harness_with(chat_input("codex", "acc1"), LimitRecoveryPrefs { auto_resume: false, switch_account: false });
    off.report(Some(overload())).await;
    assert_eq!(off.limit().auto_resume, ChatAutoResumeStatus::Off);
    assert_eq!(off.clock.pending(), 0);
    off.set_auto_resume(true).await.unwrap();
    assert_eq!(off.limit().resume_at, Some(iso(T0 + 30_000)), "re-armed with no reset margin");
}
