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
    SessionToolsManifest, SessionToolsManifestPurpose, SessionToolsRefreshApplied, SessionToolsRefreshResponse, daemon_routes_for_host,
};
use orq_api_5::api_pkg::{
    AGENT_PROFILE_DAEMON_MCP_SERVERS_ROUTE, AgentProfileAgentId, DaemonPointingReason, DaemonPointingScope, DaemonPointingServer,
};
use orq_boxes_service_2::session_tools::manifest::{
    ManifestInput, ManifestKnowledge, ManifestThread, build_session_tools_manifest, is_within_dir,
};
use orq_config_3::config_pkg::AgentAdapterId;
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonMethod, DaemonRequestOptions};
use orq_knowledge_1::knowledge::visibility::{KNOWLEDGE_WORKER_OWNER_KIND, KnowledgeForSession};
use orq_mcp_4::mcp::reads::list_sessions;
use orq_mcp_catalog_1::mcp::catalog::contract::{AnyOrquesterTool, NowFn};
use orq_mcp_gate_1::mcp::gate::scope::is_workflow_owned;
use rt::console::Logger;
use rt::path::resolve;
use rt::time::timeout;
use rt::{LocalBoxFuture, Promise, Result, json, re, str16};
use serde_json::{Value, json};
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
    let Some(record) = body.as_object() else { return false };
    record.len() == 3
        && ["error", "message", "statusCode"].iter().all(|key| record.contains_key(*key))
        && record["statusCode"].as_f64() == Some(404.0)
        && record["error"] == "Not Found"
        && record["message"].as_str().is_some_and(|message| re!(r"^Route [A-Z]+:\S* not found$").test(message))
}

/// A listed server as the detection sends it: `None` for one without a name, agent or home, and for an agent this build does not know (no thread
/// is one). Any other odd field reads as absent.
fn read_pointing_server(server: &Value) -> Option<DaemonPointingServer> {
    let record = server.as_object()?;
    let text = |key: &str| record.get(key).and_then(Value::as_str);
    let (name, agent, home) = (text("name")?, text("agent")?, text("home")?);
    Some(DaemonPointingServer {
        agent: AgentProfileAgentId::from_name(agent)?,
        home: home.to_owned(),
        scope: text("scope").and_then(DaemonPointingScope::from_name).unwrap_or(DaemonPointingScope::User),
        project_path: text("projectPath").map(str::to_owned),
        name: name.to_owned(),
        reason: text("reason").and_then(DaemonPointingReason::from_name).unwrap_or_default(),
        all_homes: record.get("allHomes").and_then(Value::as_bool),
        loaded_by_homes: record.get("loadedByHomes").and_then(|homes| json::from_value(homes.clone()).ok()),
    })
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
    /// The read in flight per scope: concurrent manifests share it, and it outlives their timeouts.
    pointing_reads: RefCell<IndexMap<String, Promise<PointingRead>>>,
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
        match self.read_daemon_pointing(None).await {
            DaemonPointing::Servers(servers) => Some(servers),
            DaemonPointing::Unavailable | DaemonPointing::Uncontained => None,
        }
    }

    /// TS's `daemonPointing(scope)`: likewise, of a chat's project down to its cwd.
    pub async fn daemon_pointing_in(&self, scope: &PointingScope) -> DaemonPointing {
        self.read_daemon_pointing(Some(scope)).await
    }

    async fn read_daemon_pointing(&self, scope: Option<&PointingScope>) -> DaemonPointing {
        let key = scope.map(|scope| format!("{}\0{}", scope.project_path, scope.cwd)).unwrap_or_default();
        let cached = self.pointing.borrow().get(&key).cloned();
        if let Some(cached) = &cached
            && !cached.stale
            && self.now() - cached.at < DAEMON_POINTING_CACHE_MS
        {
            return DaemonPointing::Servers(cached.servers.clone());
        }
        let failed = |why: &str| {
            let then = if cached.is_some() { "the last good list is reused" } else { "manifests are unavailable until a read succeeds" };
            self.warn(&format!("session-tools: the daemon-pointing MCP servers could not be read ({why}); {then}"));
            cached.as_ref().map_or(DaemonPointing::Unavailable, |cached| DaemonPointing::Servers(cached.servers.clone()))
        };
        let Some(api) = (self.deps.api)() else { return failed("no API yet") };
        let in_flight = self.pointing_reads.borrow().get(&key).cloned();
        let read = in_flight.unwrap_or_else(|| self.start_pointing_read(api, key.clone(), scope.cloned()));
        let bound = self.deps.pointing_read_timeout_ms.unwrap_or(DAEMON_POINTING_READ_TIMEOUT_MS);
        match timeout(bound, read).await {
            None => failed("timed out"),
            Some(PointingRead::Uncontained) => DaemonPointing::Uncontained,
            Some(PointingRead::Failed(why)) => failed(&why),
            Some(PointingRead::Servers(servers)) => DaemonPointing::Servers(servers),
        }
    }

    /// Starts a read of `key`, shared by whoever asks for it until it settles.
    fn start_pointing_read(&self, api: Rc<dyn DaemonApi>, key: String, scope: Option<PointingScope>) -> Promise<PointingRead> {
        let Some(this) = self.me.upgrade() else { return Promise::resolved(PointingRead::Failed("request failed".into())) };
        let started = {
            let (this, key) = (this.clone(), key.clone());
            rt::spawn(async move { this.read_pointing(&*api, key, scope).await })
        };
        self.pointing_reads.borrow_mut().insert(key.clone(), started.clone());
        let read = started.clone();
        rt::spawn(async move {
            read.clone().await;
            let mut reads = this.pointing_reads.borrow_mut();
            if reads.get(&key).is_some_and(|current| current.ptr_eq(&read)) {
                reads.shift_remove(&key);
            }
        })
        .detach();
        started
    }

    /// One read of the detection route; a good answer is cached and releases the refused chats.
    async fn read_pointing(&self, api: &dyn DaemonApi, key: String, scope: Option<PointingScope>) -> PointingRead {
        let scoped = scope.is_some();
        let query = scope.map(|scope| IndexMap::from([("projectPath".to_owned(), scope.project_path), ("cwd".to_owned(), scope.cwd)]));
        let options = DaemonRequestOptions { query, ..DaemonRequestOptions::default() };
        let res = match api.request(DaemonMethod::Get, AGENT_PROFILE_DAEMON_MCP_SERVERS_ROUTE, options).await {
            Ok(res) => res,
            Err(error) => return PointingRead::Failed(error.message().to_owned()),
        };
        // A chat-cwd read the detection refuses outright (its project's or cwd's real path is not inside the workspaces root): no per-cwd scan is
        // possible, and never a failure that lasts.
        if scoped && res.status == 400 && res.body.pointer("/error/code").and_then(Value::as_str) == Some("PATH_NOT_CONTAINED") {
            return PointingRead::Uncontained;
        }
        let servers: Rc<[DaemonPointingServer]> = if res.status == 404 && is_fastify_route_miss(&res.body) {
            Rc::new([])
        } else {
            match res.body.get("servers").and_then(Value::as_array).filter(|_| res.status == 200) {
                Some(listed) => listed.iter().filter_map(read_pointing_server).collect(),
                None => return PointingRead::Failed(format!("HTTP {}", res.status)),
            }
        };
        {
            let mut pointing = self.pointing.borrow_mut();
            pointing.shift_remove(&key);
            pointing.insert(key, PointingEntry { at: self.now(), servers: servers.clone(), stale: false });
            // Bounded: the oldest chat-cwd read goes first (the all-projects one, "", always stays).
            let scoped: Vec<String> = pointing.keys().filter(|entry| !entry.is_empty()).cloned().collect();
            for old in &scoped[..scoped.len().saturating_sub(MAX_POINTING_SCOPES)] {
                pointing.shift_remove(old);
            }
        }
        self.release_refused();
        PointingRead::Servers(servers)
    }

    /// A read succeeded: push the manifest of every chat whose launch was refused within [`REFUSED_PUSH_WINDOW_MS`]: the host's launch waiting for its
    /// denials takes it.
    fn release_refused(&self) {
        if self.stopped.get() {
            return;
        }
        let now = self.now();
        let refused = self.refused.borrow().clone();
        for (thread_id, at) in refused {
            // The entry goes once a push reached the host (`push`), or when the host stopped waiting.
            if now - at > REFUSED_PUSH_WINDOW_MS {
                self.refused.borrow_mut().shift_remove(&thread_id);
            } else {
                self.push_logged(&thread_id).detach();
            }
        }
    }

    fn now(&self) -> i64 {
        self.deps.now.as_ref().map_or_else(rt::time::now_ms, |now| now())
    }

    fn warn(&self, line: &str) {
        if let Some(logger) = &self.deps.logger {
            logger.warn(line);
        }
    }

    /// The next manifest sequence: strictly increasing within this process (its epoch orders restarts).
    fn next_seq(&self) -> i64 {
        self.seq_clock.set(self.seq_clock.get() + 1);
        self.seq_clock.get()
    }

    /// A newer read is wanted (a new or changed MCP server config); the last good lists stay the fallback.
    pub fn invalidate_daemon_pointing(&self) {
        for entry in self.pointing.borrow_mut().values_mut() {
            entry.stale = true;
        }
    }

    /// The thread's manifest. TS's default `purpose` is `Launch`.
    pub async fn manifest(&self, thread_id: &str, purpose: SessionToolsManifestPurpose) -> ThreadManifest {
        let Some(thread) = (self.deps.thread)(thread_id) else { return ThreadManifest::NoThread };
        let project_path = thread.project_path.as_str();
        let canonical_project_path = thread.canonical_project_path.as_deref().unwrap_or_default();
        let (cwd, canonical_cwd) = (thread.cwd.as_deref().unwrap_or_default(), thread.canonical_cwd.as_deref().unwrap_or_default());
        let present = |paths: [&str; 2]| paths.into_iter().filter(|path| !path.is_empty()).map(str::to_owned).collect::<Vec<_>>();
        let project_paths = present([project_path, canonical_project_path]);
        // A chat started in a directory inside its project also loads the configs on the way down to it, decided on REAL paths. A cwd whose real path
        // leaves its project (a symlink out), or a project whose real path leaves the workspaces root (the detection refuses it: 400
        // PATH_NOT_CONTAINED), cannot be told what its CLI loads: every daemon-pointing server of its agent known in any scope is denied by name, plus
        // what the real cwd's own location configures.
        let real_project = if canonical_project_path.is_empty() { project_path } else { canonical_project_path };
        let real_cwd = if canonical_cwd.is_empty() { cwd } else { canonical_cwd };
        let at_root = real_cwd.is_empty() || resolve(&[real_cwd]) == resolve(&[real_project]);
        let inside = !project_path.is_empty() && thread.cwd.is_some() && !at_root && is_within_dir(real_cwd, real_project);
        let escapes = !project_path.is_empty() && !at_root && !inside;
        // A project reached through a symlink: its own read says whether it is contained.
        let linked = !project_path.is_empty() && resolve(&[real_project]) != resolve(&[project_path]);
        let own_read = inside || (linked && !escapes);
        let mut uncontained = false;
        let mut daemon_pointing = None;
        if own_read {
            // Its own read holds what a CLI loads at its cwd (Codex's ancestors included); the all-projects read reads each project root as its own cwd.
            let scope = PointingScope { project_path: project_path.to_owned(), cwd: if inside { cwd } else { project_path }.to_owned() };
            match self.daemon_pointing_in(&scope).await {
                DaemonPointing::Uncontained => uncontained = true,
                DaemonPointing::Servers(servers) => daemon_pointing = Some(servers),
                DaemonPointing::Unavailable => {}
            }
        }
        if !own_read || uncontained {
            daemon_pointing = self.daemon_pointing().await;
        }
        let deny_every_known = escapes || uncontained;
        if deny_every_known
            && !real_cwd.is_empty()
            && let Some(known) = daemon_pointing.clone()
        {
            // What the real cwd's own location configures, when the detection may read it (inside the workspaces root); outside it, the names known
            // anywhere stand.
            match self.daemon_pointing_in(&PointingScope { project_path: real_cwd.to_owned(), cwd: real_cwd.to_owned() }).await {
                DaemonPointing::Unavailable => daemon_pointing = None,
                DaemonPointing::Servers(own) => daemon_pointing = Some(known.iter().chain(own.iter()).cloned().collect()),
                DaemonPointing::Uncontained => {}
            }
        }
        let Some(daemon_pointing) = daemon_pointing else {
            let now = self.now();
            self.refused.borrow_mut().entry(thread_id.to_owned()).or_insert(now);
            return ThreadManifest::Unavailable;
        };
        let scanned = inside && !uncontained;
        let refused_at = self.refused.borrow().get(thread_id).copied();
        if let Some(refused_at) = refused_at {
            if self.now() - refused_at > REFUSED_PUSH_WINDOW_MS {
                self.refused.borrow_mut().shift_remove(thread_id);
            } else if purpose == SessionToolsManifestPurpose::Launch {
                // Refused before (and maybe still waited for: the host may have given up on an earlier answer): a push follows, and only its delivery
                // clears the chat.
                self.push_logged(thread_id).detach();
            }
        }
        let cwd_paths = if scanned {
            let at_a_root = |path: &str| project_paths.iter().any(|root| resolve(&[root]) == resolve(&[path]));
            present([cwd, canonical_cwd]).into_iter().filter(|path| !at_a_root(path)).collect()
        } else {
            vec![]
        };
        // The workflow-owned trait walks lineage through closed tabs (the gate's own walk): fail closed. An unreadable (or unanswered, bounded) list
        // counts as owned, so no Admin tool is advertised.
        let mut workflow_owned = true;
        // Knowledge Graph: a worker session says so in its owner too: the second signal that keeps it to its two tools when the knowledge read fails,
        // hangs or is not wired.
        let mut knowledge_worker = false;
        if let Some(api) = (self.deps.api)() {
            let read = rt::spawn(async move { list_sessions(&*api, None).await });
            match timeout(self.deps.sessions_read_timeout_ms.unwrap_or(MANIFEST_SESSIONS_READ_TIMEOUT_MS), read).await {
                None => self.warn("session-tools: the session list did not answer in time; the chat counts as workflow-owned"),
                Some(Ok(sessions)) => {
                    workflow_owned = is_workflow_owned(&sessions, thread_id);
                    let owner = sessions.iter().find(|session| session.id == thread_id).and_then(|session| session.owner.as_ref());
                    knowledge_worker = owner.is_some_and(|owner| owner.kind() == KNOWLEDGE_WORKER_OWNER_KIND);
                }
                Some(Err(_)) => {}
            }
        }
        let manifest_thread = ManifestThread {
            agent_id: thread.agent_id,
            home: thread.home.clone(),
            project_paths,
            cwd_paths,
            deny_every_known,
            workflow_owned,
            in_box: thread.in_box,
        };
        let read = self.knowledge_for(thread_id).await;
        let knowledge = if knowledge_worker && !read.as_ref().is_some_and(|read| read.worker) {
            Some(ManifestKnowledge { enabled: read.is_some_and(|read| read.enabled), worker: true, ..ManifestKnowledge::default() })
        } else {
            read
        };
        let available = |of: &Option<AvailableFn>| of.as_ref().is_some_and(|available| available());
        let manifest = build_session_tools_manifest(&ManifestInput {
            thread: manifest_thread,
            catalog: (self.deps.catalog)().to_vec(),
            daemon_pointing: daemon_pointing.to_vec(),
            // boxes: the box tools only while a box can be rented.
            boxes_available: available(&self.deps.boxes_available),
            // Devices: the device tools only while devices can be used.
            devices_available: available(&self.deps.devices_available),
            // GPT Image: generate_image only while an account can make images.
            images_available: available(&self.deps.images_available),
            // Machines: list_machines only while a machine is visible to agents.
            machines_available: available(&self.deps.machines_available),
            // Tailnet previews: share_preview only while Tailscale can serve HTTPS.
            tailnet_available: available(&self.deps.tailnet_available),
            // Secrets management: its run tools only while the plugin is on.
            secrets_available: available(&self.deps.secrets_available),
            knowledge,
        });
        ThreadManifest::Manifest(SessionToolsManifest { seq: Some(self.next_seq()), epoch: Some(self.epoch.clone()), ..manifest })
    }

    /// Knowledge Graph: the plugin's view of the chat, or `None` (off) when unwired, failing or slow.
    async fn knowledge_for(&self, thread_id: &str) -> Option<ManifestKnowledge> {
        let read = rt::spawn(self.deps.knowledge_for_session.as_ref()?(thread_id));
        match timeout(self.deps.knowledge_info_timeout_ms.unwrap_or(KNOWLEDGE_INFO_TIMEOUT_MS), read).await {
            Some(Ok(answer)) => return Some(answer),
            None => self.warn("session-tools: the knowledge read did not answer in time; the chat gets no knowledge tools"),
            Some(Err(error)) => {
                self.warn(&format!("session-tools: the knowledge read failed; the chat gets no knowledge tools {}", error.message()));
            }
        }
        None
    }

    fn push_logged(&self, thread_id: &str) -> Promise<RefreshAnswer> {
        let Some(this) = self.me.upgrade() else { return Promise::resolved(RefreshAnswer::NoHost) };
        let thread_id = thread_id.to_owned();
        rt::spawn(async move {
            this.push(&thread_id).await.unwrap_or_else(|error| {
                this.warn(&format!("session-tools: refresh failed {}", error.message()));
                RefreshAnswer::NoHost
            })
        })
    }

    /// Push one chat's manifest to the host; what the host did with it (`NoHost` when nothing reached one). Fails only as
    /// [`SessionToolsRefreshDeps::push_to_host`] does.
    pub async fn push(&self, thread_id: &str) -> Result<RefreshAnswer> {
        let ThreadManifest::Manifest(manifest) = self.manifest(thread_id, SessionToolsManifestPurpose::Check).await else {
            return Ok(RefreshAnswer::NoHost);
        };
        let Some(answer) = (self.deps.push_to_host)(thread_id.to_owned(), manifest).await? else { return Ok(RefreshAnswer::NoHost) };
        // It reached the host: a launch that waited for this chat's denials has them now.
        self.forget(thread_id);
        Ok(answer.applied.into())
    }

    /// Push the new manifest of one chat, or (`None`) of every open chat ([`REFRESH_CONCURRENCY`] at a time). A failed push is a warning and
    /// `NoHost`.
    pub async fn refresh(&self, thread_id: Option<&str>) -> IndexMap<String, RefreshAnswer> {
        let answers = RefCell::new(IndexMap::new());
        let ids = thread_id.map_or_else(|| (self.deps.open_threads)(), |id| vec![id.to_owned()]);
        let next = Cell::new(0);
        let worker = || async {
            while next.get() < ids.len() && !self.stopped.get() {
                let id = &ids[next.replace(next.get() + 1)];
                let answer = self.push_logged(id).await;
                answers.borrow_mut().insert(id.clone(), answer);
            }
        };
        futures::future::join_all((0..REFRESH_CONCURRENCY.min(ids.len())).map(|_| worker())).await;
        answers.into_inner()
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
    app.post(daemon_routes_for_host::SESSION_TOOLS_MANIFEST, move |request, reply| {
        let deps = deps.clone();
        async move {
            let refuse = |status: i64, code: &str, message: &str| reply.code(status).send_json(&json!({ "code": code, "message": message }));
            if !(deps.authorize_host)(request.header("authorization").as_deref()) {
                return refuse(401, "UNAUTHORIZED", "Only the agent host may read session-tool manifests.");
            }
            let body = request.body_value().unwrap_or_default();
            let thread_id = body.get("threadId").and_then(Value::as_str).filter(|id| !id.is_empty() && str16::len(id) <= 256);
            let Some(thread_id) = thread_id else { return refuse(400, "INVALID_ARGUMENT", "threadId is required.") };
            let check = body.get("purpose").and_then(Value::as_str) == Some("check");
            let purpose = if check { SessionToolsManifestPurpose::Check } else { SessionToolsManifestPurpose::Launch };
            match deps.refresher.manifest(thread_id, purpose).await {
                ThreadManifest::NoThread => refuse(404, "THREAD_NOT_FOUND", "No chat thread with that id."),
                // §12.1 fails closed: no denials can be derived. The host falls back to what it knows for this launch, and warns.
                ThreadManifest::Unavailable => refuse(503, "UNAVAILABLE", "The daemon-pointing MCP servers cannot be read yet."),
                ThreadManifest::Manifest(manifest) => reply.code(200).send_json(&manifest),
            }
        }
    });
}

#[cfg(test)]
#[path = "session_tools_refresh_test.rs"]
mod session_tools_refresh_test;
