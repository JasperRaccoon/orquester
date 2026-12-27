//! Port of apps/daemon/src/knowledge/linking/daemon-workers.ts
//!
//! Knowledge Graph linking: worker chats through the daemon's own API (`DaemonApi`), exactly the way the workflow Agent block starts its unattended
//! chats (`workflows/agent/create.rs`, `executor.rs`): `POST /api/sessions` with
//!
//! - `kind: "agent-chat"`, `refId: "claude"`, an EXPLICIT `accountId` (the selection's), the indexing model, `runtimeMode: "full-access"`,
//!   `unattended: true`;
//! - `owner: {kind: "knowledge-indexer", runId}`: the session is the plugin's (never pushed, never a recent project, its usage-limit recovery left to
//!   this pool, hidden from the sidebar because its project is no project);
//! - `projectPath` = `cwd` = the plugin's empty workers dir (no project files, no CLAUDE.md);
//! - `profileId` = the managed "Knowledge indexer" profile (no items, no built-in tools).
//!
//! Then one turn (`KNOWLEDGE_WORKER_PROMPT`); the chat works through the worker tools inside it. Accounts come from the Agent block's selection and
//! failover (`select.rs`, `failover.rs`) over the settings' account policy (`KnowledgeSettings::account_policy`: strategy, allow-list or fixed order,
//! System login, usage caps, unknown usage; a legacy `accountId` read as its policy), with the workflows' shared cooldowns. The watch is the Agent
//! block's unattended watcher (`watch.rs`); an open question or approval (none is expected) is answered the way a workflow answers it.
use super::indexer_profile::KNOWLEDGE_WORKER_PROMPT;
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    AccountSkip, AccountSkipReason, CreateAgentChatSessionFields, CreateSessionRequest, KnowledgeSessionOwner, KnowledgeSettings, KnowledgeTokenCount,
    RegistryKind, SessionOwner, SessionSummary,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AccountFailureReason, AgentChatCommandName, ModelSelection, ProviderOptionSelection, ProviderOptionSelectionValue, RuntimeMode, ThreadSessionStatus,
    TurnState,
};
use orq_chat_client_1::chat_client::{DaemonApi, SendCommandOptions, ToolError, read_thread, send_command};
use orq_config_3::config_pkg::{AccountCooldownReason, AgentChainEntry, AgentModelOption, AgentModelOptionValue, AgentWatchLoopsPolicy};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonMethod, DaemonRequestOptions};
use orq_knowledge_linking_1::knowledge::linking::inbox::KnowledgeLinkingLogger;
use orq_knowledge_linking_1::knowledge::linking::workers::{
    WorkerCandidate, WorkerLimit, WorkerOutcome, WorkerPause, WorkerPauseReason, WorkerPick, WorkerSessionPort, WorkerStartError,
};
use orq_mcp_7::workflows::agent::create::{AgentCatalog, create_session, profile_refusal_message};
use orq_workflows_1::workflows::contracts::{AccountsReader, Clock, CooldownStore, UsageReader};
use orq_workflows_agent_1::workflows::agent::failover::{
    AccountFailure, AgentCandidate, CandidateCheck, CandidateScope, FailoverDeps, FailoverMemory, PickResult, candidate_key, cool_down, pick_candidate,
};
use orq_workflows_agent_2::workflows::agent::classify::{AgentBaseline, take_baseline};
use orq_workflows_agent_2::workflows::agent::watch::{
    WaitForIdleInput, WatchInput, WatchOutcome, autonomous_answers, autonomous_decision, observe, wait_for_idle, watch_agent,
};
use rt::abort::{AbortController, AbortSignal};
use rt::date::Date;
use rt::uri::encode_uri_component;
use rt::{Error, LocalBoxFuture, Result, json, str16};
use serde_json::{Map, json};
use std::cell::RefCell;
use std::rc::Rc;

/// The indexing model when the settings name none (a Sonnet-class model).
const DEFAULT_KNOWLEDGE_MODEL: &str = "sonnet";
/// A worker's turn never runs this long; past it the chat is treated as failed.
const WATCH_DEADLINE_MS: f64 = 24.0 * 60.0 * 60_000.0;
/// How long an interrupted turn may take to end (the session's events end the wait sooner).
const INTERRUPT_WAIT_MS: f64 = 60_000.0;

/// The candidate this port picks: a [`WorkerCandidate`] whose `agent` is set.
pub type DaemonWorkerCandidate = WorkerCandidate;

/// Dependencies of [`create_daemon_worker_sessions`].
#[derive(Clone)]
pub struct DaemonWorkerSessionsDeps {
    /// The always-on unix-socket app's client (`create_internal_daemon_api`).
    pub api: Rc<dyn DaemonApi>,
    pub accounts: Rc<dyn AccountsReader>,
    pub usage: Rc<dyn UsageReader>,
    /// The workflows' shared cooldown store: a limit hit here cools the account for them too.
    pub cooldowns: Rc<dyn CooldownStore>,
    pub clock: Rc<dyn Clock>,
    /// Read again for every pick.
    pub settings: Rc<dyn Fn() -> KnowledgeSettings>,
    /// `knowledge_workers_dir(appdir)`, created by the caller.
    pub work_dir: String,
    /// Ensures the managed "Knowledge indexer" profile; answers its id.
    pub ensure_profile: Rc<dyn Fn() -> LocalBoxFuture<'static, Result<String>>>,
    pub logger: Option<Rc<dyn KnowledgeLinkingLogger>>,
}

struct DaemonWorkerSessions {
    deps: DaemonWorkerSessionsDeps,
    failover: FailoverDeps,
    /// Each chat's state before its turn was sent, by session id.
    baselines: RefCell<IndexMap<String, AgentBaseline>>,
}

/// The pool's port onto real chats of this daemon.
pub fn create_daemon_worker_sessions(deps: DaemonWorkerSessionsDeps) -> Rc<dyn WorkerSessionPort> {
    let failover = FailoverDeps {
        usage: deps.usage.clone(),
        accounts: deps.accounts.clone(),
        cooldowns: deps.cooldowns.clone(),
        clock: deps.clock.clone(),
    };
    Rc::new(DaemonWorkerSessions { deps, failover, baselines: RefCell::default() })
}

impl DaemonWorkerSessions {
    async fn read_baseline(&self, session_id: &str, summary: Option<&SessionSummary>) -> AgentBaseline {
        let obs = observe(self.deps.api.as_ref(), session_id, None).await;
        let summary = summary.or_else(|| obs.as_ref()?.summary.as_ref());
        take_baseline(summary, obs.as_ref().and_then(|obs| obs.snapshot.as_ref()), self.deps.clock.now())
    }

    fn create_body(&self, agent: &AgentCandidate, run_id: &str, profile_id: &str) -> CreateSessionRequest {
        let option = |option: &AgentModelOption| ProviderOptionSelection {
            id: option.id.clone(),
            value: match &option.value {
                AgentModelOptionValue::Boolean(value) => ProviderOptionSelectionValue::Boolean(*value),
                AgentModelOptionValue::String(value) => ProviderOptionSelectionValue::String(value.clone()),
                AgentModelOptionValue::Other(value) => ProviderOptionSelectionValue::String(json::string(value)),
            },
            origin: rt::Origin::new(),
        };
        CreateSessionRequest {
            kind: RegistryKind::AgentChat,
            ref_id: agent.agent.clone(),
            project_path: Some(self.deps.work_dir.clone()),
            cwd: Some(self.deps.work_dir.clone()),
            title: Some(format!("Knowledge indexer · {run_id}")),
            account_id: Some(agent.account_id.clone()),
            profile_id: Some(profile_id.to_owned()),
            chat: Some(CreateAgentChatSessionFields {
                account_id: Some(agent.account_id.clone()),
                model_selection: Some(ModelSelection {
                    instance_id: None,
                    model: agent.model.clone(),
                    options: Some(agent.options.iter().map(option).collect()),
                    origin: rt::Origin::new(),
                }),
                runtime_mode: Some(RuntimeMode::FullAccess),
                unattended: Some(true),
                ..Default::default()
            }),
            owner: Some(SessionOwner::KnowledgeIndexer(KnowledgeSessionOwner { run_id: run_id.to_owned() })),
            ..Default::default()
        }
    }
}

/// The selection chain for the current settings: one Claude entry with the settings' account policy as it is (a legacy `account_id` was already mapped
/// to its policy when the settings were read).
fn knowledge_worker_chain(settings: &KnowledgeSettings) -> Vec<AgentChainEntry> {
    let model = json::non_empty(settings.model.as_deref().map(str16::trim)).unwrap_or(DEFAULT_KNOWLEDGE_MODEL).to_owned();
    vec![AgentChainEntry { agent: "claude".into(), model, options: Some(vec![]), accounts: settings.account_policy.clone(), extra: Map::new() }]
}

fn chosen(agent: AgentCandidate) -> WorkerPick {
    WorkerPick::Chosen(WorkerCandidate {
        account_id: agent.account_id.clone(),
        account_label: agent.account_label.clone().filter(|label| !label.is_empty()),
        model: agent.model.clone(),
        agent: Some(agent),
    })
}

async fn close_session(api: &dyn DaemonApi, session_id: &str) {
    // A tab that is already gone, or a host that is down: nothing left to close.
    let path = format!("/api/sessions/{}", encode_uri_component(session_id));
    let _ = api.request(DaemonMethod::Delete, &path, DaemonRequestOptions::default()).await;
}

#[async_trait(?Send)]
impl WorkerSessionPort for DaemonWorkerSessions {
    async fn pick(&self, memory: &RefCell<FailoverMemory>, busy: &IndexMap<String, i64>) -> Result<WorkerPick> {
        let chain = knowledge_worker_chain(&(self.deps.settings)());
        let catalog = AgentCatalog::new(self.deps.api.clone());
        // The chats spread over the accounts: an eligible account with the fewest of this pool's chats first, the policy's order among equals.
        // Usage readings lag minutes behind, so the policy alone puts every chat of a burst on the same account. Each level is tried on a copy of the
        // memory (passing over a busier account is no failure); the last try is the plain selection.
        let mut levels: Vec<i64> = std::iter::once(0).chain(busy.values().copied()).collect();
        levels.sort_unstable();
        levels.dedup();
        levels.pop();
        for level in levels {
            let copy = RefCell::new(memory.borrow().clone());
            let spread = pick_candidate(&self.failover, &chain, &copy, 0, async |candidate| {
                if busy.get(&candidate.account_id).copied().unwrap_or(0) > level {
                    return Ok(CandidateCheck::Refused {
                        scope: CandidateScope::Account,
                        skip: AccountSkip {
                            agent: candidate.agent,
                            account_id: candidate.account_id,
                            label: None,
                            why: AccountSkipReason::Unavailable,
                            detail: "busier than another account".into(),
                            origin: rt::Origin::new(),
                        },
                    });
                }
                catalog.check(candidate).await
            });
            if let PickResult::Chosen { candidate, .. } = spread.await? {
                return Ok(chosen(candidate));
            }
        }
        Ok(match pick_candidate(&self.failover, &chain, memory, 0, async |candidate| catalog.check(candidate).await).await? {
            PickResult::None { decision } => {
                let resumes_at = decision.earliest_reset_at;
                let limited = resumes_at.as_deref().is_some_and(|at| !at.is_empty());
                let reason = if limited { WorkerPauseReason::UsageLimit } else { WorkerPauseReason::NoAccount };
                WorkerPick::None(WorkerPause { reason, resumes_at, message: decision.reason })
            }
            PickResult::Chosen { candidate, .. } => chosen(candidate),
        })
    }
    async fn start(&self, candidate: &WorkerCandidate, run_id: &str, memory: &RefCell<FailoverMemory>) -> Result<String> {
        let api = self.deps.api.as_ref();
        let profile_id = match (self.deps.ensure_profile)().await {
            Ok(id) => id,
            Err(error) => {
                let message = format!("The Knowledge indexer profile could not be prepared: {}", error.message());
                return Err(WorkerStartError::new(message, true).into());
            }
        };
        let Some(agent) = &candidate.agent else {
            return Err(Error::new("The worker candidate names no agent."));
        };
        let summary = match create_session(api, &self.create_body(agent, run_id, &profile_id)).await {
            Ok(summary) => summary,
            Err(error) => {
                let Some(refusal) = error.downcast_ref::<ToolError>() else { return Err(error) };
                if let Some(refused) = profile_refusal_message(&refusal.code, &refusal.message, Some(&profile_id)) {
                    return Err(WorkerStartError::new(refused, true).into());
                }
                if refusal.code != "HOST_UNAVAILABLE" {
                    // The daemon refused this launch (a gate, a missing account): pass the account over.
                    let key = candidate_key(agent);
                    let mut memory = memory.borrow_mut();
                    if !memory.unusable.contains(&key) {
                        memory.unusable.push(key);
                    }
                }
                return Err(WorkerStartError::new(format!("The worker chat could not be created: {}", refusal.message), false).into());
            }
        };
        let baseline = self.read_baseline(&summary.id, Some(&summary)).await;
        let turn = json!({ "input": KNOWLEDGE_WORKER_PROMPT, "interactionMode": "default" });
        if let Err(error) = send_command(api, &summary.id, AgentChatCommandName::Turn, turn, SendCommandOptions::default()).await {
            close_session(api, &summary.id).await;
            return Err(WorkerStartError::new(format!("The worker chat could not be started: {}", error.message()), false).into());
        }
        self.baselines.borrow_mut().insert(summary.id.clone(), baseline);
        Ok(summary.id)
    }
    async fn watch(&self, session_id: &str, signal: AbortSignal) -> Result<WorkerOutcome> {
        let api = self.deps.api.as_ref();
        let known = self.baselines.borrow().get(session_id).cloned();
        let baseline = match known {
            Some(baseline) => baseline,
            None => self.read_baseline(session_id, None).await,
        };
        self.baselines.borrow_mut().insert(session_id.to_owned(), baseline.clone());
        let mut input = WatchInput {
            api: self.deps.api.clone(),
            session_id: session_id.to_owned(),
            baseline,
            clock: self.deps.clock.clone(),
            signal,
            deadline_at: Date::new(self.deps.clock.now().get_time() + WATCH_DEADLINE_MS),
            when_only_watch_loops_remain: AgentWatchLoopsPolicy::Finish,
            handled: IndexSet::new(),
            on_activity: None,
            logger: None,
        };
        loop {
            let (command, request_id, body) = match watch_agent(input.clone()).await {
                WatchOutcome::Done | WatchOutcome::Plan { .. } => return Ok(WorkerOutcome::Done),
                WatchOutcome::Failure { failure } => {
                    return Ok(WorkerOutcome::Limit(WorkerLimit {
                        reason: match failure.reason {
                            AccountFailureReason::UsageLimit => AccountCooldownReason::UsageLimit,
                            AccountFailureReason::Auth => AccountCooldownReason::Auth,
                        },
                        resets_at: failure.resets_at.filter(|at| !at.is_empty()),
                        message: failure.message,
                    }));
                }
                WatchOutcome::Question { request } => {
                    let body = json!({ "requestId": request.request_id, "answers": autonomous_answers(&request) });
                    (AgentChatCommandName::Answer, request.request_id, body)
                }
                WatchOutcome::Approval { request } => {
                    let body = json!({ "requestId": request.request_id, "decision": autonomous_decision(&request) });
                    (AgentChatCommandName::Approval, request.request_id, body)
                }
                WatchOutcome::Failed { message } => return Ok(WorkerOutcome::Failed { message }),
                WatchOutcome::Closed => return Ok(WorkerOutcome::Closed),
                WatchOutcome::Timeout => return Ok(WorkerOutcome::Failed { message: "The worker chat ran longer than a day.".into() }),
                WatchOutcome::Cancelled => return Ok(WorkerOutcome::Cancelled),
            };
            input.handled.insert(request_id);
            let _ = send_command(api, session_id, command, body, SendCommandOptions::default()).await;
        }
    }
    async fn cool_down(&self, candidate: &WorkerCandidate, memory: &RefCell<FailoverMemory>, outcome: &WorkerLimit) -> Result<()> {
        let Some(agent) = &candidate.agent else {
            return Err(Error::new("The worker candidate names no agent."));
        };
        let failure = AccountFailure {
            reason: outcome.reason,
            resets_at: outcome.resets_at.clone().filter(|at| !at.is_empty()),
            message: Some(outcome.message.clone()),
        };
        cool_down(&self.failover, memory, agent, failure).await.map(drop)
    }
    async fn usage(&self, session_id: &str) -> Result<KnowledgeTokenCount> {
        let snapshot = read_thread(self.deps.api.as_ref(), session_id).await?;
        let mut tokens = KnowledgeTokenCount::default();
        for usage in snapshot.turns.iter().filter_map(|turn| turn.token_usage.as_ref()) {
            // `input_tokens` already holds the cache reads and writes (the adapters' convention, see `mcp/usage_view.rs`); a partial record
            // without it counts what it does report.
            let cached = || usage.cached_input_tokens.unwrap_or(0) + usage.cache_creation_tokens.unwrap_or(0);
            tokens.r#in += usage.input_tokens.unwrap_or_else(cached);
            tokens.out += usage.output_tokens.unwrap_or(0);
        }
        Ok(tokens)
    }
    async fn interrupt(&self, session_id: &str) {
        let api = self.deps.api.as_ref();
        if send_command(api, session_id, AgentChatCommandName::Interrupt, json!({}), SendCommandOptions::without_delay()).await.is_err() {
            // No turn to interrupt, or the chat is gone: nothing to wait for.
            return;
        }
        // The turn reports its usage when it ends: wait for that on the session's events (the watcher's bus subscription and clock timers;
        // bounded), never a fixed sleep.
        wait_for_idle(WaitForIdleInput {
            api: self.deps.api.clone(),
            session_id: session_id.to_owned(),
            clock: self.deps.clock.clone(),
            signal: AbortController::new().signal(),
            until: Date::new(self.deps.clock.now().get_time() + INTERRUPT_WAIT_MS),
            logger: None,
        })
        .await;
    }
    async fn stop(&self, session_id: &str, interrupt: bool) {
        self.baselines.borrow_mut().shift_remove(session_id);
        let api = self.deps.api.as_ref();
        if interrupt {
            let _ = send_command(api, session_id, AgentChatCommandName::Interrupt, json!({}), SendCommandOptions::without_delay()).await;
        }
        close_session(api, session_id).await;
    }
    async fn is_running(&self, session_id: &str) -> Result<bool> {
        let Some(summary) = observe(self.deps.api.as_ref(), session_id, None).await.and_then(|obs| obs.summary) else { return Ok(false) };
        let turn = summary.latest_turn.as_ref().and_then(Option::as_ref).map(|turn| turn.state);
        Ok(matches!(turn, Some(TurnState::Running | TurnState::Pending))
            || matches!(summary.chat_session_status, Some(ThreadSessionStatus::Running | ThreadSessionStatus::Starting)))
    }
}

#[cfg(test)]
#[path = "daemon_workers_test.rs"]
mod daemon_workers_test;
