//! Port of apps/daemon/src/session-tools/session-tools-refresh.ts
//!
//! The chat transport's daemon half of session-tool manifests (unified MCP design 2026-10-15 §9.4, §12.1):
//!
//! - **The manifest route** (`daemon_routes_for_host::SESSION_TOOLS_MANIFEST`, socket-only, the agent host's bearer): `{tools, instructions, deny}`
//!   for one provider session of a thread, built from the thread's tab, the workflow-owned trait (owner + lineage walk) and the daemon-pointing MCP
//!   servers (`GET /api/agent-profile/daemon-mcp-servers`; none until it answers). Every chat tool is advertised to every chat (no always-Admin one to
//!   a workflow-owned chat).
//! - **Push** (`agent_host_routes::session_tools_refresh`): a chat whose launch manifest was refused (503, its denials unknown) gets its manifest
//!   pushed once a daemon-pointing read succeeds (the host's launch waiting for its denials takes it), and [`SessionToolsRefresher::refresh`] pushes
//!   one chat's, or every open chat's ([`REFRESH_CONCURRENCY`] at a time), manifest. The host applies it in-session where the provider re-lists on
//!   `tools/list_changed` (Claude) and otherwise marks the live session stale (restart with resume at its next idle point, never under a running
//!   turn); an equal list is `unchanged`.
use fastify::Fastify;
use indexmap::IndexMap;
use orq_agent_host_support_1::agent_host::host_protocol::{
    SessionToolsManifest, SessionToolsManifestPurpose, SessionToolsRefreshApplied, SessionToolsRefreshResponse,
};
use orq_api_5::api_pkg::DaemonPointingServer;
use orq_config_3::config_pkg::AgentAdapterId;
use orq_contracts_1::mcp::daemon_api_contract::DaemonApi;
use orq_knowledge_1::knowledge::visibility::KnowledgeForSession;
use orq_mcp_catalog_1::mcp::catalog::contract::{AnyOrquesterTool, NowFn};
use rt::console::Logger;
use rt::{LocalBoxFuture, Promise, Result};
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// How long a read of the daemon-pointing servers is reused (the read walks every account home).
pub const DAEMON_POINTING_CACHE_MS: i64 = 30_000;

/// Chats refreshed at once by [`SessionToolsRefresher::refresh`] of every open chat.
const REFRESH_CONCURRENCY: usize = 4;

/// How long the daemon-pointing read may take before the last good list (or "unavailable") answers. With [`MANIFEST_SESSIONS_READ_TIMEOUT_MS`] it
/// bounds a manifest well below the host's own bound on asking for it (`MANIFEST_TIMEOUT_MS`, 10 s), so the host never gives up on an answer the
/// daemon is about to give.
const DAEMON_POINTING_READ_TIMEOUT_MS: i64 = 4_000;

/// How long the session list read for the workflow-owned trait may take before it counts as owned.
const MANIFEST_SESSIONS_READ_TIMEOUT_MS: i64 = 3_000;

/// How long the Knowledge Graph read of a chat may take before the manifest treats the plugin as off.
pub const KNOWLEDGE_INFO_TIMEOUT_MS: i64 = 2_000;

/// At most this many per-chat-cwd reads are cached (the all-projects read is always kept).
const MAX_POINTING_SCOPES: usize = 32;

/// How long after a refused launch manifest (503) the chat's manifest is pushed to the host once a daemon-pointing read succeeds: above the host's
/// wait for denials (`DENIALS_WAIT_MS`, 15 s).
pub const REFUSED_PUSH_WINDOW_MS: i64 = 20_000;

rt::string_enum! {
    /// What the host did with a pushed manifest: [`SessionToolsRefreshApplied`], or that nothing reached a live session.
    pub enum RefreshAnswer {
        Live = "live",
        NextIdle = "next-idle",
        NextStart = "next-start",
        Unchanged = "unchanged",
        Superseded = "superseded",
        NoHost = "no-host",
    }
}
impl From<SessionToolsRefreshApplied> for RefreshAnswer {
    fn from(applied: SessionToolsRefreshApplied) -> Self {
        match applied {
            SessionToolsRefreshApplied::Live => Self::Live,
            SessionToolsRefreshApplied::NextIdle => Self::NextIdle,
            SessionToolsRefreshApplied::NextStart => Self::NextStart,
            SessionToolsRefreshApplied::Unchanged => Self::Unchanged,
            SessionToolsRefreshApplied::Superseded => Self::Superseded,
        }
    }
}

/// An open chat thread as the daemon's records say.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionToolsRefreshThread {
    pub agent_id: AgentAdapterId,
    /// `"system"` or the managed account id the thread runs as.
    pub home: String,
    /// The tab's project root ("" when unbound).
    pub project_path: String,
    /// Its canonical spelling, when the daemon resolves one.
    pub canonical_project_path: Option<String>,
    /// The tab's cwd (the project root unless the chat was started in a directory inside it).
    pub cwd: Option<String>,
    /// Its canonical spelling, when the daemon resolves one.
    pub canonical_cwd: Option<String>,
    /// boxes: its CLI runs in a project box.
    pub in_box: bool,
}
impl SessionToolsRefreshThread {
    /// `{ agentId, home, projectPath }`.
    pub fn new(agent_id: AgentAdapterId, home: impl Into<String>, project_path: impl Into<String>) -> Self {
        Self {
            agent_id,
            home: home.into(),
            project_path: project_path.into(),
            canonical_project_path: None,
            cwd: None,
            canonical_cwd: None,
            in_box: false,
        }
    }
}

/// A read of the daemon-pointing servers for a chat in a directory inside its project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PointingScope {
    pub project_path: String,
    pub cwd: String,
}

/// What [`SessionToolsRefresher::daemon_pointing_in`] answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DaemonPointing {
    Servers(Rc<[DaemonPointingServer]>),
    /// TS `null`: never read.
    Unavailable,
    /// TS `"uncontained"`: the detection refuses that scope for good (no per-cwd scan possible).
    Uncontained,
}

/// What [`SessionToolsRefresher::manifest`] answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ThreadManifest {
    Manifest(SessionToolsManifest),
    /// TS `null`: no open chat.
    NoThread,
    /// TS `"unavailable"`: its denials cannot be derived (no daemon-pointing read ever succeeded); the route answers 503 then.
    Unavailable,
}
impl ThreadManifest {
    /// The manifest of an open chat whose denials are known.
    pub fn manifest(self) -> Option<SessionToolsManifest> {
        match self {
            Self::Manifest(manifest) => Some(manifest),
            Self::NoThread | Self::Unavailable => None,
        }
    }
}

/// Whether a plugin's tools are usable now.
pub type AvailableFn = Rc<dyn Fn() -> bool>;
/// [`SessionToolsRefreshDeps::push_to_host`].
pub type PushToHost = Rc<dyn Fn(String, SessionToolsManifest) -> LocalBoxFuture<'static, Result<Option<SessionToolsRefreshResponse>>>>;

/// What [`SessionToolsRefresher::new`] takes.
#[derive(Clone)]
pub struct SessionToolsRefreshDeps {
    /// The open chat thread, or `None` (closed, unknown, not a chat, no known adapter).
    pub thread: Rc<dyn Fn(&str) -> Option<SessionToolsRefreshThread>>,
    /// Every open chat thread ([`SessionToolsRefresher::refresh`] of them all).
    pub open_threads: Rc<dyn Fn() -> Vec<String>>,
    /// The chat audience of the catalog.
    pub catalog: Rc<dyn Fn() -> Rc<[AnyOrquesterTool]>>,
    /// boxes: whether temporary boxes can be rented now (their tools are advertised only then). Absent: never.
    pub boxes_available: Option<AvailableFn>,
    /// Devices: whether the device tools are usable now (plugin on, agents allowed, a platform enabled). Absent: never.
    pub devices_available: Option<AvailableFn>,
    /// GPT Image: whether `generate_image` is usable now (plugin on, a Codex account can make images). Absent: never.
    pub images_available: Option<AvailableFn>,
    /// Machines: whether any of the owner's machines is visible to agents (`list_machines` is advertised only then). Absent: never.
    pub machines_available: Option<AvailableFn>,
    /// Tailnet previews: whether `share_preview` can work now (Tailscale on the daemon host serves HTTPS). Absent: never.
    pub tailnet_available: Option<AvailableFn>,
    /// Secrets management: whether run_with_secrets can run commands now (the plugin is on). Absent: never.
    pub secrets_available: Option<AvailableFn>,
    /// Knowledge Graph plugin: its view of one chat (thread id = session id): on or off, worker or not, what it sees
    /// (`knowledge/visibility.rs` `create_knowledge_for_session`). Read fresh for every manifest; push a refresh when the plugin is switched, a
    /// collection is created, renamed or deleted, or a profile's `knowledgeCollections` change. Absent, failing or slower than
    /// [`KNOWLEDGE_INFO_TIMEOUT_MS`]: the plugin counts as off for that manifest, except that a session the session list shows owned by the plugin
    /// (`owner.kind === "knowledge-indexer"`) is still a worker, advertised only its two tools.
    pub knowledge_for_session: Option<KnowledgeForSession>,
    /// The daemon's in-process API (`None` while it does not exist yet).
    pub api: Rc<dyn Fn() -> Option<Rc<dyn DaemonApi>>>,
    /// `(thread_id, manifest)`: push a manifest to the host; `None` when the host is down or predates the route (the change then applies at the
    /// thread's next session start). The daemon's never fails.
    pub push_to_host: PushToHost,
    /// Default: `rt::time::now_ms`.
    pub now: Option<NowFn>,
    /// Overrides [`DAEMON_POINTING_READ_TIMEOUT_MS`] (tests).
    pub pointing_read_timeout_ms: Option<i64>,
    /// Overrides [`MANIFEST_SESSIONS_READ_TIMEOUT_MS`] (tests).
    pub sessions_read_timeout_ms: Option<i64>,
    /// Overrides [`KNOWLEDGE_INFO_TIMEOUT_MS`] (tests).
    pub knowledge_info_timeout_ms: Option<i64>,
    /// Only `log` and `warn` are used; `None`: nothing is logged.
    pub logger: Option<Rc<dyn Logger>>,
}
impl SessionToolsRefreshDeps {
    /// Only what is required; the defaults for the rest.
    pub fn new(
        thread: impl Fn(&str) -> Option<SessionToolsRefreshThread> + 'static,
        open_threads: impl Fn() -> Vec<String> + 'static,
        catalog: impl Fn() -> Rc<[AnyOrquesterTool]> + 'static,
        api: impl Fn() -> Option<Rc<dyn DaemonApi>> + 'static,
        push_to_host: PushToHost,
    ) -> Self {
        Self {
            thread: Rc::new(thread),
            open_threads: Rc::new(open_threads),
            catalog: Rc::new(catalog),
            boxes_available: None,
            devices_available: None,
            images_available: None,
            machines_available: None,
            tailnet_available: None,
            secrets_available: None,
            knowledge_for_session: None,
            api: Rc::new(api),
            push_to_host,
            now: None,
            pointing_read_timeout_ms: None,
            sessions_read_timeout_ms: None,
            knowledge_info_timeout_ms: None,
            logger: None,
        }
    }
}

/// Fastify's own 404 for a route the app does not have (`{message: "Route GET:<url> not found", error: "Not Found", statusCode: 404}`, nothing else):
/// the detection route does not exist. Any other 404 body (an error envelope, a flat code) came from a route that does.
pub fn is_fastify_route_miss(body: &Value) -> bool {
    todo!()
}

/// One read of the detection route.
#[derive(Clone)]
enum PointingRead {
    Servers(Rc<[DaemonPointingServer]>),
    Failed(String),
    Uncontained,
}

/// The last GOOD read of one scope; `stale` once invalidated (re-read, but kept).
#[derive(Clone)]
struct PointingEntry {
    at: i64,
    servers: Rc<[DaemonPointingServer]>,
    stale: bool,
}

/// Builds the manifests and pushes them to the agent host.
pub struct SessionToolsRefresher {
    me: Weak<Self>,
    deps: SessionToolsRefreshDeps,
    /// By scope: `""` is every project's, else a chat's project and cwd (joined by a NUL).
    pointing: RefCell<IndexMap<String, PointingEntry>>,
    /// The read in flight per scope, with its own number (which read it is): concurrent manifests share it, and it outlives their timeouts.
    pointing_reads: RefCell<IndexMap<String, (u64, Promise<PointingRead>)>>,
    /// Chats whose launch manifest was refused (503), and since when: pushed once a read succeeds, and kept until a push really reached the host (or
    /// [`REFUSED_PUSH_WINDOW_MS`] passed).
    refused: RefCell<IndexMap<String, i64>>,
    /// The manifest sequence clock: monotonic within this daemon process.
    seq_clock: Cell<i64>,
    /// This daemon process's epoch: the host compares sequences only within one epoch.
    epoch: String,
    stopped: Cell<bool>,
}

impl SessionToolsRefresher {
    pub fn new(deps: SessionToolsRefreshDeps) -> Rc<Self> {
        Rc::new_cyclic(|me| Self {
            me: me.clone(),
            deps,
            pointing: RefCell::default(),
            pointing_reads: RefCell::default(),
            refused: RefCell::default(),
            seq_clock: Cell::new(0),
            epoch: rt::crypto::random_uuid(),
            stopped: Cell::new(false),
        })
    }

    /// A closed chat: forget it.
    pub fn forget(&self, thread_id: &str) {
        self.refused.borrow_mut().shift_remove(thread_id);
    }

    /// Shutdown: no refresh starts another push.
    pub fn stop(&self) {
        self.stopped.set(true);
    }

    /// The daemon-pointing servers of every project, reused for [`DAEMON_POINTING_CACHE_MS`]. Concurrent callers share ONE read per scope, which
    /// outlives a caller's bound ([`DAEMON_POINTING_READ_TIMEOUT_MS`]): when it lands it is cached, and the chats refused meanwhile get their manifest
    /// pushed. Fails CLOSED (§12.1): every failed read is a warning and answers the last GOOD list (also after an invalidation, which only marks it
    /// stale), or `None` when none was ever read: the manifest is then unavailable (503) and the host waits for its denials (bounded), else refuses the
    /// launch. Only a route-miss 404 (a daemon without the detection) means "none", and only when its body is exactly Fastify's default not-found body
    /// ([`is_fastify_route_miss`]). Every answer of the detection itself that is not a 200 list (its own 404 or 400, e.g. a `projectPath` outside the
    /// workspaces root, in any envelope) is a failed read.
    pub async fn daemon_pointing(&self) -> Option<Rc<[DaemonPointingServer]>> {
        todo!()
    }

    /// TS's `daemonPointing(scope)`: likewise, of a chat's project down to its cwd.
    pub async fn daemon_pointing_in(&self, scope: &PointingScope) -> DaemonPointing {
        todo!()
    }

    /// A newer read is wanted (a new or changed MCP server config); the last good lists stay the fallback.
    pub fn invalidate_daemon_pointing(&self) {
        for entry in self.pointing.borrow_mut().values_mut() {
            entry.stale = true;
        }
    }

    /// The thread's manifest. TS's default `purpose` is `Launch`.
    pub async fn manifest(&self, thread_id: &str, purpose: SessionToolsManifestPurpose) -> ThreadManifest {
        todo!()
    }

    /// Push one chat's manifest to the host; what the host did with it (`NoHost` when nothing reached one). Fails only as
    /// [`SessionToolsRefreshDeps::push_to_host`] does.
    pub async fn push(&self, thread_id: &str) -> Result<RefreshAnswer> {
        todo!()
    }

    /// Push the new manifest of one chat, or (`None`) of every open chat ([`REFRESH_CONCURRENCY`] at a time). A failed push is a warning and
    /// `NoHost`.
    pub async fn refresh(&self, thread_id: Option<&str>) -> IndexMap<String, RefreshAnswer> {
        todo!()
    }
}

/// The manifest route's dependencies.
#[derive(Clone)]
pub struct SessionToolsManifestRouteDeps {
    /// `(authorization)`: true only for the agent host's own bearer.
    pub authorize_host: Rc<dyn Fn(Option<&str>) -> bool>,
    pub refresher: Rc<SessionToolsRefresher>,
}

/// `POST daemon_routes_for_host::SESSION_TOOLS_MANIFEST`: SOCKET-ONLY (registered on the unix-socket app alone), and the agent host's bearer besides:
/// the manifest names a thread's deny list.
pub fn register_session_tools_manifest_route(app: &Fastify, deps: SessionToolsManifestRouteDeps) {
    todo!()
}
