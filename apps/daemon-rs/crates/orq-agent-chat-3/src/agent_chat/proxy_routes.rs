//! Port of apps/daemon/src/agent-chat/proxy-routes.ts
//!
//! The daemon half of §6.2 and §6.3: every chat route, proxied onto the agent host's unix socket.
//!
//! The daemon is a **proxy, not a translator**: a command body crosses unchanged and the host's error envelope is passed through verbatim, so
//! there is exactly one place that decides what `COMMAND_REJECTED` means.
//!
//! Registered on BOTH transports, inheriting their auth unchanged (§6): bearer on HTTP, none on the unix socket. The chat stream does **not**
//! get the `?token=` carve-out `/ws` and `/api/fs/download` have: nothing here is fetched by a bare browser navigation.
use super::busy_switch::CommandRefusal;
use super::visual_urls::VisualUrlSigner;
use fastify::{Fastify, Payload, Reply};
use orq_agent_chat_1::agent_chat::delegates::DelegateStopCommand;
use orq_agent_chat_2::agent_chat::host_client::HostClient;
use orq_agent_host_support_1::agent_host::host_protocol::agent_host_routes;
use orq_api_5::api_pkg::{AgentAccountsResponse, SessionSummary};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AccountCommandBody, AgentChatCommandName, AgentChatErrorCode, AgentHostStatusResponse, CommandReceiptResponse, Skill, SlashCommand, agent_chat_routes,
};
use rt::console::Logger;
use rt::{LocalBoxFuture, Result, uri};
use serde_json::Value;
use std::rc::Rc;
use std::sync::LazyLock;

/// Maps a §6.2 command name onto the host's route for the same command.
fn host_command_route(name: AgentChatCommandName, thread_id: &str) -> String {
    match name {
        AgentChatCommandName::Turn => agent_host_routes::turn(thread_id),
        AgentChatCommandName::Interrupt => agent_host_routes::interrupt(thread_id),
        AgentChatCommandName::Approval => agent_host_routes::approval(thread_id),
        AgentChatCommandName::Answer => agent_host_routes::answer(thread_id),
        AgentChatCommandName::Dismiss => agent_host_routes::dismiss(thread_id),
        AgentChatCommandName::Revert => agent_host_routes::revert(thread_id),
        AgentChatCommandName::Compact => agent_host_routes::compact(thread_id),
        AgentChatCommandName::Mode => agent_host_routes::mode(thread_id),
        AgentChatCommandName::Background => agent_host_routes::background(thread_id),
        AgentChatCommandName::TaskStop => agent_host_routes::task_stop(thread_id),
        AgentChatCommandName::SessionStop => agent_host_routes::session_stop(thread_id),
    }
}

/// What [`AgentChatRouteDeps::switch_profile`] is given.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SwitchProfileInput {
    pub command_id: String,
    /// As the body carried it, validated by the service: an id, or `null` for Global; anything else (`None`: absent) is INVALID_COMMAND.
    pub profile_id: Option<Value>,
}

/// What [`AgentChatRouteDeps::profile_catalog`] answers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProfileCatalog {
    pub slash_commands: Vec<SlashCommand>,
    pub skills: Vec<Skill>,
}

/// What [`AgentChatRouteDeps::restart_host`] answers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RestartHostResult {
    /// The new instance id; `None` when the replacement never became ready (§8's "reported as not switched").
    pub host_instance_id: Option<String>,
    /// The threads that were marked.
    pub marked_thread_ids: Vec<String>,
}

/// What the routes need. An `Option` is what TS leaves optional: route tests build partial deps.
#[derive(Clone)]
pub struct AgentChatRouteDeps {
    /// The routing client in the daemon: each request reaches the host that serves it.
    pub client: Rc<dyn HostClient>,
    /// False while the host is restarting/foreign → every route answers 503.
    pub is_host_healthy: Rc<dyn Fn() -> bool>,
    /// The tab, or `None` when this id is not a chat session.
    pub chat_session: Rc<dyn Fn(&str) -> Option<SessionSummary>>,
    /// The adopted host's instance id (`AgentHostHealthResponse.host_instance_id`), `None` when none. Keys what this daemon learned about that
    /// host's routes (the head route's miss): a restart or a handover brings another id, and the host is asked afresh. Absent: nothing is
    /// remembered.
    pub host_instance_id: Option<Rc<dyn Fn() -> Option<String>>>,
    /// Remember the sequence a client has been served to (§5.2 `lastSeq`).
    pub note_seq: Rc<dyn Fn(&str, i64)>,
    /// boxes: why a command that runs the agent CLI (a turn, a compaction) cannot run in this chat now (its project's box was destroyed), or
    /// `None`.
    pub agent_run_refusal: Option<Rc<dyn Fn(&str) -> Option<String>>>,
    /// §3.4's account switch. **Not** a proxied command: the body is not forwarded verbatim. The daemon resolves the account, recomposes the
    /// launch environment, prepares the home and only then calls the host. An error's `code` is mapped onto the §6.2 list.
    pub switch_account: Rc<dyn Fn(String, AccountCommandBody) -> LocalBoxFuture<'static, Result<CommandReceiptResponse>>>,
    /// Why this chat refuses a command right now, or `None`: a busy account switch in flight fences the chat (`busy_switch.rs`): `turn`,
    /// `answer`, `compact` and `revert` are refused, whoever sends them, but the switch's own continue turn. Every sender (GUI, MCP, workflows,
    /// scheduled prompts, limit recovery, deliveries) reaches the host through these routes.
    pub command_refusal: Option<Rc<dyn Fn(&str, AgentChatCommandName, &Value) -> Option<CommandRefusal>>>,
    /// The Agent Profile switch (spec 2026-10-18 §5.3), daemon-owned like `switch_account`: only the daemon resolves the profile's prepared
    /// directory and recomposes the launch. Without it the route 404s.
    pub switch_profile: Option<Rc<dyn Fn(String, SwitchProfileInput) -> LocalBoxFuture<'static, Result<CommandReceiptResponse>>>>,
    /// A profile chat's composer catalog when its live session reported none: the profile's own items (`AgentChatService::profile_catalog`);
    /// `None` when there is none to offer. Without it the catalog is empty.
    pub profile_catalog: Option<Rc<dyn Fn(SessionSummary) -> LocalBoxFuture<'static, Result<Option<ProfileCatalog>>>>>,
    /// §6.3 `POST /api/agent-host/stop`: the host writes every continuation marker for a running thread with a usable cursor, then drains and
    /// stops, and the supervisor brings a replacement up.
    pub restart_host: Rc<dyn Fn() -> LocalBoxFuture<'static, Result<RestartHostResult>>>,
    /// `GET /api/agent-host/status`: the supervised host and a pending drain-restart's blockers, per thread
    /// (`AgentHostSupervisor::restart_status`). Without it the route answers 404.
    pub host_status: Option<Rc<dyn Fn() -> AgentHostStatusResponse>>,
    /// §6.3/§6.4, with the adapter id: a refresh that actually changed something raises the coarse `agent.providers.changed` and the client
    /// re-reads. Only `changed: true` broadcasts: a no-op refresh must not wake every client.
    pub on_providers_changed: Rc<dyn Fn(&str)>,
    /// The managed accounts, for the §7.7 auth overlay on every provider snapshot that leaves the daemon: a probe run under the host identity
    /// must not report "sign in again" while a managed account of that family is valid.
    pub managed_accounts: Option<Rc<dyn Fn() -> AgentAccountsResponse>>,
    /// `(session_id, attachment_id)`. §6.3 read-back: the host resolves an attachment id to an absolute path.
    pub attachment_path: Rc<dyn Fn(String, String) -> LocalBoxFuture<'static, Result<Option<String>>>>,
    /// Stream the file at this path to the client (`index.ts` owns the download headers).
    pub send_attachment: Rc<dyn Fn(Reply, String) -> LocalBoxFuture<'static, Result<Payload>>>,
    /// Mints and checks the signed URLs agent pages are framed from (spec 2026-10-14 §2.2).
    pub visual_urls: Rc<dyn VisualUrlSigner>,
    /// `(id, command, body)`: the host accepted an `interrupt` or a `session/stop` for this chat (any caller): the delegate stop cascade
    /// interrupts the chats it delegated to (`DelegateStopCascade::command_accepted`). Must not block. Without it nothing cascades.
    pub on_stop_command: Option<Rc<dyn Fn(&str, DelegateStopCommand, &Value)>>,
    /// `(id, command, body)`: an `interrupt` or `session/stop` for this chat is about to be forwarded: replies stop flowing to it until the
    /// returned callback runs (after the host answered and `on_stop_command` ran), so a turn the stop settles is not woken first
    /// (`DelegateStopCascade::command_requested`). Must not block.
    pub before_stop_command: Option<Rc<dyn Fn(&str, DelegateStopCommand, &Value) -> Rc<dyn Fn()>>>,
    /// `warn` and `error` are used; silent when `None`.
    pub logger: Option<Rc<dyn Logger>>,
}

/// How long an MCP App's request may wait on the host: the host bounds the provider call itself at two minutes; this lets that answer through.
const MCP_APP_PROXY_TIMEOUT_MS: i64 = 130_000;

/// The §6.2 status of every code. Total by construction: a code added to [`AgentChatErrorCode`] without a status here does not compile.
/// `limit_recovery_routes.rs` answers by it too.
pub(crate) fn chat_error_status(code: AgentChatErrorCode) -> i64 {
    match code {
        AgentChatErrorCode::InvalidCommand => 400,
        AgentChatErrorCode::ThreadNotFound | AgentChatErrorCode::ItemNotFound | AgentChatErrorCode::PromptNotFound | AgentChatErrorCode::StreamNotFound => {
            404
        }
        AgentChatErrorCode::CommandIdConflict
        | AgentChatErrorCode::CommandRejected
        | AgentChatErrorCode::CompactionUnavailable
        | AgentChatErrorCode::TurnNotIdle
        | AgentChatErrorCode::ThreadNotOwned
        | AgentChatErrorCode::HostRetiring => 409,
        AgentChatErrorCode::HostUnavailable | AgentChatErrorCode::IndexUnavailable => 503,
    }
}

/// Build a Fastify path pattern from the shared route builders, so the daemon and the client can never drift on a path. The builders
/// percent-encode their arguments (correct for a real id), which turns `:id` into `%3Aid`; decode it back so Fastify sees a parameter.
pub(crate) fn pattern(path: &str) -> String {
    uri::decode_uri_component(path).unwrap_or_else(|_| path.to_owned())
}

/// The signed page route's pattern. The daemon's bearer hook lets exactly this route through (`index.ts`): an iframe cannot send the header,
/// and the route refuses anything its signature does not authorise.
pub static AGENT_VISUAL_ROUTE_PATTERN: LazyLock<String> = LazyLock::new(|| pattern(&agent_chat_routes::visual(":id", ":attachmentId")));

/// Register every §6.2/§6.3 route on both transports. Chat commands do not change daemon security settings, unlike `PUT /api/config/daemon`.
pub fn register_agent_chat_routes(app: &Fastify, deps: AgentChatRouteDeps) {
    todo!()
}
