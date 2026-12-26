//! Port of apps/daemon/src/agent-chat/service.ts
//!
//! The daemon-side agent-chat service: one object `start_daemon` creates, wires and stops.
//!
//! It owns the supervisor (§3.1), the host client, the chat tab records (§5.2), the coarse summary subscription (§6.4) and the route
//! dependencies of §6.2/§6.3. `index.ts` keeps only the boot order and the `/api/sessions` lifecycle glue.
//!
//! Split by concern: `create` (the create body and a plain chat), `forks` (forks and the reconcile of tabs the host has not answered for),
//! `switches` (account and profile switches, a profile thread's launch), `launch` (what a launch is composed of: account, profile, box, home),
//! `host_calls` (the supervisor's control calls, provider nudges, leases, deletes), `pages` (attachments and agent pages) and `lineage`.
use async_trait::async_trait;
use fastify::{Payload, Reply};
use indexmap::{IndexMap, IndexSet};
use orq_adapters_2::agent_host::adapters::is_agent_adapter_id;
use orq_agent_chat_1::agent_chat::html_render_publish::{LocalImageReader, PublishHtmlRenderInput};
use orq_agent_chat_2::agent_chat::host_client::{HostClient, RoutingHostClient};
use orq_agent_chat_2::agent_chat::host_directory::HostDirectory;
use orq_agent_chat_2::agent_chat::supervisor::{
    AgentHostEnvInput, AgentHostState, AgentHostSupervisor, SupervisorAdapters, SupervisorInitOptions, SupervisorOptions, SupervisorTmux,
    build_agent_host_env,
};
use orq_agent_chat_3::agent_chat::busy_switch::{BusySwitchAccountInput, ChatBusySwitch, SwitchState, busy_switch_command_refusal};
use orq_agent_chat_3::agent_chat::chat_sessions::{ChatSessionManager, ChatSessionManagerOptions};
use orq_agent_chat_3::agent_chat::proxy_routes::{AgentChatRouteDeps, ProfileCatalog, RestartHostResult, SwitchProfileInput};
use orq_agent_chat_3::agent_chat::visual_urls::{VisualUrlSigner, create_visual_url_signer};
use orq_agent_chat_4::agent_chat::summary::{
    AgentChatSummaryOptions, AgentChatSummaryService, SummaryBroadcaster, SummaryPush, SummarySecretRequests, ThreadUsageReading,
};
use orq_agent_host_support_1::agent_host::host_protocol::{
    AGENT_HOST_HEALTH_INTERVAL_MS, AgentHostCapability, AppendThreadNoticeRequest, HostThreadServerPool, ThreadLaunchProfileResponse,
    agent_host_auth_value,
};
use orq_agent_host_support_1::agent_host::support::code_stamp::read_code_stamp;
use orq_api_5::api_pkg::{
    AgentAccountsResponse, BoxPathMap, CreateSessionRequest, ForkSessionResponse, RegistryEntry, RegistryInstallState, SessionOwner,
    SessionProfileAgentId, SessionSummary,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AccountCommandBody, AgentAdapterId, AgentHostRestartBlocker, AgentHostStatusResponse, AgentProvidersChangedPayload, CommandReceiptResponse,
    CreateAgentChatLineage, CreateAgentChatResume, HtmlRenderReference, IdleCompactionCandidate, ModelSelection, RuntimeMode, ThreadLineage,
    ThreadLineageRelation, ThreadUsageLimitNotice,
};
use orq_boxes_1::boxes::contracts::{BoxRegistry, BoxToolingProvisioner, ProjectLocation, SessionToolingContribution};
use orq_config_3::config_pkg::{RuntimePlatform, SessionRecord, SessionRecordKind, agent_host_socket_path, agent_host_token_path};
use orq_contracts_1::mcp::daemon_api_contract::{HtmlPreviewRequest, UploadAttachmentResponse};
use orq_html_preview_1::html_preview::{HtmlPageRenderer, HtmlPreview};
use orq_root_6::sessions::{SessionExtraEnvContext, SessionIndexContributor};
use orq_session_profiles_3::session_profiles::launch::{PreparedDirLeases, ResolveProfileLaunch};
use rt::console::Logger;
use rt::events::Subscription;
use rt::json::Value;
use rt::stream::Readable;
use rt::time::Timer;
use rt::{Env, LocalBoxFuture, Promise, Result};
use serde::{Deserialize, Serialize};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

mod create;
mod forks;
mod host_calls;
mod launch;
mod lineage;
mod pages;
mod switches;

pub use lineage::{CreatedChildLink, counts_toward_delegation_depth, created_child_lineage, lineage_delegation_depth, lineage_inherits_workflow_ownership};
pub use orq_agent_chat_3::agent_chat::chat_sessions::ChatSessionError;

/// One launch-env contribution, mirroring `index.ts`'s `LaunchEnv`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChatLaunchEnv {
    pub env: Env,
    /// Empty where TS omits it.
    pub unset: Vec<String>,
    pub account_id: Option<String>,
    /// The keyed provider server a chat thread runs on (OpenCode), sent to the host as `CreateHostThreadRequest::server_pool` on create and
    /// fork. Chat only: a terminal launch has no shared server. `None`: the global server.
    pub server_pool: Option<HostThreadServerPool>,
}

/// `(entry, ctx)` → the launch env a terminal launch of the entry would get.
pub type ResolveChatLaunchEnv = Rc<dyn Fn(RegistryEntry, SessionExtraEnvContext) -> LocalBoxFuture<'static, Result<Option<ChatLaunchEnv>>>>;

/// [`AgentChatService::new`]'s argument.
#[derive(Clone)]
pub struct AgentChatServiceOptions {
    /// `<appdir>`.
    pub base_dir: String,
    /// The clock a fork reconcile's backoff reads (tests); `rt::time::now_ms` by default.
    pub now: Option<Rc<dyn Fn() -> i64>>,
    /// The daemon's own unix socket, handed to the host for session-tool calls (design 2026-10-14 §1.1).
    pub daemon_socket_path: Option<String>,
    pub daemon_dir: String,
    pub platform: RuntimePlatform,
    /// cwd for the host process (the repo root the daemon runs from).
    pub cwd: String,
    /// The wider session PATH, so the host resolves user-installed CLIs.
    pub session_path: String,
    /// The daemon's own env, read ONLY for the four vars §8 names.
    pub env: Env,
    pub tmux: Option<Rc<dyn SupervisorTmux>>,
    pub broadcaster: Rc<dyn SummaryBroadcaster>,
    pub push: Rc<dyn SummaryPush>,
    /// Resolve the registry entry a chat tab launches from, by its `ref_id`.
    pub registry_entry: Rc<dyn Fn(&str) -> Option<RegistryEntry>>,
    /// The SAME launch env a terminal launch of this entry would get today: account home, timeouts (§3.1 "Launch environment"). `index.ts`
    /// passes its own `resolve_extra_env` body so the two can never drift.
    pub resolve_launch_env: ResolveChatLaunchEnv,
    /// The system Claude config file, when no `CLAUDE_CONFIG_DIR` is in play.
    pub system_claude_config_file: Rc<dyn Fn() -> String>,
    /// Confine a client-supplied project path to the workspaces sandbox and realpath it, or answer `None`. The ONLY path a chat launch is
    /// allowed to grant Claude project trust for.
    pub resolve_trusted_project_dir: Rc<dyn Fn(String) -> LocalBoxFuture<'static, Result<Option<String>>>>,
    /// boxes: the image reader of a project that lives in a box (its page's local images are read there, spec §8.9); `None` for a host project.
    /// Absent: every project is a host project.
    pub local_images: Option<Rc<dyn Fn(&str) -> Result<Option<Rc<dyn LocalImageReader>>>>>,
    /// Stream a host-resolved attachment to the client. `index.ts` owns it because the `Content-Disposition` / streaming conventions live there
    /// with the other download routes.
    pub send_attachment: Rc<dyn Fn(Reply, String) -> LocalBoxFuture<'static, Result<Payload>>>,
    /// Headless Chromium for agent pages (design 2026-10-14 §2.1, §2.2): `html_preview` screenshots and the heights `html_render` publishes
    /// with. Absent: previews are unavailable and pages publish without heights.
    pub html_preview: Option<Rc<dyn HtmlPageRenderer>>,
    /// Managed accounts + family defaults, for the §7.7 auth overlay (see `provider_auth_overlay.rs`).
    pub list_managed_accounts: Option<Rc<dyn Fn() -> AgentAccountsResponse>>,
    /// Agent Profiles (spec 2026-10-18): how a chat launch gets its profile. `index.ts` wires the preparation lifecycle through
    /// [`AgentChatService::set_session_profiles`] once it exists. Absent: every launch, fork or switch that names a profile is refused.
    pub session_profiles: Option<ChatSessionProfiles>,
    /// boxes: box projects and their tooling (also settable later, [`AgentChatService::set_boxes`]).
    pub boxes: Option<ChatBoxes>,
    /// `git status --short` of a project, capped: the workflow handoff's own reader (`workflows/projects.rs` `git_status_short`). A
    /// continuation in another agent hands it over with the transcript. Absent, or failing: the handoff goes without it.
    pub git_status_short: Option<Rc<dyn Fn(String) -> LocalBoxFuture<'static, Result<String>>>>,
    /// `log`, `warn` and `error` are used; silent when `None`.
    pub logger: Option<Rc<dyn Logger>>,
}

/// boxes (spec 2026-10-19 §8.5): what a chat launch needs to know about box projects.
#[derive(Clone)]
pub struct ChatBoxes {
    /// `BoxRegistry::locate` (TS `registry.locate`): the box a project path lives in.
    pub locate: Rc<dyn Fn(&str) -> ProjectLocation>,
    /// `BoxToolingProvisioner::contribution` (TS `tooling?.contribution`), by box id: the per-session env the box's tooling plugins contribute
    /// (spec §10); absent: none.
    pub tooling: Option<Rc<dyn Fn(&str) -> SessionToolingContribution>>,
}
impl ChatBoxes {
    /// Over the box service's own registry and provisioner.
    pub fn new(registry: Rc<dyn BoxRegistry>, tooling: Option<Rc<dyn BoxToolingProvisioner>>) -> Self {
        Self {
            locate: Rc::new(move |path| registry.locate(path)),
            tooling: tooling.map(|tooling| -> Rc<dyn Fn(&str) -> SessionToolingContribution> { Rc::new(move |box_id| tooling.contribution(box_id)) }),
        }
    }
}

/// `profile_id` → a deleted profile's name, when known.
pub type ChatProfileName = Rc<dyn Fn(String) -> LocalBoxFuture<'static, Result<Option<String>>>>;
/// `(profile_id, agent)` → the profile's own composer items.
pub type ChatProfileCatalog = Rc<dyn Fn(String, SessionProfileAgentId) -> LocalBoxFuture<'static, Result<ProfileCatalog>>>;

/// The Agent Profiles a chat launch draws on (`session_profiles/launch.rs`).
#[derive(Clone)]
pub struct ChatSessionProfiles {
    /// `ensure_ready` → manifest → the agent's contribution. Fails with a `SessionProfileError`.
    pub resolve: ResolveProfileLaunch,
    /// A deleted profile's name (durable, read at the fallback), for the fallback notice. An error reads as no name.
    pub profile_name: Option<ChatProfileName>,
    /// The composer's catalog for a profile chat whose live session has not reported its own: the profile's own items for the agent
    /// (`SessionProfileService::composer_catalog`). May fail.
    pub catalog: Option<ChatProfileCatalog>,
}

/// `POST /api/sessions` with `kind: "agent-chat"`.
///
/// The §6.1 extras ride the nested `chat` block the client sends; the flattened spelling is still accepted so a socket/curl caller (and an older
/// bundle) is not a 400. The nested one wins. `accountId` and `profileId` are `session`'s own fields.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CreateAgentChatRequest {
    #[serde(flatten)]
    pub session: CreateSessionRequest,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unattended: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_selection: Option<ModelSelection>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime_mode: Option<RuntimeMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume: Option<CreateAgentChatResume>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lineage: Option<CreateAgentChatLineage>,
    /// Set by [`Self::from_body`]: what `create_session` validates, as the body carried it. Wins over the typed fields.
    #[serde(skip)]
    pub body: Option<CreateBodyFields>,
}

/// The fields of a create that `create_session` validates itself, each as sent (`None`: absent), the nested `chat` spelling first.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CreateBodyFields {
    pub owner: Option<Value>,
    /// `req.profileId ?? chat.profileId`.
    pub profile_id: Option<Value>,
    pub unattended: Option<Value>,
    pub model_selection: Option<Value>,
    pub runtime_mode: Option<Value>,
    pub resume: Option<Value>,
    pub lineage: Option<Value>,
}
/// A request whose extras, if any, all ride the nested `chat` block.
impl From<CreateSessionRequest> for CreateAgentChatRequest {
    fn from(session: CreateSessionRequest) -> Self {
        Self { session, ..Self::default() }
    }
}

/// [`AgentChatService::session_tool_thread`]'s answer: what a session-tool call's context says about its thread.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionToolThread {
    pub project_path: String,
    pub cwd: String,
    /// A Windows project box's path map; absent for a host project or a POSIX box.
    pub box_paths: Option<BoxPathMap>,
    /// The project box the thread's CLI runs in.
    pub project_box_id: Option<String>,
    pub agent_id: AgentAdapterId,
    /// `SessionOwner`'s kind.
    pub owner_kind: Option<String>,
}

/// [`AgentChatService::upload_attachment`]'s query: `GET`-style parameters of the upload route.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadAttachmentQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub r#type: Option<String>,
}

/// A fork key this daemon has seen: its fork point and tab.
#[derive(Clone, Debug)]
struct ForkRecord {
    fingerprint: String,
    child_id: String,
    closed: bool,
}

/// A fork tab the host keeps refusing to confirm: how often, and when to ask next.
#[derive(Clone, Copy, Debug)]
struct ForkRefusal {
    count: i64,
    retry_at: i64,
}

/// A profile switch, in flight or answered.
#[derive(Clone)]
struct ProfileSwitch {
    profile_id: Option<String>,
    answer: Promise<Result<CommandReceiptResponse>>,
}

/// The service. Shared as `Rc<AgentChatService>`; no callback is called while it holds a borrow.
pub struct AgentChatService {
    /// The chat tab records (§5.2).
    pub chat: Rc<ChatSessionManager>,
    opts: AgentChatServiceOptions,
    /// "The agent host" for every thread and global route: routed per request to the host that serves it (spec 2026-11-01 P2.4 R24), so no caller
    /// knows an update runs several.
    client: Rc<dyn HostClient>,
    /// Every live host and who owns which thread: the supervisor (P2.4 R24/R25). Its health probe, `/stop`, retire and adopt calls address one
    /// generation through `supervisor.client_for`.
    host_directory: Rc<dyn HostDirectory>,
    supervisor: Rc<AgentHostSupervisor>,
    summary: Rc<AgentChatSummaryService>,
    health_timer: RefCell<Option<Timer>>,
    /// Signs the URLs agent pages are framed from (spec 2026-10-14 §2.2). Its key is this process's own, never persisted: a restart retires them
    /// all.
    visual_urls: Rc<dyn VisualUrlSigner>,
    usage_limits_listener: RefCell<Option<UsageLimitsListener>>,
    usage_limit_notice_listener: RefCell<Option<UsageLimitNoticeListener>>,
    idle_compaction_listener: RefCell<Option<IdleCompactionListener>>,
    busy_switch: RefCell<Option<Rc<ChatBusySwitch>>>,
    /// Persisting is the PTY manager's job; `index.ts` injects the callback.
    persist: RefCell<Option<Rc<dyn Fn()>>>,
    /// Set by [`Self::stop`]: a health tick or status change after it reconciles nothing.
    stopped: Cell<bool>,
    session_profiles: RefCell<Option<ChatSessionProfiles>>,
    boxes: RefCell<Option<ChatBoxes>>,
    /// The version each chat-capable registry entry was last seen at.
    registry_versions: RefCell<IndexMap<String, String>>,
    /// The install state each chat-capable entry was last seen in.
    registry_install_states: RefCell<IndexMap<String, RegistryInstallState>>,
    /// When each adapter was last nudged.
    provider_refresh_at: RefCell<IndexMap<AgentAdapterId, i64>>,
    /// In-flight nudges, used as the idempotence guard.
    provider_refresh_in_flight: RefCell<IndexSet<AgentAdapterId>>,
    /// While "Restart now" runs: the threads each host it stops marked for continuation on its way out (§3.3). `None` otherwise: an automatic
    /// restart's marks are the host's to act on, not a reply.
    marked_thread_ids: RefCell<Option<Rc<RefCell<Vec<String>>>>>,
    /// Fork keys this daemon has seen (`parent\0command_id` → its fork point and tab), so a reused key is answered truthfully: the same fork, or
    /// COMMAND_ID_CONFLICT. Bounded; after a restart the tab's own lineage and the pending deletes stand in for it.
    fork_records: RefCell<IndexMap<String, ForkRecord>>,
    /// Forks in flight by `parent\0command_id`, for [`Self::fork_session`]'s idempotency.
    forks_in_flight: RefCell<IndexMap<String, Promise<Result<ForkSessionResponse>>>>,
    /// Fork tabs whose host fork this daemon is asking for right now.
    fork_children_in_flight: RefCell<IndexSet<String>>,
    /// Fork tabs a [`Self::reconcile_forks`] is confirming with the host right now.
    forks_confirming: RefCell<IndexMap<String, Promise<()>>>,
    /// Fork tabs the host keeps refusing to confirm with something other than "no such thread" (a child still being deleted, a body it will not
    /// take). Backs off from one reconcile tick, doubling, and gives up after [`FORK_CONFIRM_MAX_REFUSALS`] (D-T2).
    fork_refusals: RefCell<IndexMap<String, ForkRefusal>>,
    /// Plain creates waiting for the host's answer in this process.
    creates_in_flight: RefCell<IndexSet<String>>,
    reconciling: RefCell<Option<Promise<()>>>,
    /// Profile switches by `thread_id\0command_id` (bounded).
    profile_switches: RefCell<IndexMap<String, ProfileSwitch>>,
}

/// Where each thread's live account-usage reading goes. An error is logged.
pub type UsageLimitsListener = Rc<dyn Fn(ThreadUsageReading) -> Result<()>>;
/// `(thread_id, notice)`: where each thread's current usage limit goes; `None` when it cleared. An error is logged.
pub type UsageLimitNoticeListener = Rc<dyn Fn(&str, Option<ThreadUsageLimitNotice>) -> Result<()>>;
/// `(thread_id, candidate)`: an open chat's idle-compaction candidate on every summary read. An error is logged.
pub type IdleCompactionListener = Rc<dyn Fn(&str, Option<IdleCompactionCandidate>) -> Result<()>>;

impl AgentChatService {
    /// Builds the tab manager, supervisor, routing client and summary poll. Nothing runs until [`Self::init`].
    pub fn new(opts: AgentChatServiceOptions) -> Rc<Self> {
        Rc::new_cyclic(|service: &Weak<Self>| {
            let chat = {
                let service = service.clone();
                ChatSessionManager::new(ChatSessionManagerOptions {
                    request_persist: Rc::new(move || {
                        if let Some(service) = service.upgrade() {
                            service.request_persist();
                        }
                    }),
                })
            };
            // A closed fork's key never answers with it again (`fork_session`).
            let forks = service.clone();
            chat.lifecycle.closed.on(move |closed| {
                // A fork's own rollback is no close of the user's: its key may fork again.
                if closed.rolled_back == Some(true) {
                    return;
                }
                let Some(service) = forks.upgrade() else { return };
                for record in service.fork_records.borrow_mut().values_mut().filter(|record| record.child_id == closed.id) {
                    record.closed = true;
                }
            });
            let var = |name: &str| opts.env.get(name).cloned();
            let supervisor = AgentHostSupervisor::new(SupervisorOptions {
                appdir: opts.base_dir.clone(),
                token_path: agent_host_token_path(&opts.base_dir, 0),
                platform: Some(opts.platform.clone()),
                cwd: opts.cwd.clone(),
                env: build_agent_host_env(&AgentHostEnvInput {
                    session_path: opts.session_path.clone(),
                    tmpdir: var("TMPDIR"),
                    home: Some(var("HOME").unwrap_or_else(rt::os::homedir)),
                    npm_config_prefix: var("NPM_CONFIG_PREFIX"),
                    appdir: opts.base_dir.clone(),
                    socket_path: agent_host_socket_path(&opts.base_dir, &opts.platform, 0),
                    daemon_socket_path: opts.daemon_socket_path.clone(),
                }),
                node_bin: rt::process::exec_path(),
                // The host code in the daemon's checkout, stamped at boot; a surviving host reporting a different one is drained and replaced
                // (see `support/code_stamp.rs`).
                code_stamp: read_code_stamp(),
                adapters: Self::supervisor_adapters(service, &opts),
                pending_wake_cap_ms: None,
                background_end_grace_ms: None,
                create_client: None,
            });
            // The hosts the daemon talks to (P2.4 R24/R25): the supervisor owns which serves what.
            let host_directory: Rc<dyn HostDirectory> = supervisor.clone();
            let client: Rc<dyn HostClient> = Rc::new(RoutingHostClient::new(host_directory.clone()));
            let summary = AgentChatSummaryService::new(AgentChatSummaryOptions {
                logger: opts.logger.clone(),
                // The poll idles while the host is restarting or foreign: every chat route answers 503 then anyway, and a read would only log
                // noise. A retiring host's threads are still read (`directory`).
                is_host_healthy: Some({
                    let supervisor = supervisor.clone();
                    Rc::new(move || supervisor.is_healthy())
                }),
                directory: Some(host_directory.clone()),
                // A settled turn reopens the §3.1 drain window, so a deploy's version handover happens the moment the host goes quiet, and so does
                // a subagent fleet or watch loop finishing, which the drain also waits on.
                on_turn_settled: Some({
                    let supervisor = supervisor.clone();
                    Rc::new(move |thread_id| supervisor.handle_turn_settled(Some(thread_id)))
                }),
                // ...though not at once: the provider may be about to wake the agent with what just finished (pending wakes).
                on_background_work_ended: Some({
                    let supervisor = supervisor.clone();
                    Rc::new(move |thread_id| supervisor.handle_background_work_ended(Some(thread_id)))
                }),
                on_usage_limits: Some({
                    let service = service.clone();
                    Rc::new(move |reading| {
                        let listener = service.upgrade().and_then(|service| service.usage_limits_listener.borrow().clone());
                        listener.map_or(Ok(()), |listener| listener(reading))
                    })
                }),
                on_usage_limit_notice: Some({
                    let service = service.clone();
                    Rc::new(move |thread_id, notice| {
                        let listener = service.upgrade().and_then(|service| service.usage_limit_notice_listener.borrow().clone());
                        listener.map_or(Ok(()), |listener| listener(thread_id, notice))
                    })
                }),
                on_idle_compaction_candidate: Some({
                    let service = service.clone();
                    Rc::new(move |thread_id, candidate| {
                        let listener = service.upgrade().and_then(|service| service.idle_compaction_listener.borrow().clone());
                        listener.map_or(Ok(()), |listener| listener(thread_id, candidate))
                    })
                }),
                ..AgentChatSummaryOptions::new(client.clone(), chat.clone(), opts.broadcaster.clone(), opts.push.clone())
            });
            Self {
                chat,
                client,
                host_directory,
                supervisor,
                summary,
                health_timer: RefCell::default(),
                visual_urls: create_visual_url_signer(),
                usage_limits_listener: RefCell::default(),
                usage_limit_notice_listener: RefCell::default(),
                idle_compaction_listener: RefCell::default(),
                busy_switch: RefCell::default(),
                persist: RefCell::default(),
                stopped: Cell::new(false),
                session_profiles: RefCell::default(),
                boxes: RefCell::default(),
                registry_versions: RefCell::default(),
                registry_install_states: RefCell::default(),
                provider_refresh_at: RefCell::default(),
                provider_refresh_in_flight: RefCell::default(),
                marked_thread_ids: RefCell::default(),
                fork_records: RefCell::default(),
                forks_in_flight: RefCell::default(),
                fork_children_in_flight: RefCell::default(),
                forks_confirming: RefCell::default(),
                fork_refusals: RefCell::default(),
                creates_in_flight: RefCell::default(),
                reconciling: RefCell::default(),
                profile_switches: RefCell::default(),
                opts,
            }
        })
    }

    /// The idle compaction (`idle_compaction.rs`): each open chat's candidate on every summary read.
    pub fn set_idle_compaction_listener(&self, listener: IdleCompactionListener) {
        self.idle_compaction_listener.replace(Some(listener));
    }

    /// The busy account switch (`busy_switch.rs`, built in `index.ts`): the account route's `while_busy`.
    pub fn set_busy_switch(&self, busy_switch: Rc<ChatBusySwitch>) {
        self.busy_switch.replace(Some(busy_switch));
    }

    /// One `runtime.warning` row on the chat's timeline (the host's `notice` route): a busy account switch that failed after stopping the work.
    /// Never fails: a host that predates the route, or is away, only costs the row (logged).
    pub async fn append_timeline_notice(&self, id: &str, input: AppendThreadNoticeRequest) {
        self.write_timeline_notice(id, input).await;
    }

    /// Where each thread's current usage limit goes (`index.ts`: the usage-limit recovery).
    pub fn set_usage_limit_notice_listener(&self, listener: UsageLimitNoticeListener) {
        self.usage_limit_notice_listener.replace(Some(listener));
    }

    /// Where each thread's live account-usage reading goes (`index.ts`: the usage service).
    pub fn set_usage_limits_listener(&self, listener: UsageLimitsListener) {
        self.usage_limits_listener.replace(Some(listener));
    }

    /// The daemon's `request_secret` cards (`index.ts`): a pending card raises the thread's attention as a pending question does (design
    /// 2026-10-14 §5).
    pub fn set_secret_requests(&self, source: Rc<dyn SummarySecretRequests>) {
        self.summary.set_secret_requests(source);
    }

    /// A thread's secret cards opened or closed: its attention follows at once, not at the next poll.
    pub fn secret_requests_changed(&self, thread_id: &str) {
        self.summary.secret_requests_changed(thread_id);
    }

    /// Injects the write of `sessions.json` (`ISessionManager::persist_index_now`).
    pub fn set_persist(&self, persist: Rc<dyn Fn()>) {
        self.persist.replace(Some(persist));
    }

    /// The §5.2 contributor the session manager writes and reads our records through. `owns` is what keeps a chat record out of the tmux reattach
    /// and out of the orphan reap.
    pub fn index_contributor(&self) -> Rc<dyn SessionIndexContributor> {
        Rc::new(ChatIndexContributor(self.chat.clone()))
    }

    /// Boot: adopt or spawn the host, then start the coarse subscription.
    pub async fn init(self: &Rc<Self>) -> Result<()> {
        // A stale host is updated right after the boot, not inside it: the daemon's transports listen with the old host serving instead of
        // waiting for its replacement.
        self.supervisor.init(SupervisorInitOptions { update_after_boot: true }).await?;
        // Clear the durable delete queue as soon as a host is adopted, and again on every later adoption (a respawn or the drain-restart).
        self.replay_pending_thread_deletes().await;
        // ...and settle every fork tab whose host answer was lost the same way.
        self.reconcile_forks().await;
        let service = Rc::downgrade(self);
        self.supervisor.on_change(move |status| {
            let Some(service) = service.upgrade().filter(|_| status.state == AgentHostState::Healthy) else { return };
            let replay = service.clone();
            rt::spawn(async move { replay.replay_pending_thread_deletes().await }).detach();
            service.reconcile_forks().detach();
        });
        self.summary.start();
        // A supervision failure is logged and retried on the next tick, which is the whole point of the interval.
        let service = Rc::downgrade(self);
        let timer = rt::time::set_interval(AGENT_HOST_HEALTH_INTERVAL_MS, move || {
            let Some(service) = service.upgrade() else { return };
            let check = service.supervisor.check_health();
            rt::spawn(async move {
                if let Err(error) = check.await {
                    service.log_error(&format!("agent host health check failed {error:?}"));
                }
                // A host that stayed healthy but answered a fork too late gets no "healthy" change: its unconfirmed fork tabs are settled on
                // the next tick. No I/O when there are none.
                service.reconcile_forks().await;
            })
            .detach();
        });
        self.health_timer.replace(Some(timer.unref()));
        Ok(())
    }

    /// Stop the health ticks, the summary poll (awaiting a tick in flight) and supervision. The host keeps running.
    pub async fn stop(&self) {
        self.stopped.set(true);
        if let Some(timer) = self.health_timer.take() {
            timer.clear();
        }
        self.summary.stop_and_wait().await;
        self.supervisor.stop();
    }

    /// Pids `/api/system/processes/kill` must refuse (§3.1 "Kill guard").
    pub fn protected_pids(&self) -> Vec<i64> {
        self.supervisor.protected_pids()
    }

    /// Agent Profiles (spec 2026-10-18): true when the adopted host launches a profile thread with its profile
    /// (`AgentHostCapability::SessionProfiles`). A host without it would quietly run one as Global, so a launch or switch that names a profile
    /// must be refused (or wait for the deploy's host restart) while this is false.
    pub fn host_supports_session_profiles(&self) -> bool {
        self.supervisor.host_supports(AgentHostCapability::SessionProfiles, 1)
    }

    /// `index.ts`: the Agent Profiles a launch draws on, once the preparation lifecycle exists. Wins over the options' own.
    pub fn set_session_profiles(&self, profiles: ChatSessionProfiles) {
        self.session_profiles.replace(Some(profiles));
    }

    /// boxes (spec 2026-10-19 §8.5), `index.ts`: where box projects are (`BoxRegistry`) and what their tooling contributes, once the box service
    /// exists. Wins over the options' own.
    pub fn set_boxes(&self, boxes: ChatBoxes) {
        self.boxes.replace(Some(boxes));
    }

    /// A registry entry changed: ask the host to re-probe the provider it maps to.
    ///
    /// A host's snapshot is the one probed under the old binary, and the daemon is the one process that knows an install just happened, so it says
    /// so. Two arms, one debounce:
    /// - the install/update itself, as `install_state` settles from `installing` back to `idle`, the moment `RegistryService` has re-resolved the
    ///   bin and kicked its own version detection;
    /// - a version that MOVED for an entry with a chat adapter, which also covers a CLI updated outside the registry entirely.
    ///
    /// A first sighting is never a change: the host's own boot probe already owns boot.
    pub fn on_registry_entry_changed(self: &Rc<Self>, entry: &RegistryEntry) {
        // §5.3: a row with no chat adapter has no provider to refresh.
        let Some(adapter) = adapter_of(entry) else { return };
        // Antigravity's explicit refresh opens a catalog session. Leave install detection to the host's automatic binary and login checks until
        // the user asks for models.
        if adapter == AgentAdapterId::Antigravity {
            return;
        }
        let previous_state = self.registry_install_states.borrow_mut().insert(entry.id.clone(), entry.install_state);
        // No version is "not detected yet" (an install clears it before re-detecting): never a change, nor does it forget the version we knew.
        let moved = entry.version.as_ref().is_some_and(|version| {
            let previous = self.registry_versions.borrow_mut().insert(entry.id.clone(), version.clone());
            previous.is_some_and(|previous| previous != *version)
        });
        let installed = previous_state == Some(RegistryInstallState::Installing) && entry.install_state == RegistryInstallState::Idle;
        if !installed && !moved {
            return;
        }
        let what = if installed { "install/update finished" } else { "version moved" };
        self.refresh_provider(adapter, format!("{} {what}", entry.id));
    }

    /// Agent profile §4.8: ask the agent host to restart OpenCode's idle servers (`POST /opencode/recycle-idle`). `opencode serve` caches its
    /// global config for its whole life, so a config write reaches the next turn only through a fresh server. Busy servers are recycled by the host
    /// once they go idle.
    ///
    /// Never fails, and never needs awaiting (`rt::spawn` it after an OpenCode mutation). A host that predates the route (404), a host that is
    /// down or restarting, and a timeout are logged and otherwise ignored: the change then applies once OpenCode's server restarts on its own.
    ///
    /// `pool_key` recycles only the servers started for that keyed pool ([`ChatLaunchEnv::server_pool`]); `None`, every OpenCode server.
    pub async fn recycle_idle_open_code_servers(&self, pool_key: Option<&str>) {
        self.request_open_code_recycle(pool_key).await;
    }

    /// True only for an agent host's own bearer: the gate on the socket-only session-tool route (design 2026-10-14 §1.1). Constant-time. Every
    /// live host's token, and only those: a retiring host's busy chats call back too (spec 2026-11-01 P2.4).
    pub fn authorize_host_request(&self, authorization: Option<&str>) -> bool {
        let Some(actual) = authorization else { return false };
        let mut authorized = false;
        for token in self.supervisor.host_tokens() {
            let expected = agent_host_auth_value(&token);
            // Every token is compared, so the answer's timing says nothing about which matched.
            if rt::crypto::timing_safe_equal(expected.as_bytes(), actual.as_bytes()).unwrap_or(false) {
                authorized = true;
            }
        }
        authorized
    }

    /// What a session-tool call's context says about its thread, from the thread's own chat tab (never from the call): its project, its cwd, the
    /// adapter it runs on, the project box its CLI runs in, and, for a Windows project box, that box's path map (how the agent spells paths).
    /// `None` for a thread with no chat tab.
    pub fn session_tool_thread(&self, thread_id: &str) -> Option<SessionToolThread> {
        let summary = self.chat.get(thread_id)?;
        let agent_id = self.adapter_of_ref(&summary.ref_id)?;
        Some(SessionToolThread {
            box_paths: self.box_paths_of(&summary.project_path),
            project_box_id: self.project_box_id_of(&summary.project_path),
            project_path: summary.project_path,
            cwd: summary.cwd,
            agent_id,
            owner_kind: summary.owner.map(|owner| owner.kind().to_owned()),
        })
    }

    /// What the §6.2/§6.3 proxy routes need, over this service. Its stop-command hooks are `None`: `index.ts` sets them.
    pub fn route_deps(self: &Rc<Self>) -> AgentChatRouteDeps {
        // Each closure holds the service: the routes live as long as the daemon.
        macro_rules! with {
            (|$service:ident $(, $arg:pat_param)*| $body:expr) => {{
                let $service = self.clone();
                Rc::new(move |$($arg),*| $body)
            }};
        }
        AgentChatRouteDeps {
            client: self.client.clone(),
            // Any live host: while the primary is briefly down (a restart, an update's switch) a retiring host keeps serving the chats it owns. A
            // route for any other thread, or a global one, still answers 503: the routing client finds no primary for it.
            is_host_healthy: with!(|service| service.supervisor.is_healthy() || !service.host_directory.hosts().is_empty()),
            host_instance_id: Some(with!(|service| service.supervisor.status().host_instance_id)),
            chat_session: with!(|service, id| service.chat.get(id)),
            note_seq: with!(|service, id, seq| service.chat.note_seq(id, seq)),
            agent_run_refusal: Some(with!(|service, id| service.destroyed_box_refusal(id))),
            switch_account: with!(|service, id, body| {
                let service = service.clone();
                Box::pin(async move { service.switch_account(&id, body).await })
            }),
            // Spec 2026-11-14 §3: the fence is the persisted busy switch itself (its nonce never leaves here).
            command_refusal: Some(with!(|service, id, name, body| {
                let state = service.chat.account_switch_of(id).map(|state| SwitchState { state, nonce: service.chat.account_switch_nonce_of(id) });
                busy_switch_command_refusal(id, state.as_ref(), name, body)
            })),
            switch_profile: Some(with!(|service, id, body| Box::pin(service.switch_profile(&id, body)))),
            profile_catalog: Some(with!(|service, summary| {
                let service = service.clone();
                Box::pin(async move { Ok(service.profile_catalog(&summary).await) })
            })),
            host_status: Some(with!(|service| service.titled_host_status())),
            restart_host: with!(|service| {
                let service = service.clone();
                Box::pin(rt::spawn(async move { service.restart_host().await }))
            }),
            on_providers_changed: with!(|service, adapter_id| {
                let adapter_id = Some(adapter_id).filter(|id| is_agent_adapter_id(id)).and_then(AgentAdapterId::from_name);
                service.summary.publish_providers_changed(AgentProvidersChangedPayload { adapter_id });
            }),
            attachment_path: with!(|service, session_id, attachment_id| {
                let service = service.clone();
                Box::pin(async move { service.attachment_path(&session_id, &attachment_id).await })
            }),
            send_attachment: self.opts.send_attachment.clone(),
            visual_urls: self.visual_urls.clone(),
            managed_accounts: self.opts.list_managed_accounts.clone(),
            on_stop_command: None,
            before_stop_command: None,
            logger: self.opts.logger.clone(),
        }
    }

    /// Create a chat tab and its thread (§6.1). **Order is fixed**: the tab record is written first, so a failed first turn leaves an empty thread
    /// the user retries into rather than a half-created tab. A host that refuses the thread rolls the tab back, because a tab pointing at no thread
    /// is worse than none. Fails with a [`ChatSessionError`].
    pub async fn create_session(self: &Rc<Self>, req: CreateAgentChatRequest, order: i64) -> Result<SessionSummary> {
        let service = self.clone();
        rt::spawn(async move { service.create(req, order).await }).await
    }

    /// How many agent-made links lie above and including the tab whose `lineage` this is, over the open tabs: [`lineage_delegation_depth`].
    pub fn delegation_depth_of(&self, lineage: Option<&ThreadLineage>) -> i64 {
        lineage_delegation_depth(lineage, &|id| self.chat.get(id))
    }

    /// Whether a chat created from this creator (its delegate, opened chat or fork) inherits workflow ownership, over the open tabs:
    /// [`lineage_inherits_workflow_ownership`].
    pub fn inherits_workflow_ownership(&self, owner: Option<&SessionOwner>, lineage: Option<&ThreadLineage>) -> bool {
        lineage_inherits_workflow_ownership(owner, lineage, &|id| self.chat.get(id))
    }

    /// Thread lineage (spec 2026-10-14 §6): a new chat tab in the parent's project, with the parent's agent, account, model and options, whose
    /// conversation is the parent's up to a message. The order mirrors [`Self::create_session`]: everything that can refuse first, then the tab
    /// record, then the host's `POST /threads/:parentId/fork`, and a refusal rolls the tab back.
    ///
    /// The account is the PARENT's, pinned (the system identity included): a provider's resume identity stays in the home that created it, so a
    /// parent whose account is gone is refused rather than forked into another home.
    ///
    /// "Continue in another agent" (`refId` naming another agent, or `accountId` another account): the child runs on that agent and account with the
    /// request's model, and the host hands it the parent's conversation as a budgeted transcript with its first message, never natively. Lineage
    /// records a `fork` with `sourceAgent`, so the lineage bar and merge back work unchanged.
    ///
    /// `req` is a `ForkSessionRequest` as JSON, as the route received it: every field is checked here, with its own refusal. Idempotent by
    /// `commandId`; a fork that started runs to its end even when the caller goes away. Fails with a [`ChatSessionError`].
    pub async fn fork_session(self: &Rc<Self>, parent_id: &str, req: Value, order: i64) -> Result<ForkSessionResponse> {
        let (service, parent_id) = (self.clone(), parent_id.to_owned());
        rt::spawn(async move { service.fork(&parent_id, req, order).await }).await
    }

    /// Settle every fork tab the host has not answered for (`fork_unconfirmed`): its answer was lost (the socket went, a 5xx, a timeout) or the
    /// daemon went before it came. The host is asked, `confirmOnly` so nothing is created now, whether it holds the child:
    /// - it does (or its fork finishes meanwhile): the tab is confirmed and takes the lineage the host resolved, fork point included;
    /// - it refuses (no such child, never created): the tab is taken back as a rollback: no host delete (there is nothing to delete, and no queued
    ///   delete may later kill a child a retry creates), and the fork key may fork again;
    /// - no answer again: the tab stays unconfirmed for the next attempt.
    ///
    /// Run at host adoption, on every return to healthy and on each health tick; a fork in flight in this daemon is left to its own answer. Runs
    /// whether or not the answer is awaited; a call while one runs shares it.
    pub fn reconcile_forks(self: &Rc<Self>) -> Promise<()> {
        self.reconcile_unanswered()
    }

    /// Re-point an existing chat thread at another managed account (§3.4's "account changed"), applied on the thread's **next message**.
    ///
    /// The order mirrors [`Self::create_session`] for the same reason: everything that can refuse runs before anything is written, the launch
    /// environment is recomposed by the daemon (only it has the sources), the host records the new identity and rewrites `launch.json`, and only
    /// then does the tab record move. A host that refuses leaves the tab exactly as it was. With `while_busy`, the busy switch runs it. Fails with a
    /// [`ChatSessionError`], or as the busy switch does.
    pub async fn switch_account(self: &Rc<Self>, id: &str, input: AccountCommandBody) -> Result<CommandReceiptResponse> {
        // Spec 2026-11-14 §3: the user confirmed the busy-switch modal. Everything that can refuse the account itself refuses before anything is
        // stopped.
        let busy_switch = self.busy_switch.borrow().clone();
        if let Some(busy_switch) = busy_switch.filter(|_| input.while_busy) {
            return self.run_busy_switch(&busy_switch, id, &input).await;
        }
        // A busy switch in flight owns the chat's account until it ends.
        if self.chat.account_switch_of(id).is_some() {
            return Err(ChatSessionError::with_code("An account switch is already in progress in this chat.", "COMMAND_REJECTED").into());
        }
        let AccountCommandBody { command_id, account_id, .. } = input;
        self.switch_account_now(id, BusySwitchAccountInput { command_id, account_id, busy_switch: false }).await
    }

    /// The account switch itself ([`Self::switch_account`]). `busy_switch`: the busy switch's own `switching` step (`busy_switch.rs`), which lifts
    /// only the host's goal refusals.
    pub async fn switch_account_now(self: &Rc<Self>, id: &str, input: BusySwitchAccountInput) -> Result<CommandReceiptResponse> {
        let (service, id) = (self.clone(), id.to_owned());
        rt::spawn(async move { service.apply_account_switch(&id, input).await }).await
    }

    /// The composer's profile chip (spec 2026-10-18 §5.3, `POST /api/sessions/:id/profile`): switch a running chat to another Agent Profile (`null`
    /// = Global), applied at its next agent start. The order mirrors [`Self::switch_account`]: everything that can refuse first (the profile
    /// prepared for the chat's agent and account, its contribution over the account's launch), then the host's identity switch with `profile` (a
    /// profile-only switch keeps the resume cursor), and only then the tab record. Idempotent by `command_id`: a repeat shares the first's answer
    /// (and the host's receipt answers one this daemon forgot); the same id with another profile is COMMAND_ID_CONFLICT. Runs whether or not the
    /// answer is awaited.
    pub fn switch_profile(self: &Rc<Self>, id: &str, input: SwitchProfileInput) -> Promise<Result<CommandReceiptResponse>> {
        self.start_profile_switch(id, input).unwrap_or_else(|refusal| Promise::resolved(Err(refusal)))
    }

    /// The refresh before every provider-session start of a profile thread (spec 2026-10-18 §5.6, §6.5;
    /// `daemon_routes_for_host::THREAD_LAUNCH_PROFILE`): the profile's CURRENT prepared version for the chat's agent and account and its
    /// contribution over the account's launch, recomposed now, so an edited profile applies at the next start and a version the GC removed never
    /// fails one. `profile_id` is what the HOST's thread names (its log is the record; the tab mirrors it).
    ///
    /// A deleted profile: an interactive chat falls back to Global (answered with the account's own launch, `profile: None` and the notice the host
    /// appends) and an unattended one is refused (`PROFILE_NOT_FOUND`). Every other refusal keeps its code and message, which the host fails the
    /// start with. Fails with a [`ChatSessionError`] (`THREAD_NOT_FOUND`, `PROFILES_UNAVAILABLE` while the daemon is still wiring profiles,
    /// `LAUNCH_UNAVAILABLE`, `PROFILE_*`).
    pub async fn thread_launch_profile(&self, thread_id: &str, profile_id: &str, host_account_id: Option<&str>) -> Result<ThreadLaunchProfileResponse> {
        self.resolve_thread_launch(thread_id, profile_id, host_account_id).await
    }

    /// True while a host is adopted and healthy ([`PreparedDirLeases::available`]).
    pub fn is_host_healthy(&self) -> bool {
        self.supervisor.is_healthy()
    }

    /// [`PreparedDirLeases::on_available`] (spec §6.5): `listener` runs each time a host BECOMES healthy (adopted at boot, back after a respawn, or
    /// another instance took over), so a GC pass that could not read [`Self::profile_leases`] runs again. Not on every health tick (each one
    /// re-adopts the same healthy host). Until the subscription's `off()`.
    pub fn on_host_healthy(&self, listener: Rc<dyn Fn()>) -> Subscription {
        let healthy_instance = |state: AgentHostState, instance: &Option<String>| (state == AgentHostState::Healthy).then(|| instance.clone().unwrap_or_default());
        let status = self.supervisor.status();
        let last = RefCell::new(healthy_instance(status.state, &status.host_instance_id));
        self.supervisor.on_change(move |status| {
            let now = healthy_instance(status.state, &status.host_instance_id);
            let edge = now.is_some() && now != *last.borrow();
            last.replace(now);
            if edge {
                listener();
            }
        })
    }

    /// [`PreparedDirLeases::in_use`] (spec §6.5): the prepared directories the agent host's live provider sessions launched from (`GET
    /// /profiles/leases`). FAILS whenever that is not known (no healthy host, a host that predates the route, an unreadable answer), so the GC
    /// deletes nothing then.
    ///
    /// The union over EVERY live host (spec 2026-11-01 P2.4 R25): a retiring host's busy chats run from prepared versions too, so one host that
    /// cannot answer leaves every lease unknown.
    pub async fn profile_leases(&self) -> Result<IndexSet<String>> {
        self.read_profile_leases().await
    }

    /// `DELETE` cascade (§6.1): the host settles pending requests, stops the provider child, prunes every checkpoint ref under the thread's prefix
    /// and removes the thread directory. Starts it and returns.
    ///
    /// **Durable, not fire-and-forget.** `ChatSessionManager::close` has already queued the id into the persisted `pending_thread_deletes`; this
    /// attempt only clears it on a definitive answer. A host that is down at close time would otherwise never write `thread.deleted`, and §3.3's
    /// reconcile would then find an orphan with a cursor and a continuation marker and RESUME it, spending tokens on a tab nobody is looking at. The
    /// queue is replayed the moment a host is adopted, and survives the daemon restart in between.
    pub fn delete_thread(self: &Rc<Self>, id: &str) {
        self.summary.forget(id);
        let (service, id) = (self.clone(), id.to_owned());
        rt::spawn(async move { service.attempt_thread_delete(&id).await }).detach();
    }

    /// Replay every queued delete. Called whenever a host becomes healthy: boot adoption, a respawn, or the drain-restart. Never fails.
    pub async fn replay_pending_thread_deletes(&self) {
        if !self.supervisor.is_healthy() {
            return;
        }
        let pending = self.chat.pending_thread_deletes();
        if pending.is_empty() {
            return;
        }
        self.log(&format!("agent chat: replaying {} pending thread delete(s)", pending.len()));
        for id in pending {
            self.attempt_thread_delete(&id).await;
        }
    }

    /// A chat attachment (§6.3). The bytes are streamed straight through to the host, which claims the file into the thread's attachment namespace
    /// and answers the `AttachmentRef`: the host, not the daemon, mints the id and re-checks the §4.1 bounds against the file it stat'd, and its
    /// thread-delete cascade is what cleans the file up. Answers the host's status and JSON body (`null` when it is not JSON).
    ///
    /// The daemon deliberately does not write into the thread directory itself: that directory is the host's, and a file the host never claimed could
    /// not be resolved by `GET …/attachments/:id` when an adapter goes looking for it.
    ///
    /// `body` is never destroyed here: the caller owns it. Fails with an `UploadTooLargeError` past `MAX_UPLOAD_BYTES`, or a `HostUnavailableError`.
    pub async fn upload_attachment(&self, session_id: &str, query: UploadAttachmentQuery, body: Readable) -> Result<UploadAttachmentResponse> {
        self.forward_upload(session_id, query, body).await
    }

    /// Publish an agent's HTML page into its thread (spec 2026-10-14 §2.1, §2.2): the `orquester` server's `html_render` handler calls this. The
    /// page is prepared here (bootstrap, local images inlined from inside the thread's project only), measured at every client width when a browser
    /// is there (`html_preview`; never waited for past its budget), and stored through the host's attachment upload, like any chat attachment; the
    /// answer is the reference the tool returns. Refusals are an `HtmlRenderPublishError` with an agent-facing message.
    ///
    /// `input.measure` is this service's own: what the caller sets is ignored.
    pub async fn publish_html_render(self: &Rc<Self>, input: PublishHtmlRenderInput) -> Result<HtmlRenderReference> {
        self.publish_page(input).await
    }

    /// Screenshot an agent's page as a reader would see it (`html_preview`, spec 2026-10-14 §2.1), local images inlined from the thread's project
    /// only. Fails with an `HtmlPreviewError` (no browser, timeout, cancelled) or an `HtmlRenderPublishError` (an image or the page too large), both
    /// with agent-facing messages.
    pub async fn preview_html_render(&self, input: HtmlPreviewRequest) -> Result<HtmlPreview> {
        self.preview_page(input).await
    }

    /// Resolve an attachment id to its absolute host path (§6.3 read-back); `None` when the host does not name one.
    ///
    /// The daemon cannot serve it through `/api/fs/download`: that route is confined to `fsRoot` (`<appdir>/workspaces`) and the thread's
    /// attachments live under `<appdir>/daemon/agent/threads/<id>/attachments`. So the host resolves the id (it owns the namespace and the traversal
    /// guard) and the daemon streams what it names.
    pub async fn attachment_path(&self, session_id: &str, attachment_id: &str) -> Result<Option<String>> {
        self.read_attachment_path(session_id, attachment_id).await
    }

    /// `PUT` rename (§6.1): the host appends `thread.meta-updated`. Starts it and returns; a failure is logged.
    ///
    /// `seed` (TS `opts.seed`) forwards §7.7's "this is the client's auto-seed, not a rename" so the host leaves the title replaceable by a provider
    /// retitle.
    pub fn rename_thread(self: &Rc<Self>, id: &str, title: &str, seed: bool) {
        self.send_rename(id, title, seed);
    }
}

/// What `index.ts` hands the profile lifecycle's GC: the leases of every live host.
#[async_trait(?Send)]
impl PreparedDirLeases for AgentChatService {
    async fn in_use(&self) -> Result<IndexSet<String>> {
        self.profile_leases().await
    }
    fn available(&self) -> bool {
        self.is_host_healthy()
    }
    fn on_available(&self, listener: Rc<dyn Fn()>) -> Option<Subscription> {
        Some(self.on_host_healthy(listener))
    }
}

/// The §5.2 contributor over the chat tabs.
struct ChatIndexContributor(Rc<ChatSessionManager>);
impl SessionIndexContributor for ChatIndexContributor {
    fn records(&self) -> Result<Vec<SessionRecord>> {
        Ok(self.0.records())
    }
    fn adopt(&self, records: &[SessionRecord]) {
        self.0.adopt(records);
    }
    fn owns(&self, record: &SessionRecord) -> bool {
        record.kind == SessionRecordKind::AgentChat
    }
    fn pending_thread_deletes(&self) -> Vec<String> {
        self.0.pending_thread_deletes()
    }
    fn adopt_pending_thread_deletes(&self, ids: &[String]) {
        self.0.adopt_pending_deletes(ids);
    }
}

// Internals

impl AgentChatService {
    fn log(&self, line: &str) {
        if let Some(logger) = &self.opts.logger {
            logger.log(line);
        }
    }
    fn warn(&self, line: &str) {
        if let Some(logger) = &self.opts.logger {
            logger.warn(line);
        }
    }
    fn log_error(&self, line: &str) {
        if let Some(logger) = &self.opts.logger {
            logger.error(line);
        }
    }

    fn request_persist(&self) {
        let persist = self.persist.borrow().clone();
        if let Some(persist) = persist {
            persist();
        }
    }

    /// The clock of a fork reconcile's backoff.
    fn now(&self) -> i64 {
        self.opts.now.as_ref().map_or_else(rt::time::now_ms, |now| now())
    }

    /// The chat adapter of the registry entry `ref_id`.
    fn adapter_of_ref(&self, ref_id: &str) -> Option<AgentAdapterId> {
        adapter_of(&(self.opts.registry_entry)(ref_id)?)
    }

    /// HOST_UNAVAILABLE, worded for what the supervisor is doing about it.
    fn host_unavailable(&self) -> rt::Error {
        let message = match self.supervisor.status().state {
            AgentHostState::Starting => "The agent host is restarting. Try again in a moment.",
            AgentHostState::Healthy => "The agent host is not responding. Try again in a moment.",
            _ => "The agent host is not running.",
        };
        ChatSessionError::with_code(message, "HOST_UNAVAILABLE").into()
    }

    /// The supervisor's status with each chat's title.
    fn titled_host_status(&self) -> AgentHostStatusResponse {
        let mut status = self.supervisor.restart_status();
        let title = |thread_id: &str, thread_title: &mut Option<String>| {
            let title = self.chat.get(thread_id).map(|tab| tab.title);
            if let Some(title) = title.filter(|title| !rt::str16::trim(title).is_empty()) {
                *thread_title = Some(title);
            }
        };
        let title_blockers = |blockers: &mut Vec<AgentHostRestartBlocker>| blockers.iter_mut().for_each(|b| title(&b.thread_id, &mut b.thread_title));
        if let Some(pending) = &mut status.pending_restart {
            title_blockers(&mut pending.blockers);
        }
        for host in status.retiring_hosts.iter_mut().flatten() {
            host.threads.iter_mut().for_each(|thread| title(&thread.thread_id, &mut thread.thread_title));
            title_blockers(&mut host.blockers);
        }
        status.stuck_adoptions.iter_mut().flatten().for_each(|stuck| title(&stuck.thread_id, &mut stuck.thread_title));
        status
    }

    /// "Restart now", with the threads marked for continuation (§3.3).
    async fn restart_host(&self) -> Result<RestartHostResult> {
        let marked = Rc::<RefCell<Vec<String>>>::default();
        self.marked_thread_ids.replace(Some(marked.clone()));
        let restarted = self.supervisor.restart_now().await;
        let current = self.marked_thread_ids.borrow().as_ref().is_some_and(|current| Rc::ptr_eq(current, &marked));
        if current {
            self.marked_thread_ids.take();
        }
        let marked_thread_ids = marked.take().into_iter().collect::<IndexSet<_>>().into_iter().collect();
        Ok(RestartHostResult { host_instance_id: restarted?, marked_thread_ids })
    }

    /// A profile chat's composer fallback (`GET .../catalog`, source `profile`): the profile's own items for the chat's agent. `None` for a Global
    /// chat, an agent no profile serves, or a profile that cannot be read (gone: its next start falls back to Global).
    async fn profile_catalog(&self, summary: &SessionSummary) -> Option<ProfileCatalog> {
        let catalog = self.profiles()?.catalog?;
        let profile_id = summary.profile_id.clone().flatten().filter(|id| !id.is_empty())?;
        let agent = SessionProfileAgentId::from_name(self.adapter_of_ref(&summary.ref_id)?.as_str())?;
        catalog(profile_id, agent).await.ok()
    }
}

/// The chat adapter of a registry entry; `None` for a row that cannot open a chat tab (§5.3).
fn adapter_of(entry: &RegistryEntry) -> Option<AgentAdapterId> {
    entry.chat.as_ref().map(|chat| chat.adapter)
}

/// `error instanceof ChatSessionError ? error : new ChatSessionError(error.message)`.
fn as_chat_error(error: rt::Error) -> rt::Error {
    if error.is::<ChatSessionError>() { error } else { ChatSessionError::new(error.message()).into() }
}

/// A fork the host keeps refusing to confirm (other than "no such thread") is asked again after this, doubling.
pub const FORK_CONFIRM_FIRST_BACKOFF_MS: i64 = 15_000;
/// …never waiting longer than this between two asks.
pub const FORK_CONFIRM_MAX_BACKOFF_MS: i64 = 10 * 60_000;
/// …and taken back after this many refusals (about half an hour of asking).
pub const FORK_CONFIRM_MAX_REFUSALS: i64 = 8;

#[cfg(test)]
#[path = "service_boxes_test.rs"]
mod service_boxes_test;
#[cfg(test)]
#[path = "service_profiles_test.rs"]
mod service_profiles_test;
