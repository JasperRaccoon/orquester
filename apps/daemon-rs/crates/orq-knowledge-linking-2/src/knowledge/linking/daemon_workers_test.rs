//! Port of apps/daemon/src/knowledge/linking/daemon-workers.test.ts
use super::super::indexer_profile::KNOWLEDGE_INDEXER_PROFILE_ID;
use super::*;
use orq_api_5::api_pkg::{
    AgentAccount, AgentAccountAgent, AgentAccountDefaults, AgentAccountsResponse, EventMessage, KNOWLEDGE_DEFAULT_ACCOUNT_POLICY,
    UsageResponse,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{agent_chat_command_path, agent_chat_routes};
use orq_config_3::config_pkg::{AccountCooldown, AccountPolicyStrategy};
use orq_contracts_1::mcp::daemon_api_contract::DaemonResponse;
use orq_mcp_3::mcp::testing::{Call, FakeDaemonApi};
use orq_workflows_agent_1::workflows::agent::failover::empty_memory;
use orq_workflows_agent_1::workflows::agent::testing::fake_clock::{FakeClock, flush_async};
use rt::promise::Deferred;
use rt::re;
use serde_json::Value;
use std::cell::Cell;

struct Accounts(&'static [&'static str]);
impl AccountsReader for Accounts {
    fn list(&self) -> AgentAccountsResponse {
        let account = |id: &&str| AgentAccount {
            id: (*id).into(),
            agent: AgentAccountAgent::Claude,
            label: (*id).into(),
            email: None,
            plan: None,
            needs_reauth: false,
            login_expires_at: None,
            created_at: "t".into(),
            imported_at: "t".into(),
        };
        AgentAccountsResponse { accounts: self.0.iter().map(account).collect(), defaults: AgentAccountDefaults::default() }
    }
}
struct NoUsage;
impl UsageReader for NoUsage {
    fn snapshot(&self) -> UsageResponse {
        UsageResponse::default()
    }
}
struct NoCooldowns;
#[async_trait(?Send)]
impl CooldownStore for NoCooldowns {
    fn get(&self, _: &str, _: &str) -> Option<AccountCooldown> {
        None
    }
    async fn set(&self, _: &str, _: &str, _: AccountCooldown) -> Result<()> {
        Ok(())
    }
    fn list(&self) -> IndexMap<String, AccountCooldown> {
        IndexMap::new()
    }
}

fn ok(body: Value) -> DaemonResponse {
    DaemonResponse { status: 200, body }
}
fn summary() -> Value {
    json!({
        "id": "s1", "kind": "agent-chat", "refId": "claude", "title": "Knowledge indexer", "projectPath": "/plugin/workers", "cwd": "/plugin/workers",
        "cols": 0, "rows": 0, "status": "running", "order": 0, "createdAt": "2026-10-23T10:00:00.000Z"
    })
}
/// The chat's head, with the two fields a head cannot be read without (TS's fixture leaves them out).
fn head(status: &str, active_turn: Value) -> Value {
    json!({ "adapter": "claude", "runtimeMode": "full-access", "session": { "status": status, "activeTurnId": active_turn } })
}
fn snapshot(thread: Value) -> DaemonResponse {
    ok(json!({ "kind": "snapshot", "thread": thread }))
}

/// `create`: the status and code of a refused `POST /api/sessions`.
fn fake_api(create: Option<(i64, &'static str)>) -> Rc<FakeDaemonApi> {
    let thread = json!({
        "head": head("ready", Value::Null),
        "turns": [
            // The adapters' convention: `inputTokens` already holds the cache reads and writes (100 fresh + 900 + 50).
            { "turnId": "t1", "state": "completed", "tokenUsage": {
                "usageScope": "main_agent", "usageStatus": "complete", "inputTokens": 1050, "cachedInputTokens": 900, "cacheCreationTokens": 50,
                "outputTokens": 40, "hasSubagents": false
            } },
            { "turnId": "t2", "state": "completed" }
        ],
        "items": [],
        "pending": { "approvals": [], "userInputs": [] }
    });
    let models = json!([{ "slug": "sonnet", "name": "Sonnet" }, { "slug": "opus", "name": "Opus" }]);
    let created = match create {
        Some((status, code)) => DaemonResponse { status, body: json!({ "code": code, "message": "refused" }) },
        None => ok(summary()),
    };
    // The newest route that takes a request answers it.
    let api = FakeDaemonApi::new();
    api.on(DaemonMethod::Post, "*", ok(json!({ "seq": 1 })))
        .on(DaemonMethod::Delete, "*", DaemonResponse { status: 204, body: Value::Null })
        .on(
            DaemonMethod::Get,
            "/api/registry",
            ok(json!({ "agents": [{ "id": "claude", "name": "Claude Code", "enabled": true, "chat": { "adapter": "claude" } }] })),
        )
        .on(DaemonMethod::Get, agent_chat_routes::PROVIDERS, ok(json!({ "providers": [{ "id": "claude", "installed": true, "models": models }] })))
        .on(DaemonMethod::Get, "/api/agent-accounts", ok(json::to_value(&Accounts(&["c1", "c2"]).list())))
        .on(DaemonMethod::Post, "/api/sessions", created)
        .on(DaemonMethod::Get, "/api/sessions", ok(json!([summary()])))
        .on(DaemonMethod::Get, &agent_chat_routes::thread("s1"), snapshot(thread))
}

fn candidate() -> DaemonWorkerCandidate {
    let agent = AgentCandidate {
        agent: "claude".into(),
        model: "sonnet".into(),
        account_id: "c1".into(),
        family: "claude".into(),
        cooldown_account: Some("c1".into()),
        ..Default::default()
    };
    WorkerCandidate { account_id: "c1".into(), model: "sonnet".into(), agent: Some(agent) }
}

type Settings = Rc<RefCell<KnowledgeSettings>>;
fn port_with(api: &Rc<FakeDaemonApi>, settings: &Settings, profile: std::result::Result<&'static str, &'static str>) -> Rc<dyn WorkerSessionPort> {
    let settings = settings.clone();
    create_daemon_worker_sessions(DaemonWorkerSessionsDeps {
        api: api.clone(),
        accounts: Rc::new(Accounts(&["c1", "c2"])),
        usage: Rc::new(NoUsage),
        cooldowns: Rc::new(NoCooldowns),
        clock: FakeClock::new(),
        settings: Rc::new(move || settings.borrow().clone()),
        work_dir: "/plugin/workers".into(),
        ensure_profile: Rc::new(move || Box::pin(async move { profile.map(str::to_owned).map_err(Error::new) })),
    })
}
fn port(api: &Rc<FakeDaemonApi>) -> Rc<dyn WorkerSessionPort> {
    port_with(api, &Settings::default(), Ok(KNOWLEDGE_INDEXER_PROFILE_ID))
}
/// Settings whose policy tries these accounts only, in order.
fn fixed(model: Option<&str>, accounts: &[&str]) -> KnowledgeSettings {
    let mut policy = KNOWLEDGE_DEFAULT_ACCOUNT_POLICY.clone();
    policy.strategy = AccountPolicyStrategy::Fixed;
    policy.accounts = Some(accounts.iter().map(|id| (*id).to_owned()).collect());
    KnowledgeSettings { account_policy: policy, model: model.map(str::to_owned), ..Default::default() }
}
async fn picked(sessions: &Rc<dyn WorkerSessionPort>, busy: &[(&str, i64)]) -> WorkerCandidate {
    let busy = busy.iter().map(|(id, chats)| ((*id).to_owned(), *chats)).collect();
    match sessions.pick(&RefCell::new(empty_memory()), &busy).await.unwrap() {
        WorkerPick::Chosen(candidate) => candidate,
        WorkerPick::None(pause) => panic!("no account: {pause:?}"),
    }
}

// createDaemonWorkerSessions

/// picks from the current account policy with Sonnet by default and the configured model after an edit
#[rt::test]
async fn picks_from_the_current_policy_and_model() {
    let api = fake_api(None);
    let settings: Settings = Rc::new(RefCell::new(fixed(None, &["c2"])));
    let sessions = port_with(&api, &settings, Ok(KNOWLEDGE_INDEXER_PROFILE_ID));
    let first = picked(&sessions, &[]).await;
    assert_eq!((&*first.account_id, &*first.model), ("c2", "sonnet"));

    settings.replace(fixed(Some("opus"), &["c1"]));
    let next = picked(&sessions, &[]).await;
    assert_eq!((&*next.account_id, &*next.model), ("c1", "opus"));
}

/// spreads the chats: an eligible account with fewer of the pool's chats first, the policy's order among equals
#[rt::test]
async fn spreads_the_chats_over_the_accounts() {
    let api = fake_api(None);
    let settings = Settings::default();
    let sessions = port_with(&api, &settings, Ok(KNOWLEDGE_INDEXER_PROFILE_ID));
    assert_eq!(picked(&sessions, &[]).await.account_id, "c1");
    assert_eq!(picked(&sessions, &[("c1", 2)]).await.account_id, "c2");
    assert_eq!(picked(&sessions, &[("c1", 3), ("c2", 1)]).await.account_id, "c2");
    assert_eq!(picked(&sessions, &[("c1", 1), ("c2", 1)]).await.account_id, "c1");
    // An account the policy does not allow is never picked to even the load out.
    settings.replace(fixed(None, &["c1"]));
    assert_eq!(picked(&sessions, &[("c1", 5)]).await.account_id, "c1");
}

/// creates an unattended, full-access chat the indexer owns, in the empty workers dir, with the managed profile
#[rt::test]
async fn creates_an_unattended_chat_the_indexer_owns() {
    let api = fake_api(None);
    let session_id = port(&api).start(&candidate(), "kr_1", &RefCell::new(empty_memory())).await.unwrap();
    assert_eq!(session_id, "s1");
    let requests = api.calls.take();
    let create = requests.iter().find(|r| r.method == DaemonMethod::Post && r.path == "/api/sessions").unwrap();
    assert_eq!(
        create.body,
        Some(json!({
            "kind": "agent-chat",
            "refId": "claude",
            "projectPath": "/plugin/workers",
            "cwd": "/plugin/workers",
            "title": "Knowledge indexer · kr_1",
            "accountId": "c1",
            "profileId": KNOWLEDGE_INDEXER_PROFILE_ID,
            "chat": { "accountId": "c1", "modelSelection": { "model": "sonnet", "options": [] }, "runtimeMode": "full-access", "unattended": true },
            "owner": { "kind": "knowledge-indexer", "runId": "kr_1" }
        }))
    );
    let turn = requests.iter().find(|r| r.path == agent_chat_command_path("s1", AgentChatCommandName::Turn)).unwrap();
    assert_eq!(turn.body.as_ref().unwrap()["input"], KNOWLEDGE_WORKER_PROMPT);
}

/// a refused create passes the account over; a profile that cannot be prepared is fatal
#[rt::test]
async fn a_refused_create_passes_the_account_over_and_a_failed_profile_is_fatal() {
    let start = async |sessions: Rc<dyn WorkerSessionPort>, memory: &RefCell<FailoverMemory>| -> WorkerStartError {
        let error = sessions.start(&candidate(), "kr_1", memory).await.unwrap_err();
        error.downcast_ref::<WorkerStartError>().unwrap().clone()
    };
    let memory = RefCell::new(empty_memory());
    assert!(!start(port(&fake_api(Some((400, "SESSION_UNAVAILABLE")))), &memory).await.fatal);
    assert_eq!(memory.borrow().unusable, ["claude:c1"]);
    assert!(start(port(&fake_api(Some((400, "PROFILE_NOT_READY")))), &RefCell::new(empty_memory())).await.fatal);
    let no_profile = port_with(&fake_api(None), &Settings::default(), Err("disk full"));
    let error = start(no_profile, &RefCell::new(empty_memory())).await;
    assert!(error.fatal && re!("disk full").test(&error.message), "{error:?}");
}

/// interrupt() resolves only once the interrupted turn has ended (on the session's events), so its usage counts
#[rt::test]
async fn interrupt_resolves_once_the_turn_has_ended() {
    let api = fake_api(None);
    // The chat is mid-turn: t3 runs and has not reported its usage yet.
    let running = Rc::new(Cell::new(true));
    // Resolves when the wait first reads the thread after the interrupt was sent.
    let waiting: Deferred<()> = Deferred::new();
    let interrupt = agent_chat_command_path("s1", AgentChatCommandName::Interrupt);
    let (live, log, read_after_interrupt) = (running.clone(), Rc::downgrade(&api), waiting.clone());
    api.on_fn(DaemonMethod::Get, &agent_chat_routes::thread("s1"), move |_| {
        let sent = |call: &Call| call.path == interrupt;
        if log.upgrade().is_some_and(|api| api.calls.borrow().iter().any(sent)) {
            read_after_interrupt.resolve(());
        }
        let (status, active, last) = if live.get() {
            ("running", json!("t3"), json!({ "turnId": "t3", "state": "running" }))
        } else {
            ("ready", Value::Null, json!({ "turnId": "t3", "state": "interrupted", "tokenUsage": { "inputTokens": 200, "outputTokens": 7 } }))
        };
        Ok(snapshot(json!({
            "head": head(status, active),
            "turns": [{ "turnId": "t1", "state": "completed", "tokenUsage": { "inputTokens": 1000, "outputTokens": 40 } }, last],
            "items": [],
            "pending": { "approvals": [], "userInputs": [] }
        })))
    });
    let live = running.clone();
    api.on_fn(DaemonMethod::Get, "/api/sessions", move |_| {
        let mut summary = summary();
        summary["chatSessionStatus"] = if live.get() { "running" } else { "ready" }.into();
        Ok(ok(json!([summary])))
    });
    let sessions = port(&api);
    let ended = Rc::new(Cell::new(false));
    let (port, done) = (sessions.clone(), ended.clone());
    let interrupting = rt::spawn(async move {
        port.interrupt("s1").await;
        done.set(true);
    });
    // The interrupt was sent and the session read: the turn has not ended yet.
    waiting.promise().await;
    flush_async().await;
    assert!(!ended.get(), "still running: interrupt() waits");
    // The turn ends; the session's event wakes the wait.
    running.set(false);
    api.emit(&EventMessage { channel: "sessions".into(), payload: json!({ "id": "s1" }), ..Default::default() });
    interrupting.await;
    assert_eq!(sessions.usage("s1").await.unwrap(), KnowledgeTokenCount { r#in: 1200, out: 47 }, "the interrupted turn's usage counts");
}

/// The chat mid-turn, showing `items`.
fn parked_api(items: Value) -> Rc<FakeDaemonApi> {
    let api = fake_api(None);
    let mut summary = summary();
    summary["chatSessionStatus"] = "running".into();
    api.on(DaemonMethod::Get, "/api/sessions", ok(json!([summary])));
    let thread = json!({
        "head": head("running", json!("t1")),
        "turns": [{ "turnId": "t1", "state": "running" }],
        "items": items,
        "pending": { "approvals": [], "userInputs": [] }
    });
    api.on(DaemonMethod::Get, &agent_chat_routes::thread("s1"), snapshot(thread));
    api
}
fn unavailable() -> DaemonResponse {
    DaemonResponse { status: 503, body: json!({ "code": "HOST_UNAVAILABLE", "message": "The agent host is not running." }) }
}

/// sees the usage limit a chat hit while no daemon watched it
#[rt::test]
async fn sees_the_limit_hit_while_no_daemon_watched() {
    let limit = json!({
        "kind": "activity", "id": "i1", "turnId": "t1", "activityKind": "runtime.warning", "tone": "error", "summary": "You've hit your limit",
        "payload": { "message": "You've hit your limit", "reason": "usage_limit", "resetsAt": "2026-10-23T15:00:00.000Z" },
        "createdAt": "2026-10-23T09:00:00.000Z"
    });
    let outcome = port(&parked_api(json!([limit]))).watch("s1", AbortController::new().signal()).await.unwrap();
    let expected = WorkerLimit {
        reason: AccountCooldownReason::UsageLimit,
        resets_at: Some("2026-10-23T15:00:00.000Z".into()),
        message: "You've hit your limit".into(),
    };
    assert_eq!(outcome, WorkerOutcome::Limit(expected));
}

/// isRunning() never takes a failed read for an ended chat
#[rt::test]
async fn is_running_never_takes_a_failed_read_for_an_ended_chat() {
    let api = parked_api(json!([]));
    api.on(DaemonMethod::Get, &agent_chat_routes::thread("s1"), unavailable());
    assert!(port(&api).is_running("s1").await.unwrap());
    assert!(!port(&api).is_running("gone").await.unwrap());
    api.on(DaemonMethod::Get, "/api/sessions", unavailable());
    assert!(port(&api).is_running("s1").await.is_err());
}

/// counts every input token of the chat's turns once (cached and cache writes are inside inputTokens) and closes the tab
#[rt::test]
async fn counts_every_input_token_once_and_closes_the_tab() {
    let api = fake_api(None);
    let sessions = port(&api);
    assert_eq!(sessions.usage("s1").await.unwrap(), KnowledgeTokenCount { r#in: 1050, out: 40 });
    sessions.stop("s1").await;
    let requests = api.calls.take();
    assert!(requests.iter().any(|r| r.method == DaemonMethod::Delete && r.path == "/api/sessions/s1"));
}
