//! Port of apps/daemon/src/agent-host/session-tools/index.ts
//!
//! Session tools, the host's half (design `2026-10-14-agent-visuals-and-session-tools-design.md` §1; unified MCP design 2026-10-15
//! §9.4, §12.1, §14.1).
//!
//! One [`SessionToolsHost`] per host process, handed to every adapter as `AdapterContext.session_tools`. It advertises a PER-THREAD
//! list: at every provider-session start the adapter asks [`SessionToolsHost::prepare`] (or [`issue_session_tools_grant`]), which
//! reads the thread's manifest from the daemon (`{tools, instructions, deny}`) and filters the static catalog (`definitions.rs`) by
//! it, or, from a daemon that predates the manifest route, the frozen legacy definitions (`legacy_definitions.rs`) its old handlers
//! match. It files every call under its thread, forwards it to the daemon (`forwarder.rs`) and aborts it when the provider cancels
//! it, the turn is interrupted, or the credential it came in on is revoked. Handlers never run here.
//!
//! A changed manifest the daemon pushes (`agent_host_routes` `session_tools_refresh`) is applied in-session where the provider
//! re-lists on `tools/list_changed` (Claude's in-process server, [`SessionToolsHost::launch_in_process`]); any other live session is
//! marked stale and the orchestrator restarts it with resume at its next idle point ([`SessionToolsHost::needs_restart`]).
//!
//! When the daemon cannot be asked (down, restarting, or it cannot read the daemon-pointing MCP servers: 503), a session launches
//! with a FALLBACK keyed by (agent, account home, project): the thread's own last manifest for that key, else that key's last
//! manifest of another thread, logged and surfaced on the thread as a warning (`on_warning`), never another home's denials (Codex
//! refuses a thread whose config names a server it does not have). With neither, the denials are UNKNOWN and the session never
//! launches without them (§12.1): the launch waits, bounded by [`DENIALS_WAIT_MS`] from its start, for a manifest (one the daemon
//! pushes for the thread through `apply_manifest`, which it sends to a thread it refused once its read succeeds, or one another
//! launch of the same key reads) and otherwise fails with the retryable [`SessionToolsDenialsUnknownError`] (a "turn start failed"
//! row; the next message retries).
//!
//! Per provider (§1.2):
//! - Claude: an in-process SDK server bound to the thread at launch (`adapters/claude/session_tools.rs`) → [`SessionToolsHost::call`].
//! - Codex, Grok, OpenCode: [`SessionToolsHost::issue`] a credential per provider session; the provider reaches the loopback endpoint
//!   (`endpoint.rs`) with it, and the adapter revokes it when the session ends.
pub mod definitions;
pub mod forwarder;
pub mod mention_hint;

use self::definitions::ChatToolDefinitions;
use self::forwarder::{FetchSessionToolsManifest, ForwardSessionToolCall};
use indexmap::IndexSet;
use mcp_sdk::types::{CallToolResult, Tool};
use orq_agent_host_session_tools_1::agent_host::session_tools::endpoint::SessionToolsLogger;
use orq_agent_host_session_tools_1::agent_host::session_tools::mcp_server::SessionToolsListSource;
use orq_agent_host_support_1::agent_host::host_protocol::{SessionToolsManifest, SessionToolsRefreshApplied};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AccountHome, AccountHomeKind, AgentAdapterId};
use rt::abort::AbortSignal;
use rt::{ErrorClass, LocalBoxFuture, Promise, Result};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::rc::Rc;

pub use self::forwarder::{create_daemon_forwarder, create_daemon_manifest_client};

/// Where a provider session runs: what its fallback is keyed on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionToolsLaunch {
    pub agent: AgentAdapterId,
    /// `"system"` or the managed account id (the daemon's manifest key for the home).
    pub home: String,
    /// The thread's project root (else its cwd).
    pub project: String,
}

/// `"system"` or the account id of a resolved account home.
pub fn launch_home_key(home: &AccountHome) -> String {
    match &home.account_id {
        Some(id) if home.kind == AccountHomeKind::Account && !id.is_empty() => id.clone(),
        _ => "system".to_owned(),
    }
}

rt::string_enum! {
    /// [`PreparedSessionTools::source`].
    pub enum PreparedSessionToolsSource {
        /// The daemon's.
        Manifest = "manifest",
        /// The frozen old definitions (a daemon without the route).
        Legacy = "legacy",
        /// The daemon could not be asked: the last list read for this launch key.
        Fallback = "fallback",
    }
}

/// What ONE provider session of a thread advertises. Shared as `Rc<PreparedSessionTools>` and never changed.
#[derive(Clone, Debug)]
pub struct PreparedSessionTools {
    pub thread_id: String,
    /// `tools/list`, in catalog order.
    pub tools: Rc<[Tool]>,
    pub names: IndexSet<String>,
    /// The "Orquester" instruction block; "" for none.
    pub instructions: String,
    /// MCP server names to deny in this chat (§12.1), as its CLI's config names them.
    pub deny: Vec<String>,
    /// Equal for equal lists, instructions and denials: a session restarts only when it moved.
    pub key: String,
    /// The daemon's manifest sequence (`SessionToolsManifest::seq`), when it sent one.
    pub seq: Option<i64>,
    /// The daemon's boot epoch (`SessionToolsManifest::epoch`), when it sent one.
    pub epoch: Option<String>,
    pub source: PreparedSessionToolsSource,
}

/// One provider session's way in: what an adapter hands its provider, and its own revoke. A clone is the same grant. No `Debug`: the
/// token must not reach a log.
#[derive(Clone)]
pub struct SessionToolsGrant {
    pub thread_id: String,
    /// `http://127.0.0.1:<port>/mcp`.
    pub url: String,
    /// `http://127.0.0.1:<port>/mcp/denied`: the inert server a denied name is shadowed with (Grok).
    pub denied_url: String,
    /// The raw credential. Goes to the provider through child env or a protocol frame only: never argv, a log line, or a file.
    pub token: String,
    /// `Bearer <token>`.
    pub authorization: String,
    /// What this session advertises (the manifest it launched with).
    pub prepared: Rc<PreparedSessionTools>,
    /// What [`Self::revoke`] runs.
    pub revoke: Rc<dyn Fn()>,
}

impl SessionToolsGrant {
    /// Revoke it, aborting every call made with it. Idempotent.
    pub fn revoke(&self) {
        (self.revoke)();
    }
}

/// What an endpoint provider's session starts with: its grant when one was issued, its denials ALWAYS.
#[derive(Clone, Default)]
pub struct SessionToolsLaunchResult {
    /// Absent when no credential could be issued (the session runs without Orquester's tools).
    pub grant: Option<SessionToolsGrant>,
    /// The thread's list and denials, present even without a grant (§12.1 never fails open).
    pub prepared: Option<Rc<PreparedSessionTools>>,
    /// The inert endpoint for shadows, when the endpoint is up (Grok falls back to an unreachable one).
    pub denied_url: Option<String>,
}

/// One call, as an in-process server hands it over.
#[derive(Clone)]
pub struct SessionToolsCallInput {
    pub thread_id: String,
    pub name: String,
    pub arguments: Value,
    /// `None`: the host makes one up.
    pub call_id: Option<String>,
    pub signal: Option<AbortSignal>,
}

/// What a refresh did (`SessionToolsRefreshResponse::applied`).
pub type SessionToolsApplied = SessionToolsRefreshApplied;

/// A live session that takes a new list in-session (Claude): told the new list, it tells its client and answers true once the client
/// re-listed (bounded), false when it did not in time. An error is logged and counts as false.
pub type LiveSessionToolsListener = Rc<dyn Fn(Rc<PreparedSessionTools>) -> LocalBoxFuture<'static, Result<bool>>>;

/// [`SessionToolsHost::launch_in_process`]'s answer.
#[derive(Clone)]
pub struct InProcessSessionTools {
    pub prepared: Rc<PreparedSessionTools>,
    /// What [`Self::release`] runs.
    pub release: Rc<dyn Fn()>,
}

impl InProcessSessionTools {
    /// The session ended: it advertises nothing any more. Idempotent.
    pub fn release(&self) {
        (self.release)();
    }
}

/// The host's session-tool service, used as `Rc<dyn SessionToolsHost>`.
///
/// The asynchronous methods return a [`Promise`]: as in TS the work has started, and done everything before its first wait, when the
/// method returns, and it runs to its end whether or not the promise is awaited.
pub trait SessionToolsHost {
    /// Every name this host may advertise (catalog ∪ legacy): the provenance marker of rows.
    fn known_names(&self) -> Rc<IndexSet<String>>;
    /// Read the thread's manifest (nothing recorded: a look). Fails with [`SessionToolsDenialsUnknownError`].
    fn prepare(&self, thread_id: &str, launch: SessionToolsLaunch) -> Promise<Result<Rc<PreparedSessionTools>>>;
    /// An in-process session starts (Claude): read the thread's manifest and record it as what the session advertises, with
    /// `listener` told every new list [`Self::apply_manifest`] hands over in-session (it answers `Live` once the client re-listed).
    /// `release` when the session ends. Fails with [`SessionToolsDenialsUnknownError`].
    fn launch_in_process(
        &self,
        thread_id: &str,
        launch: SessionToolsLaunch,
        listener: LiveSessionToolsListener,
    ) -> Promise<Result<InProcessSessionTools>>;
    /// What the thread's live session advertises now, or `None` without one.
    fn current(&self, thread_id: &str) -> Option<Rc<PreparedSessionTools>>;
    /// The thread's current list as an MCP server reads it, per request.
    fn list_source(&self, thread_id: &str) -> Rc<dyn SessionToolsListSource>;
    /// A refresh from the daemon (`agent_host_routes` `session_tools_refresh`).
    fn apply_manifest(&self, thread_id: &str, manifest: SessionToolsManifest) -> Promise<SessionToolsApplied>;
    /// The live session advertises another list than the thread's: restart it at its next idle point.
    fn needs_restart(&self, thread_id: &str) -> bool;
    /// Run one call as `thread_id`: Claude's in-process path, and the endpoint's. Never fails.
    fn call(&self, input: SessionToolsCallInput) -> Promise<CallToolResult>;
    /// Issue a credential for one provider session of `thread_id`, revoking the thread's earlier ones. Fails with
    /// [`SessionToolsDenialsUnknownError`], or when the endpoint could not bind or the host is stopping.
    fn issue(&self, thread_id: &str, launch: SessionToolsLaunch) -> Promise<Result<SessionToolsGrant>>;
    /// The inert endpoint's URL, when the endpoint is (or can be) up; `None` otherwise. Never fails.
    fn denied_url(&self) -> Promise<Option<String>>;
    /// Abort every call `thread_id` has in flight (its turn was interrupted).
    fn abort_thread_calls(&self, thread_id: &str);
    /// The thread was deleted: drop its fallbacks and sequence bookkeeping.
    fn forget_thread(&self, thread_id: &str);
    /// Revoke everything and close the endpoint (the host's teardown).
    fn stop(&self) -> Promise<()>;
}

/// What [`create_session_tools_host`] is built from.
#[derive(Clone)]
pub struct CreateSessionToolsHostOptions {
    pub forward: ForwardSessionToolCall,
    /// The daemon's manifest for a thread ([`create_daemon_manifest_client`]).
    pub manifest: FetchSessionToolsManifest,
    /// The advertised definitions, `rt::spawn(build_chat_tool_definitions(…))` (default: the static catalog's chat tools + the legacy
    /// ones). A failed build is logged and answers every prepare with no tools.
    pub definitions: Option<Promise<Result<Rc<ChatToolDefinitions>>>>,
    /// Every name a call may name (default: the static catalog's chat names + the legacy ones).
    pub known_names: Option<Rc<IndexSet<String>>>,
    pub logger: Option<Rc<dyn SessionToolsLogger>>,
    /// `(thread_id, message)`: a thread's session starts degraded (no manifest: the last denials known for its launch key), surfaced on
    /// the thread (a `runtime.warning` row, `main.rs`).
    pub on_warning: Option<Rc<dyn Fn(&str, &str)>>,
    /// Overrides [`DENIALS_WAIT_MS`] (tests).
    pub denials_wait_ms: Option<i64>,
    /// `(thread_id, values)`: handed the secret values a tool's result carries (its definition's `secret_result_keys`) BEFORE the
    /// result goes back to the provider, so the host can mask them in everything of the thread it persists (`secret_redaction.rs`).
    pub on_secret_values: Option<Rc<dyn Fn(&str, &[String])>>,
}

impl CreateSessionToolsHostOptions {
    /// `{ forward, manifest }`: every default.
    pub fn new(forward: ForwardSessionToolCall, manifest: FetchSessionToolsManifest) -> Self {
        Self {
            forward,
            manifest,
            definitions: None,
            known_names: None,
            logger: None,
            on_warning: None,
            denials_wait_ms: None,
            on_secret_values: None,
        }
    }
}

/// The non-empty string values at a tool's `secret_result_keys` in a result's `structured_content`. `&[]` for an unknown tool.
pub fn secret_values_of(secret_result_keys: &[String], result: &CallToolResult) -> Vec<String> {
    todo!()
}

/// The warning a fallback launch is surfaced with: the denials are the last ones read, not fresh.
pub const DENIAL_DEGRADED_WARNING: &str = "Orquester could not check which MCP servers point at it just now, so this chat's session started with the MCP servers it last denied for this agent, account and project. A server added since is denied once Orquester answers (the session restarts at its next idle point after a change).";

/// The longest a launch whose denials are unknown waits for a manifest, from its start.
pub const DENIALS_WAIT_MS: i64 = 15_000;

/// What a launch refused for unknown denials says: a retry helps when the check was only late (the daemon starting, a slow read), and
/// the daemon's log names a check that keeps failing.
pub const DENIALS_UNKNOWN_MESSAGE: &str = "Orquester could not check your MCP servers yet, so this chat's session did not start (it never runs without denying the ones that point at Orquester). Send your message again in a moment; if this keeps happening, the daemon's log says why the check fails.";

/// A launch whose MCP denials are unknown (no manifest, and none known for its agent, account home and project) after
/// [`DENIALS_WAIT_MS`]: the session is not started. Retryable: the next message starts it once the daemon answers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SessionToolsDenialsUnknownError;

impl SessionToolsDenialsUnknownError {
    pub const CODE: &'static str = "SESSION_TOOLS_DENIALS_UNKNOWN";

    /// `error.retryable`: always.
    pub const fn retryable(&self) -> bool {
        true
    }
}

impl ErrorClass for SessionToolsDenialsUnknownError {
    fn name(&self) -> Cow<'static, str> {
        "SessionToolsDenialsUnknownError".into()
    }
    fn message(&self) -> String {
        DENIALS_UNKNOWN_MESSAGE.to_owned()
    }
    fn code(&self) -> Option<String> {
        Some(Self::CODE.to_owned())
    }
    fn props(&self) -> Map<String, Value> {
        Map::from_iter([("retryable".to_owned(), Value::Bool(true))])
    }
}

pub fn is_session_tools_denials_unknown(error: &rt::Error) -> bool {
    error.downcast_ref::<SessionToolsDenialsUnknownError>().is_some()
}

/// The one service of a host process. Its state lives behind the returned `Rc`; the endpoint starts with the first credential issued.
pub fn create_session_tools_host(options: CreateSessionToolsHostOptions) -> Rc<dyn SessionToolsHost> {
    todo!()
}

/// What [`issue_session_tools_grant`] reads of an adapter's context: TS's `{ sessionTools?, logger: { warn } }`. `AdapterContext`
/// implements it.
pub trait SessionToolsGrantContext {
    /// `context.sessionTools`.
    fn session_tools(&self) -> Option<Rc<dyn SessionToolsHost>>;
    /// `context.logger.warn(message, detail)`.
    fn warn(&self, message: &str, detail: Option<&Value>);
}

/// An endpoint provider's way into its session: the context's service issues a grant, and a failure (the endpoint could not bind, the
/// host is stopping) costs the session its TOOLS, logged, never its start, and never its DENIALS: the thread's list and denials are
/// still read and handed back (§12.1 does not fail open). Denials that stay unknown ([`SessionToolsDenialsUnknownError`]) are the only
/// error: the session does not start. `prepared: None` without session tools.
pub async fn issue_session_tools_grant(
    context: &dyn SessionToolsGrantContext,
    thread_id: &str,
    launch: &SessionToolsLaunch,
) -> Result<SessionToolsLaunchResult> {
    todo!()
}
