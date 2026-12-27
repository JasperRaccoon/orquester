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

use self::definitions::{ChatToolDefinitions, build_chat_tool_definitions, known_session_tool_names};
use self::forwarder::{FetchSessionToolsManifest, ForwardSessionToolCall, ManifestAnswer};
use indexmap::{IndexMap, IndexSet};
use mcp_sdk::types::{CallToolResult, Tool};
use orq_agent_host_session_tools_1::agent_host::session_tools::credentials::SessionToolCredentials;
use orq_agent_host_session_tools_1::agent_host::session_tools::endpoint::{
    SessionToolsEndpoint, SessionToolsEndpointOptions, SessionToolsLogger, start_session_tools_endpoint,
};
use orq_agent_host_session_tools_1::agent_host::session_tools::legacy_definitions::{
    LEGACY_SESSION_TOOL_DEFINITIONS, LEGACY_SESSION_TOOL_INSTRUCTIONS,
};
use orq_agent_host_session_tools_1::agent_host::session_tools::mcp_server::SessionToolsListSource;
use orq_agent_host_support_1::agent_host::host_protocol::{SessionToolCallRequest, SessionToolsManifest, SessionToolsRefreshApplied};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AccountHome, AccountHomeKind, AgentAdapterId};
use orq_session_tools_1::session_tools::results::{cancelled_result, error_result};
use rt::abort::{AbortController, AbortSignal};
use rt::time::set_timeout;
use rt::{Deferred, Error, ErrorClass, LocalBoxFuture, Promise, Result, crypto, json, str16};
use serde_json::{Map, Value, json};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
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

/// A manifest's ordering stamp: its sequence within its daemon epoch.
struct Stamp {
    seq: i64,
    epoch: Option<String>,
}
impl Stamp {
    /// What its epoch is filed under.
    fn epoch_key(&self) -> &str {
        self.epoch.as_deref().unwrap_or("")
    }
}

fn stamp_of(seq: Option<i64>, epoch: Option<&String>) -> Option<Rc<Stamp>> {
    seq.map(|seq| Rc::new(Stamp { seq, epoch: epoch.cloned() }))
}

fn launch_key_of(launch: &SessionToolsLaunch) -> String {
    format!("{}\0{}\0{}", launch.agent, launch.home, launch.project)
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

impl PreparedSessionTools {
    fn stamp(&self) -> Option<Rc<Stamp>> {
        stamp_of(self.seq, self.epoch.as_ref())
    }

    /// A copy for `thread_id` as a fallback. A fallback orders nothing: its stamp is the daemon's word on a launch long past (and another
    /// thread's stamp orders THAT thread's refreshes, never this one's).
    fn as_fallback(&self, thread_id: &str) -> Rc<Self> {
        Rc::new(Self {
            thread_id: thread_id.to_owned(),
            seq: None,
            epoch: None,
            source: PreparedSessionToolsSource::Fallback,
            ..self.clone()
        })
    }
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
    let Some(structured) = &result.structured_content else { return vec![] };
    secret_result_keys
        .iter()
        .filter_map(|key| structured.get(key)?.as_str())
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .collect()
}

struct InFlightCall {
    thread_id: String,
    grant_id: Option<String>,
    controller: AbortController,
}

/// What a thread's live session was launched with, and by which grant or live attach.
#[derive(Clone)]
struct LaunchedSession {
    prepared: Rc<PreparedSessionTools>,
    /// The grant it came in on (endpoint providers) or the live attach (Claude).
    owner: String,
    live: Option<LiveSessionToolsListener>,
    /// The launch key (agent, home, project) it launched under.
    launch_key: String,
}

fn key_of(tools: &[Tool], instructions: &str, deny: &[String]) -> String {
    let names: Vec<&str> = tools.iter().map(|tool| tool.name.as_str()).collect();
    crypto::sha256_hex(json::stringify(&json!([names, instructions, deny])))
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

/// A manifest a refresh brought.
struct PushedManifest {
    manifest: SessionToolsManifest,
    /// A waiting launch took it: the refresh then has nothing left to apply.
    adopted: Cell<bool>,
}
impl PushedManifest {
    fn stamp(&self) -> Option<Rc<Stamp>> {
        stamp_of(self.manifest.seq, self.manifest.epoch.as_ref())
    }
}

/// A launch reading its manifest: a manifest pushed for its thread meanwhile, or one another launch of its key read, is delivered here,
/// and wakes it when it waits for its denials.
#[derive(Default)]
struct LaunchMailbox {
    launch_key: String,
    /// The thread was deleted or its turn interrupted: a wait for its denials ends now.
    cancelled: Cell<bool>,
    /// The launch's bound passed.
    expired: Cell<bool>,
    pushed: RefCell<Option<Rc<PushedManifest>>>,
    keyed: RefCell<Option<Rc<PreparedSessionTools>>>,
    waiting: RefCell<Option<Deferred<()>>>,
}
impl LaunchMailbox {
    fn wake(&self) {
        let waiting = self.waiting.borrow().clone();
        if let Some(waiting) = waiting {
            waiting.resolve(());
        }
    }
    async fn wait(&self) {
        let waiting = Deferred::new();
        self.waiting.replace(Some(waiting.clone()));
        waiting.promise().await;
        self.waiting.take();
    }
}

/// Where a launch's list came from, for its stamp.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ReadFrom {
    /// The daemon the host's socket names now: its epoch is the live one.
    Daemon,
    /// A daemon socket no longer current when it answered: no stamp recorded.
    StaleDaemon,
    /// Anything else, a push the launch adopted included.
    Elsewhere,
}

/// What a launch read.
#[derive(Clone)]
struct ReadTools {
    prepared: Rc<PreparedSessionTools>,
    from: ReadFrom,
}
impl From<Rc<PreparedSessionTools>> for ReadTools {
    fn from(prepared: Rc<PreparedSessionTools>) -> Self {
        Self { prepared, from: ReadFrom::Elsewhere }
    }
}

/// The value at `key`, out of the borrow.
fn get<T: Clone>(map: &RefCell<IndexMap<String, T>>, key: &str) -> Option<T> {
    map.borrow().get(key).cloned()
}
/// The old value (a session's listener may own anything) is dropped out of the borrow, as in [`delete`].
fn set<T>(map: &RefCell<IndexMap<String, T>>, key: &str, value: T) {
    let _old = map.borrow_mut().insert(key.to_owned(), value);
}
fn delete<T>(map: &RefCell<IndexMap<String, T>>, key: &str) {
    let _old = map.borrow_mut().shift_remove(key);
}

type EndpointPromise = Promise<Result<Rc<SessionToolsEndpoint>>>;

/// The state of one host.
struct Host {
    options: CreateSessionToolsHostOptions,
    credentials: Rc<SessionToolCredentials>,
    definitions: Promise<Result<Rc<ChatToolDefinitions>>>,
    known_names: Rc<IndexSet<String>>,
    in_flight: RefCell<Vec<Rc<InFlightCall>>>,
    /// The live session of each thread, by what it launched with.
    launched: RefCell<IndexMap<String, LaunchedSession>>,
    /// A newer list a live (non-in-session) session has not taken yet.
    desired: RefCell<IndexMap<String, Rc<PreparedSessionTools>>>,
    /// The launch key of the session each `desired` list was pushed for.
    desired_launch_key: RefCell<IndexMap<String, String>>,
    /// Live sessions that must restart at their next idle point although their key did not move (a live apply the client never
    /// re-listed).
    forced: RefCell<IndexSet<String>>,
    /// A thread whose session is being launched (its manifest read in flight): a refresh waits for it.
    launching: RefCell<IndexMap<String, Promise<()>>>,
    /// The last manifest per launch key, (agent, home, project): the fallback for other threads of that key.
    last_by_launch: RefCell<IndexMap<String, Rc<PreparedSessionTools>>>,
    /// Each thread's own last manifest and the launch key it was read for: the first fallback.
    last_by_thread: RefCell<IndexMap<String, (String, Rc<PreparedSessionTools>)>>,
    /// The newest manifest stamp each thread launched with, applied or CLAIMED: older refreshes are superseded.
    last_seq: RefCell<IndexMap<String, Rc<Stamp>>>,
    /// Daemon epochs some thread has moved on from (host-wide): a daemon that restarted never comes back, so a stamp from a retired
    /// epoch, a push that outlived its daemon, is always stale.
    retired_epochs: RefCell<IndexSet<String>>,
    /// The order this host first took a stamp of each daemon epoch in: epochs are opaque, and in a handover the old daemon's late push
    /// may land after the new daemon's first one, so an epoch first seen EARLIER is the older daemon's, never a newer one. An epoch never
    /// seen counts as newest.
    epoch_order: RefCell<IndexMap<String, i64>>,
    epoch_clock: Cell<i64>,
    /// Threads warned for their current degraded state: warned again only after a good manifest.
    degraded_warned: RefCell<IndexSet<String>>,
    /// Every launch of a thread reading its manifest right now.
    mailboxes: RefCell<IndexMap<String, Vec<Rc<LaunchMailbox>>>>,
    endpoint: RefCell<Option<EndpointPromise>>,
    stopped: Cell<bool>,
}

impl Host {
    fn warn(&self, message: &str, detail: &Value) {
        if let Some(logger) = &self.options.logger {
            logger.warn(message, Some(detail));
        }
    }

    // --- Stamps ---

    fn order_of(&self, stamp: &Stamp) -> i64 {
        self.epoch_order.borrow().get(stamp.epoch_key()).copied().unwrap_or(i64::MAX)
    }

    fn retired(&self, stamp: &Stamp) -> bool {
        self.retired_epochs.borrow().contains(stamp.epoch_key())
    }

    /// `a`'s epoch is a later daemon's than `b`'s.
    fn later_epoch(&self, a: &Stamp, b: &Stamp) -> bool {
        self.retired(b) || self.order_of(a) > self.order_of(b)
    }

    /// True when `stamp` is no newer than the thread's last one: the same daemon epoch and a sequence no higher, an epoch retired
    /// host-wide, or an epoch first seen before the thread's last one's.
    fn is_stale(&self, thread_id: &str, stamp: Option<&Rc<Stamp>>) -> bool {
        let Some(stamp) = stamp else { return false };
        if self.retired(stamp) {
            return true;
        }
        let Some(last) = get(&self.last_seq, thread_id) else { return false };
        if last.epoch != stamp.epoch {
            return !self.later_epoch(stamp, &last);
        }
        stamp.seq <= last.seq
    }

    /// `a` is newer than `b` (a missing `b`, or `b` from an earlier daemon epoch than `a`'s, counts as older).
    fn newer_than(&self, a: Option<Rc<Stamp>>, b: Option<Rc<Stamp>>) -> bool {
        match (a, b) {
            (None, _) => false,
            (Some(_), None) => true,
            (Some(a), Some(b)) if a.epoch != b.epoch => self.later_epoch(&a, &b),
            (Some(a), Some(b)) => a.seq > b.seq,
        }
    }

    fn order_epoch(&self, key: &str) {
        self.epoch_clock.set(self.epoch_clock.get() + 1);
        set(&self.epoch_order, key, self.epoch_clock.get());
    }

    /// Record `stamp` as the thread's newest. Only a LATER epoch than the thread's last one (not stale, so first seen after it, or never
    /// seen) retires that one host-wide.
    fn note_seq(&self, thread_id: &str, stamp: Option<&Rc<Stamp>>, from_pull: bool) {
        let Some(stamp) = stamp else { return };
        let key = stamp.epoch_key();
        let last = get(&self.last_seq, thread_id);
        if from_pull && last.as_ref().and_then(|last| last.epoch.as_ref()) != stamp.epoch.as_ref() {
            // A manifest the host ASKED for comes from the daemon its socket reaches now: that epoch is the newest, whatever a late push of
            // an epoch never seen before made the host believe.
            self.retired_epochs.borrow_mut().shift_remove(key);
            self.order_epoch(key);
        }
        if self.is_stale(thread_id, Some(stamp)) {
            return;
        }
        if !self.epoch_order.borrow().contains_key(key) {
            self.order_epoch(key);
        }
        if let Some(last) = last
            && last.epoch != stamp.epoch
        {
            self.retired_epochs.borrow_mut().insert(last.epoch_key().to_owned());
        }
        set(&self.last_seq, thread_id, stamp.clone());
    }

    // --- Bookkeeping ---

    fn want(&self, thread_id: &str, next: Rc<PreparedSessionTools>) {
        set(&self.desired, thread_id, next);
        match get(&self.launched, thread_id) {
            Some(session) => set(&self.desired_launch_key, thread_id, session.launch_key),
            None => delete(&self.desired_launch_key, thread_id),
        }
    }

    fn unforce(&self, thread_id: &str) {
        self.forced.borrow_mut().shift_remove(thread_id);
    }

    fn abort_where(&self, predicate: impl Fn(&InFlightCall) -> bool) {
        let calls = self.in_flight.borrow().clone();
        for call in calls {
            if predicate(&call) {
                call.controller.abort();
            }
        }
    }

    fn forget(&self, thread_id: &str) {
        delete(&self.launched, thread_id);
        self.unforce(thread_id);
        // `desired` stays: the thread's NEXT launch drops it only when it read that change or a newer one.
    }

    /// The session `owner` stands for ended: unless another took the thread over, it advertises nothing any more.
    fn forget_owned(&self, thread_id: &str, owner: &str) {
        if get(&self.launched, thread_id).is_some_and(|session| session.owner == owner) {
            self.forget(thread_id);
        }
    }

    // --- Lists ---

    async fn build(
        &self,
        thread_id: &str,
        names: &[String],
        instructions: &str,
        deny: &[String],
        source: PreparedSessionToolsSource,
    ) -> PreparedSessionTools {
        let defs = self.definitions.clone().await.ok();
        // A name the host does not know (a daemon newer than this host) is not advertised.
        let tools = names.iter().filter_map(|name| Some(defs.as_ref()?.by_name.get(name)?.entry.clone())).collect();
        prepared_of(thread_id, tools, instructions, deny, source)
    }

    async fn prepare_manifest(&self, thread_id: &str, manifest: &SessionToolsManifest) -> Rc<PreparedSessionTools> {
        let mut prepared =
            self.build(thread_id, &manifest.tools, &manifest.instructions, &manifest.deny, PreparedSessionToolsSource::Manifest).await;
        if manifest.seq.is_some() {
            prepared.seq = manifest.seq;
            prepared.epoch = manifest.epoch.clone();
        }
        Rc::new(prepared)
    }

    /// The daemon could not be asked: the denials last known for this launch key (the thread's own last manifest for it, else another
    /// thread's of the same key: same agent, home and project, so its denials are this config's), warned; `None` when none is known.
    /// Never another key's denials: Codex fails a thread whose config lacks a denied name.
    fn last_known(&self, thread_id: &str, launch_key: &str) -> Option<Rc<PreparedSessionTools>> {
        // The thread's own last manifest first, only for the same launch (an account switch moved it).
        let own = get(&self.last_by_thread, thread_id);
        // A newer list the daemon pushed for this thread's session of the same key (a change pending its restart) comes first: launching
        // with an older one would lose the change.
        let pending = match get(&self.desired_launch_key, thread_id) {
            Some(key) if key == launch_key => get(&self.desired, thread_id),
            _ => None,
        };
        if let Some(pending) = &pending {
            // Adopted: it is this key's last list from now on, so a second fallback keeps it too.
            set(&self.last_by_thread, thread_id, (launch_key.to_owned(), pending.clone()));
            set(&self.last_by_launch, launch_key, pending.clone());
        }
        let source = pending
            .or_else(|| own.filter(|(key, _)| key == launch_key).map(|(_, prepared)| prepared))
            .or_else(|| get(&self.last_by_launch, launch_key))?;
        Some(source.as_fallback(thread_id))
    }

    fn warn_fallback(&self, thread_id: &str) {
        if !self.degraded_warned.borrow_mut().insert(thread_id.to_owned()) {
            return;
        }
        if let Some(on_warning) = &self.options.on_warning {
            on_warning(thread_id, DENIAL_DEGRADED_WARNING);
        }
    }

    // --- Launches ---

    fn mailboxes_of(&self, thread_id: &str) -> Vec<Rc<LaunchMailbox>> {
        get(&self.mailboxes, thread_id).unwrap_or_default()
    }

    fn all_mailboxes(&self) -> Vec<Rc<LaunchMailbox>> {
        self.mailboxes.borrow().values().flatten().cloned().collect()
    }

    /// A refresh for a thread whose launch is reading its manifest: hand it over (the newest wins).
    fn offer_pushed(&self, thread_id: &str, manifest: &Rc<PushedManifest>) {
        // A push older than what the thread already launched with (or from a retired daemon) is no answer.
        if self.is_stale(thread_id, manifest.stamp().as_ref()) {
            return;
        }
        for mailbox in self.mailboxes_of(thread_id) {
            let pushed = mailbox.pushed.borrow().clone();
            if let Some(pushed) = pushed
                && !self.newer_than(manifest.stamp(), pushed.stamp())
            {
                continue;
            }
            mailbox.pushed.replace(Some(manifest.clone()));
            mailbox.wake();
        }
    }

    /// The thread was deleted, or its turn interrupted: a launch waiting for its denials gives up now.
    fn cancel_launch_waits(&self, thread_id: &str) {
        for mailbox in self.mailboxes_of(thread_id) {
            mailbox.cancelled.set(true);
            mailbox.wake();
        }
    }

    /// A launch read a manifest for `launch_key`: the other launches of that key waiting for denials take it.
    fn offer_keyed(&self, launch_key: &str, prepared: &Rc<PreparedSessionTools>) {
        for mailbox in self.all_mailboxes() {
            if mailbox.launch_key != launch_key {
                continue;
            }
            mailbox.keyed.replace(Some(prepared.clone()));
            mailbox.wake();
        }
    }

    /// A manifest this launch read or was handed: what it advertises, recorded as its key's last.
    async fn record_manifest(&self, thread_id: &str, launch_key: &str, manifest: &SessionToolsManifest) -> Rc<PreparedSessionTools> {
        let prepared = self.prepare_manifest(thread_id, manifest).await;
        // A good manifest ends the thread's degraded state: a later fallback is warned again.
        self.degraded_warned.borrow_mut().shift_remove(thread_id);
        set(&self.last_by_launch, launch_key, prepared.clone());
        set(&self.last_by_thread, thread_id, (launch_key.to_owned(), prepared.clone()));
        self.offer_keyed(launch_key, &prepared);
        prepared
    }

    /// No manifest, and no denials known for this launch key: wait (until the launch's bound) for a manifest pushed for the thread or
    /// read by another launch of the key; else refuse the launch.
    async fn await_denials(&self, thread_id: &str, mailbox: &LaunchMailbox) -> Result<Rc<PreparedSessionTools>> {
        loop {
            let pushed = mailbox.pushed.borrow().clone();
            if let Some(pushed) = pushed {
                pushed.adopted.set(true);
                return Ok(self.record_manifest(thread_id, &mailbox.launch_key, &pushed.manifest).await);
            }
            let keyed = mailbox.keyed.borrow().clone();
            if let Some(keyed) = keyed {
                return Ok(keyed.as_fallback(thread_id));
            }
            if mailbox.expired.get() || self.stopped.get() || mailbox.cancelled.get() {
                self.warn(
                    "session tools: no MCP denials known for this launch; the session is not started",
                    &json!({ "threadId": thread_id }),
                );
                return Err(SessionToolsDenialsUnknownError.into());
            }
            mailbox.wait().await;
        }
    }

    async fn read_prepared(self: Rc<Self>, thread_id: String, launch: SessionToolsLaunch) -> Result<ReadTools> {
        let mailbox = Rc::new(LaunchMailbox { launch_key: launch_key_of(&launch), ..LaunchMailbox::default() });
        self.mailboxes.borrow_mut().entry(thread_id.clone()).or_default().push(mailbox.clone());
        // The bound covers the whole read: the daemon's own answer (bounded itself) and the wait.
        let expiring = mailbox.clone();
        let timer = set_timeout(self.options.denials_wait_ms.unwrap_or(DENIALS_WAIT_MS), move || {
            expiring.expired.set(true);
            expiring.wake();
        });
        let read = self.read_answer(&thread_id, &launch, &mailbox).await;
        timer.clear();
        let mut mailboxes = self.mailboxes.borrow_mut();
        if let Some(boxes) = mailboxes.get_mut(&thread_id) {
            boxes.retain(|other| !Rc::ptr_eq(other, &mailbox));
            if boxes.is_empty() {
                mailboxes.shift_remove(&thread_id);
            }
        }
        read
    }

    async fn read_answer(&self, thread_id: &str, launch: &SessionToolsLaunch, mailbox: &LaunchMailbox) -> Result<ReadTools> {
        let launch_key = &mailbox.launch_key;
        let answer = (self.options.manifest)(thread_id).await;
        match answer {
            ManifestAnswer::Manifest { manifest, current } => {
                let prepared = self.record_manifest(thread_id, launch_key, &manifest).await;
                // An answer from a socket that is no longer current is stale: used for this launch, its stamp unrecorded.
                Ok(ReadTools { prepared, from: if current { ReadFrom::Daemon } else { ReadFrom::StaleDaemon } })
            }
            // The old server's list VERBATIM (its schemas are what the old daemon's handlers parse).
            ManifestAnswer::Legacy => Ok(Rc::new(prepared_of(
                thread_id,
                LEGACY_SESSION_TOOL_DEFINITIONS.iter().cloned().collect(),
                LEGACY_SESSION_TOOL_INSTRUCTIONS,
                &[],
                PreparedSessionToolsSource::Legacy,
            ))
            .into()),
            ManifestAnswer::NoThread => Ok(Rc::new(self.build(thread_id, &[], "", &[], PreparedSessionToolsSource::Manifest).await).into()),
            ManifestAnswer::Unavailable => {
                // A refresh that reached this thread while the daemon was asked is the daemon's word.
                if mailbox.pushed.borrow().is_none() {
                    if let Some(known) = self.last_known(thread_id, launch_key) {
                        self.warn(
                            "session tools: no manifest from the daemon; this session uses the denials last known for its launch key",
                            &json!({ "threadId": thread_id }),
                        );
                        self.warn_fallback(thread_id);
                        return Ok(known.into());
                    }
                    self.warn(
                        "session tools: no manifest from the daemon and no denials known for this launch; waiting for them",
                        &json!({ "threadId": thread_id, "agent": launch.agent }),
                    );
                }
                Ok(self.await_denials(thread_id, mailbox).await?.into())
            }
        }
    }

    /// Read and record what a starting session advertises. A refresh landing while the manifest is read waits for the record, then is
    /// judged against what the session really launched with (an equal list is `Unchanged`; an older one `Superseded`; a newer one leaves
    /// it stale).
    async fn launch_with(
        self: &Rc<Self>,
        thread_id: &str,
        launch: SessionToolsLaunch,
        owner: &str,
        live: Option<LiveSessionToolsListener>,
    ) -> Result<Rc<PreparedSessionTools>> {
        let launch_key = launch_key_of(&launch);
        let reading = rt::spawn(self.clone().read_prepared(thread_id.to_owned(), launch));
        let done = Deferred::new();
        set(&self.launching, thread_id, done.promise());
        let prepared = reading.await.map(|read| {
            set(&self.launched, thread_id, LaunchedSession { prepared: read.prepared.clone(), owner: owner.to_owned(), live, launch_key });
            self.note_launch(thread_id, &read);
            read.prepared
        });
        if get(&self.launching, thread_id).is_some_and(|launching| launching.ptr_eq(&done.promise())) {
            delete(&self.launching, thread_id);
        }
        // Only now: a refresh that waited must find the launch recorded.
        done.resolve(());
        prepared
    }

    /// What a launch settles about the thread: the list it still wants, and its newest stamp.
    fn note_launch(&self, thread_id: &str, read: &ReadTools) {
        let prepared = &read.prepared;
        let fallback = prepared.source == PreparedSessionToolsSource::Fallback;
        // A refresh that claimed a NEWER manifest while this read was in flight keeps what it wants, unless this launch could not ask the
        // daemon at all: a restart would only fall back again (restart churn at every idle point); the daemon's next answer or push brings
        // the change.
        let keeps_wanted =
            !fallback && get(&self.desired, thread_id).is_some_and(|wanted| self.newer_than(wanted.stamp(), prepared.stamp()));
        if !keeps_wanted {
            delete(&self.desired, thread_id);
        }
        self.unforce(thread_id);
        if !fallback && read.from != ReadFrom::StaleDaemon {
            self.note_seq(thread_id, prepared.stamp().as_ref(), read.from == ReadFrom::Daemon);
        }
    }

    // --- Refreshes ---

    async fn apply(self: Rc<Self>, thread_id: String, manifest: SessionToolsManifest) -> SessionToolsApplied {
        let thread_id = thread_id.as_str();
        let pushed = Rc::new(PushedManifest { manifest, adopted: Cell::new(false) });
        // A launch reading its manifest right now takes it if the daemon cannot answer it (it waits for its denials); otherwise the refresh
        // is judged against what it launches with.
        self.offer_pushed(thread_id, &pushed);
        if let Some(launching) = get(&self.launching, thread_id) {
            launching.await;
        }
        // The launch launched with this very manifest: nothing is left to apply.
        if pushed.adopted.get() {
            let launched = self.launched.borrow().contains_key(thread_id);
            return if launched { SessionToolsApplied::Unchanged } else { SessionToolsApplied::NextStart };
        }
        // Out of order (a settings refresh and an approval racing): never roll a list back. The stamp is CLAIMED before any await, so an
        // older refresh queued behind this one is superseded however their awaits interleave.
        let stamp = pushed.stamp();
        if self.is_stale(thread_id, stamp.as_ref()) {
            return SessionToolsApplied::Superseded;
        }
        self.note_seq(thread_id, stamp.as_ref(), false);
        let claimed = get(&self.last_seq, thread_id);
        let overtaken = || {
            stamp.is_some()
                && match (get(&self.last_seq, thread_id), &claimed) {
                    (Some(now), Some(claimed)) => !Rc::ptr_eq(&now, claimed),
                    (now, claimed) => now.is_some() || claimed.is_some(),
                }
        };
        let next = self.prepare_manifest(thread_id, &pushed.manifest).await;
        if overtaken() {
            return SessionToolsApplied::Superseded;
        }
        // The daemon answers again: the thread's degraded state is over.
        self.degraded_warned.borrow_mut().shift_remove(thread_id);
        let Some(session) = get(&self.launched, thread_id) else { return SessionToolsApplied::NextStart };
        if session.prepared.key == next.key && !self.forced.borrow().contains(thread_id) {
            delete(&self.desired, thread_id);
            return SessionToolsApplied::Unchanged;
        }
        // In-session: the tool list (and the bookkeeping of the block) change live; the denials ride the launch, so a change of them waits
        // for the restart.
        let same_deny = session.prepared.deny.join("\0") == next.deny.join("\0");
        let live = match &session.live {
            Some(live) if same_deny => live.clone(),
            _ => {
                self.want(thread_id, next);
                return SessionToolsApplied::NextIdle;
            }
        };
        set(&self.launched, thread_id, LaunchedSession { prepared: next.clone(), ..session.clone() });
        delete(&self.desired, thread_id);
        let relisted = live(next.clone()).await.unwrap_or_else(|error| {
            self.warn(
                "session tools: a live session could not take its new list",
                &json!({ "threadId": thread_id, "error": error.to_string() }),
            );
            false
        });
        let Some(now) = get(&self.launched, thread_id) else { return SessionToolsApplied::NextStart };
        if now.owner != session.owner {
            // The session relaunched while the client was being told: it read its own manifest.
            if now.prepared.key == next.key {
                return SessionToolsApplied::Unchanged;
            }
            if let (Some(stamp), Some(relaunched)) = (&stamp, now.prepared.stamp())
                && relaunched.epoch == stamp.epoch
                && relaunched.seq >= stamp.seq
            {
                // The relaunch read this change or a newer one: nothing of this refresh is owed.
                return SessionToolsApplied::Superseded;
            }
            self.want(thread_id, next);
            return SessionToolsApplied::NextIdle;
        }
        if overtaken() {
            return SessionToolsApplied::Superseded;
        }
        if relisted {
            self.unforce(thread_id);
            return SessionToolsApplied::Live;
        }
        // The client did not re-list in time: the list is served, but only a restart is certain.
        self.forced.borrow_mut().insert(thread_id.to_owned());
        SessionToolsApplied::NextIdle
    }

    // --- Calls ---

    async fn run(self: Rc<Self>, input: SessionToolsCallInput, grant_id: Option<String>) -> CallToolResult {
        let SessionToolsCallInput { thread_id, name, arguments, call_id, signal } = input;
        if !self.known_names.contains(&name) {
            return error_result("TOOL_NOT_FOUND", &format!("Session tool {} not found.", str16::slice(&name, 0, 100)));
        }
        if signal.as_ref().is_some_and(AbortSignal::aborted) {
            return cancelled_result();
        }
        let controller = AbortController::new();
        let listener = signal.as_ref().map(|signal| {
            let controller = controller.clone();
            signal.on_abort(move |_| controller.abort())
        });
        let entry = Rc::new(InFlightCall { thread_id: thread_id.clone(), grant_id, controller: controller.clone() });
        self.in_flight.borrow_mut().push(entry.clone());
        let request = SessionToolCallRequest {
            thread_id: thread_id.clone(),
            call_id: call_id.unwrap_or_else(|| format!("call-{}", crypto::random_uuid())),
            name: name.clone(),
            arguments: Some(arguments),
        };
        let result = (self.options.forward)(request, controller.signal()).await;
        let defs = self.definitions.clone().await.ok();
        let secrets = match defs.as_ref().and_then(|defs| defs.by_name.get(&name)) {
            Some(tool) => secret_values_of(&tool.secret_result_keys, &result),
            None => vec![],
        };
        if !secrets.is_empty()
            && let Some(on_secret_values) = &self.options.on_secret_values
        {
            on_secret_values(&thread_id, &secrets);
        }
        self.in_flight.borrow_mut().retain(|call| !Rc::ptr_eq(call, &entry));
        if let (Some(signal), Some(listener)) = (signal, listener) {
            signal.off(listener);
        }
        result
    }

    fn list_source(self: &Rc<Self>, thread_id: &str) -> Rc<dyn SessionToolsListSource> {
        Rc::new(ThreadList { host: self.clone(), thread_id: thread_id.to_owned() })
    }

    // --- The endpoint ---

    fn ensure_endpoint(self: &Rc<Self>) -> EndpointPromise {
        if let Some(endpoint) = self.endpoint.borrow().clone() {
            return endpoint;
        }
        let (listing, calling) = (self.clone(), self.clone());
        let options = SessionToolsEndpointOptions {
            credentials: self.credentials.clone(),
            list_for: Rc::new(move |scope| listing.list_source(&scope.thread_id)),
            invoke: Rc::new(move |scope, invocation| {
                let input = SessionToolsCallInput {
                    thread_id: scope.thread_id,
                    name: invocation.name,
                    arguments: invocation.arguments,
                    call_id: invocation.call_id,
                    signal: Some(invocation.signal),
                };
                let result = rt::spawn(calling.clone().run(input, Some(scope.grant_id)));
                Box::pin(async move { Ok(result.await) })
            }),
            logger: self.options.logger.clone(),
        };
        let host = self.clone();
        let starting = rt::spawn(async move {
            let started = start_session_tools_endpoint(options).await;
            if started.is_err() {
                // A failed bind is retried by the next issue rather than cached.
                host.endpoint.take();
            }
            started
        });
        if !matches!(starting.peek(), Some(Err(_))) {
            self.endpoint.replace(Some(starting.clone()));
        }
        starting
    }

    async fn issue(self: Rc<Self>, thread_id: String, launch: SessionToolsLaunch) -> Result<SessionToolsGrant> {
        if self.stopped.get() {
            return Err(Error::new("session tools: the host is stopping"));
        }
        let endpoint = self.ensure_endpoint().await?;
        // Issue first (it revokes the thread's earlier grant, ending that session's list), then read and record what this session
        // advertises.
        let issued = self.credentials.issue(&thread_id);
        let grant_id = issued.grant_id;
        let prepared = match self.launch_with(&thread_id, launch, &grant_id, None).await {
            Ok(prepared) => prepared,
            Err(error) => {
                // No session starts on it (its denials are unknown): the credential dies here.
                self.credentials.revoke_grant(&grant_id);
                return Err(error);
            }
        };
        Ok(SessionToolsGrant {
            thread_id,
            url: endpoint.url.clone(),
            denied_url: endpoint.denied_url.clone(),
            authorization: format!("Bearer {}", issued.token),
            token: issued.token,
            prepared,
            revoke: Rc::new(move || self.credentials.revoke_grant(&grant_id)),
        })
    }

    async fn stop(self: Rc<Self>) {
        self.stopped.set(true);
        // A launch waiting for its denials gives up now.
        for mailbox in self.all_mailboxes() {
            mailbox.wake();
        }
        self.credentials.revoke_all();
        self.abort_where(|_| true);
        self.launched.take();
        self.desired.borrow_mut().clear();
        self.desired_launch_key.borrow_mut().clear();
        self.forced.borrow_mut().clear();
        self.last_by_launch.borrow_mut().clear();
        self.last_by_thread.borrow_mut().clear();
        self.degraded_warned.borrow_mut().clear();
        self.last_seq.borrow_mut().clear();
        self.retired_epochs.borrow_mut().clear();
        let open = self.endpoint.take();
        if let Some(open) = open
            && let Ok(endpoint) = open.await
        {
            endpoint.close().await;
        }
    }
}

/// What a session advertises, keyed.
fn prepared_of(thread_id: &str, tools: Rc<[Tool]>, instructions: &str, deny: &[String], source: PreparedSessionToolsSource) -> PreparedSessionTools {
    PreparedSessionTools {
        thread_id: thread_id.to_owned(),
        names: tools.iter().map(|tool| tool.name.clone()).collect(),
        key: key_of(&tools, instructions, deny),
        tools,
        instructions: instructions.to_owned(),
        deny: deny.to_vec(),
        seq: None,
        epoch: None,
        source,
    }
}

/// [`SessionToolsHost::list_source`].
struct ThreadList {
    host: Rc<Host>,
    thread_id: String,
}
impl SessionToolsListSource for ThreadList {
    fn list(&self) -> Rc<[Tool]> {
        get(&self.host.launched, &self.thread_id).map_or_else(|| Rc::new([]) as Rc<[Tool]>, |session| session.prepared.tools.clone())
    }
    fn accepts(&self, name: &str) -> bool {
        self.host.known_names.contains(name)
    }
}

impl SessionToolsHost for Rc<Host> {
    fn known_names(&self) -> Rc<IndexSet<String>> {
        self.known_names.clone()
    }
    fn prepare(&self, thread_id: &str, launch: SessionToolsLaunch) -> Promise<Result<Rc<PreparedSessionTools>>> {
        let reading = self.clone().read_prepared(thread_id.to_owned(), launch);
        rt::spawn(async move { Ok(reading.await?.prepared) })
    }
    fn launch_in_process(
        &self,
        thread_id: &str,
        launch: SessionToolsLaunch,
        listener: LiveSessionToolsListener,
    ) -> Promise<Result<InProcessSessionTools>> {
        let (host, thread_id) = (self.clone(), thread_id.to_owned());
        rt::spawn(async move {
            let owner = format!("in-process-{}", crypto::random_uuid());
            let prepared = host.launch_with(&thread_id, launch, &owner, Some(listener)).await?;
            Ok(InProcessSessionTools { prepared, release: Rc::new(move || host.forget_owned(&thread_id, &owner)) })
        })
    }
    fn current(&self, thread_id: &str) -> Option<Rc<PreparedSessionTools>> {
        get(&self.launched, thread_id).map(|session| session.prepared)
    }
    fn list_source(&self, thread_id: &str) -> Rc<dyn SessionToolsListSource> {
        Host::list_source(self, thread_id)
    }
    fn apply_manifest(&self, thread_id: &str, manifest: SessionToolsManifest) -> Promise<SessionToolsApplied> {
        rt::spawn(self.clone().apply(thread_id.to_owned(), manifest))
    }
    fn needs_restart(&self, thread_id: &str) -> bool {
        let Some(have) = self.current(thread_id) else { return false };
        self.forced.borrow().contains(thread_id) || get(&self.desired, thread_id).is_some_and(|want| want.key != have.key)
    }
    fn call(&self, input: SessionToolsCallInput) -> Promise<CallToolResult> {
        rt::spawn(self.clone().run(input, None))
    }
    fn issue(&self, thread_id: &str, launch: SessionToolsLaunch) -> Promise<Result<SessionToolsGrant>> {
        rt::spawn(Host::issue(self.clone(), thread_id.to_owned(), launch))
    }
    fn denied_url(&self) -> Promise<Option<String>> {
        if self.stopped.get() {
            return Promise::resolved(None);
        }
        let endpoint = self.ensure_endpoint();
        rt::spawn(async move { Some(endpoint.await.ok()?.denied_url.clone()) })
    }
    fn abort_thread_calls(&self, thread_id: &str) {
        self.abort_where(|call| call.thread_id == thread_id);
        self.cancel_launch_waits(thread_id);
    }
    fn forget_thread(&self, thread_id: &str) {
        self.cancel_launch_waits(thread_id);
        self.degraded_warned.borrow_mut().shift_remove(thread_id);
        delete(&self.desired_launch_key, thread_id);
        delete(&self.last_by_thread, thread_id);
        delete(&self.last_seq, thread_id);
        delete(&self.desired, thread_id);
        self.unforce(thread_id);
    }
    fn stop(&self) -> Promise<()> {
        rt::spawn(Host::stop(self.clone()))
    }
}

/// The one service of a host process. Its state lives behind the returned `Rc`; the endpoint starts with the first credential issued.
pub fn create_session_tools_host(options: CreateSessionToolsHostOptions) -> Rc<dyn SessionToolsHost> {
    let definitions = options.definitions.clone().unwrap_or_else(|| rt::spawn(build_chat_tool_definitions(None)));
    if let Some(logger) = options.logger.clone() {
        let definitions = definitions.clone();
        rt::spawn(async move {
            if let Err(error) = definitions.await {
                logger.warn("session tools: the catalog could not be serialised", Some(&json!({ "error": error.to_string() })));
            }
        })
        .detach();
    }
    let known_names = options.known_names.clone().unwrap_or_else(|| known_session_tool_names(None));
    let host = Rc::new(Host {
        options,
        credentials: Rc::new(SessionToolCredentials::new()),
        definitions,
        known_names,
        in_flight: RefCell::default(),
        launched: RefCell::default(),
        desired: RefCell::default(),
        desired_launch_key: RefCell::default(),
        forced: RefCell::default(),
        launching: RefCell::default(),
        last_by_launch: RefCell::default(),
        last_by_thread: RefCell::default(),
        last_seq: RefCell::default(),
        retired_epochs: RefCell::default(),
        epoch_order: RefCell::default(),
        epoch_clock: Cell::new(0),
        degraded_warned: RefCell::default(),
        mailboxes: RefCell::default(),
        endpoint: RefCell::default(),
        stopped: Cell::new(false),
    });
    let revoked = Rc::downgrade(&host);
    let _ = host.credentials.on_revoke(move |scope| {
        let Some(host) = revoked.upgrade() else { return };
        host.abort_where(|call| call.grant_id.as_ref() == Some(&scope.grant_id));
        // The session that grant served has ended: it advertises nothing any more.
        host.forget_owned(&scope.thread_id, &scope.grant_id);
    });
    Rc::new(host)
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
    let Some(host) = context.session_tools() else { return Ok(SessionToolsLaunchResult::default()) };
    let error = match host.issue(thread_id, launch.clone()).await {
        Ok(grant) => {
            let (prepared, denied_url) = (Some(grant.prepared.clone()), Some(grant.denied_url.clone()));
            return Ok(SessionToolsLaunchResult { grant: Some(grant), prepared, denied_url });
        }
        Err(error) => error,
    };
    // Unknown denials refuse the session itself (§12.1), never only its tools.
    if is_session_tools_denials_unknown(&error) {
        return Err(error);
    }
    context.warn(
        "session tools: no credential for this session; it runs without them (its MCP denials still apply)",
        Some(&json!({ "threadId": thread_id, "error": error.message() })),
    );
    let prepared = match host.prepare(thread_id, launch.clone()).await {
        Ok(prepared) => Some(prepared),
        Err(failure) if is_session_tools_denials_unknown(&failure) => return Err(failure),
        Err(_) => None,
    };
    Ok(SessionToolsLaunchResult { grant: None, prepared, denied_url: host.denied_url().await })
}

#[cfg(test)]
#[path = "mod_test.rs"]
mod mod_test;
