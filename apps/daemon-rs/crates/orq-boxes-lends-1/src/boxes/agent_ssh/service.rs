//! Port of apps/daemon/src/boxes/agent-ssh/service.ts
//!
//! Direct SSH for agents: `ssh orq-<name>` (and scp, rsync, git,
//! `docker -H ssh://`) from an agent's bash reaches a box its chat owns, or
//! a Free-use machine, through the daemon's `BoxConnection` to `orq-agent`.
//! No public IP, no inbound port, and no SSH from the daemon to anything.
//!
//! - **Aliases follow the box records.** A chat gets `orq-<name>` for each temporary box it owns
//!   (a rented box, or the owner's machine lent to it) once that box is ready, until the box is
//!   destroyed or given back, its deadline passes, or the chat closes. The machines registry hands
//!   the machine-level aliases of Free-use machines to [`AgentSsh::sync_machines`]
//!   (`MachineSshAccessPort`). Every change of a box, its connection, a chat or that set reconciles
//!   the box's aliases (one box at a time, idempotently); nothing else issues or revokes one.
//! - **Keys.** One ed25519 key per alias (`ssh-keygen`, no passphrase): a chat's under its thread
//!   (`agent_chat_thread_ssh_key_path`), a machine-level one under `machine_ssh_key_path`; dirs 0700, files
//!   0600. Each carries the `agent_ssh_key_comment` tag.
//! - **Two ways in, decided per connect.** With the `ssh-server` capability (Phase 2) the box's
//!   whole key set is pushed with `ssh.keys` (replace-all, again on every connect: orq-agent keeps
//!   them in memory only), `hello.ssh_host_key` is pinned, and the ProxyCommand opens an `ssh`
//!   channel; nothing is written to the box, and Phase 1 lines left from an older orq-agent are
//!   removed. Without it (Phase 1) the work user's `~/.ssh/authorized_keys` gets one tagged line per
//!   alias with an `expiry-time` backstop, the sshd host keys are read over the connection and
//!   pinned, and the ProxyCommand opens `open_tcp(22)`. Windows boxes have no Phase 1.
//! - **Host files.** `~/.ssh/orquester/<name>.conf` (marker, tag, `Host orq-<name>`, absolute paths,
//!   `StrictHostKeyChecking yes` against `~/.ssh/orquester/known_hosts` under `HostKeyAlias` — never
//!   trust-on-first-use) with a ProxyCommand running the `ssh-proxy-helper` subcommand of the daemon's own binary.
//!   An alias is offered (`alias_for`) only once its box side is done and its host key pinned. The
//!   opt-in `Include` line in `~/.ssh/config` is [`AgentSsh::set_include_enabled`].
//! - **Box-project chats** run their CLI in a project box: the chat's key, config and pins are also
//!   written to that box's `~/.ssh/orquester/` (the documented exception to "no secrets in box
//!   files", boxes README), and the config dials a listener on the project box's 127.0.0.1 that
//!   `ProjectBoxForwards` pipes over its `host-tcp` channel to the same checked upstream the proxy
//!   socket uses. That box's `~/.ssh/orquester/` holds nothing else (anything else there is removed).
//! - **Revocation.** Revoking deletes the config, the key and the pin, updates `ssh.keys`, removes
//!   the `authorized_keys` line (found by its tag; on a machine that is away, when it reconnects:
//!   every connect sweeps lines tagged for that box that are no longer live). A closed chat's
//!   thread `ssh/` dir goes whole. `expiry-time` is the backstop when the box never returns.
//! - **Restarts.** The managed configs are read back at start (their tag says whose they are), so a
//!   live alias keeps its name and key, and one that is no longer wanted is revoked. Every chat
//!   counts as open until [`AgentSsh::chats_loaded`] says the chat list is loaded; then the
//!   aliases of chats that closed (or vanished) while the daemon was down go, like a chat close.
//!
//! Security: agents run as the daemon's user and can read the appdir; the per-chat
//! scoping is bookkeeping and cleanup, not isolation. No key, config body or host key is logged.
use super::authorized_keys::{authorized_key_line, rewrite_authorized_keys};
use super::proxy_server::{SshProxyOutcome, SshProxyServer, SshProxyServerOptions};
use super::ssh_files::{
    AliasConfig, AliasTransport, normalize_host_key, parse_known_hosts, parse_managed_config, render_alias_config, render_known_hosts, with_include_line,
    without_include_line,
};
use super::ssh_proxy_helper::SSH_PROXY_HELPER_COMMAND;
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    AgentSshKeyTag, BoxAgentCapability, BoxChannelSpec, BoxFsDirEntry, BoxFsKind, BoxFsMkdirParams, BoxFsRmParams, BoxFsStat, BoxFsStatParams, BoxOs,
    BoxPathParams, BoxSshAuthorizedKey, BoxSshKeysParams, SSH_PROXY_PROTOCOL_VERSION, SshProxyErrorCode, SshProxyRefusal, SshProxyRequest, SshProxyVia,
    agent_ssh_alias, agent_ssh_alias_name, agent_ssh_key_comment, box_methods,
};
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxConnectionExt, BoxHub, BoxRegistry, BoxRequestOptions, BoxWriteFileOptions, ProjectLocation};
use orq_boxes_service_2::machines::ports::{MachineSshAccessEntry, MachineSshAccessPort, MachineSshAlias};
use orq_boxes_sync_1::boxes::tooling::install::read_box_text;
use orq_boxes_temporary_1::boxes::temporary::contract::{TemporaryBoxSsh, TemporaryBoxSshAlias};
use orq_boxes_temporary_1::boxes::temporary::project_forwards::{ProjectBoxForward, ProjectBoxForwardOpener, ProjectBoxForwardOptions, ProjectBoxUpstream};
use orq_config_3::config_pkg::{
    StoredBox, agent_chat_thread_ssh_dir, agent_chat_thread_ssh_key_path, machine_ssh_key_path, managed_ssh_config_dir, managed_ssh_config_path,
    managed_ssh_known_hosts_path, ssh_proxy_socket_path,
};
use orq_root_1::shell_quote::shell_word;
use rt::crypto::random_hex;
use rt::events::{Emitter, Subscription};
use rt::fs::{self, MkdirOptions, RmOptions, WriteFileOptions};
use rt::process::{ExecException, ExecFileOptions, exec_file};
use rt::promise::tick;
use rt::time::{Timer, set_timeout};
use rt::{Error, LocalBoxFuture, Promise, Result, date, path};
use serde_json::{Map, Value, json};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// Where a POSIX sshd keeps its host public keys (Linux and macOS alike).
const SSHD_HOST_KEY_FILES: &[&str] = &["/etc/ssh/ssh_host_ed25519_key.pub", "/etc/ssh/ssh_host_ecdsa_key.pub", "/etc/ssh/ssh_host_rsa_key.pub"];
/// Largest file read back from a box (a host key, `authorized_keys`).
const MAX_BOX_FILE_BYTES: i64 = 1024 * 1024;
/// How long a box request of this module may take.
const BOX_REQUEST_TIMEOUT_MS: i64 = 20_000;
/// How long `settled` waits for a box's alias work in flight.
const SETTLE_TIMEOUT_MS: i64 = 60_000;
/// The project box's port for an alias's forward is drawn above the privileged ones (22 is never free there).
const FORWARD_PREFERRED_PORT: u16 = 22;
/// Box states in which a chat keeps an alias it already has (a ready box that dropped its link).
const KEEP_STATES: &[&str] = &["ready", "unreachable", "offline"];
const GONE_STATES: &[&str] = &["destroying", "destroy-failed", "destroyed"];
/// `setTimeout`'s range.
const MAX_TIMER_MS: i64 = (1 << 31) - 1;

/// The alias of a box for one caller: the name and the exact command that opens a shell with it.
pub use orq_boxes_temporary_1::boxes::temporary::contract::TemporaryBoxSshAlias as AgentSshAliasInfo;

/// What agent SSH asks of the chats.
pub trait AgentSshChats {
    /// Whether the chat is open (a closed one keeps no alias). Asked only after [`AgentSsh::chats_loaded`].
    fn is_open(&self, thread_id: &str) -> bool;
    /// The chat's project path (to tell a box project's chat), or `None`.
    fn project_path(&self, thread_id: &str) -> Option<String>;
}

/// `logger.warn(message, meta)` and `logger.info?.(message, meta)`.
pub trait AgentSshLogger {
    fn warn(&self, message: &str, meta: &Map<String, Value>);
    fn info(&self, _message: &str, _meta: &Map<String, Value>) {}
}

/// The constructor argument of [`AgentSsh`]: [`Self::new`], then the optional fields.
#[derive(Clone)]
pub struct AgentSshDeps {
    pub base_dir: String,
    /// The daemon user's home: `~/.ssh/orquester/` and the opt-in `~/.ssh/config` line are here.
    pub home: String,
    /// Only `get` and `on_connection_change` are used.
    pub hub: Rc<dyn BoxHub>,
    /// Only `get`, `list`, `on_change` and `locate` are used.
    pub registry: Rc<dyn BoxRegistry>,
    pub chats: Rc<dyn AgentSshChats>,
    /// Listeners in a box project's own box (`ProjectBoxForwards`); without it a box project's chat gets no alias.
    pub project_forwards: Option<Rc<dyn ProjectBoxForwardOpener>>,
    /// The `agentPrefs.sshConfigInclude` setting, read at start.
    pub include_setting: Rc<dyn Fn() -> LocalBoxFuture<'static, Result<bool>>>,
    /// The program that runs the ProxyCommand helper (TS `nodePath`). Default: this process's own executable.
    pub helper_program: Option<String>,
    /// Tests: where Phase 1 reads the sshd host keys in the box.
    pub sshd_host_key_files: Option<Vec<String>>,
    /// Epoch ms (default: the clock).
    pub now: Option<Rc<dyn Fn() -> i64>>,
    pub logger: Option<Rc<dyn AgentSshLogger>>,
}
impl AgentSshDeps {
    /// The required ones; every other field is `None`.
    pub fn new(
        base_dir: impl Into<String>,
        home: impl Into<String>,
        hub: Rc<dyn BoxHub>,
        registry: Rc<dyn BoxRegistry>,
        chats: Rc<dyn AgentSshChats>,
        include_setting: Rc<dyn Fn() -> LocalBoxFuture<'static, Result<bool>>>,
    ) -> Self {
        Self {
            base_dir: base_dir.into(),
            home: home.into(),
            hub,
            registry,
            chats,
            project_forwards: None,
            include_setting,
            helper_program: None,
            sshd_host_key_files: None,
            now: None,
            logger: None,
        }
    }
}

struct Alias {
    /// `<boxId>/<threadId or "*">`: one per chat and box, one machine-level per box.
    key: String,
    name: String,
    alias: String,
    box_id: String,
    thread_id: Option<String>,
    key_path: String,
    public_key: Option<String>,
    user: RefCell<Option<String>>,
    /// Pinned host keys (`<type> <base64>`).
    host_keys: RefCell<Vec<String>>,
    via: Cell<Option<SshProxyVia>>,
    expires_at: Cell<Option<i64>>,
    /// Box side done and host key pinned: offered to agents and served by the proxy.
    ready: Cell<bool>,
}
impl Alias {
    fn tag(&self) -> AgentSshKeyTag {
        AgentSshKeyTag { thread_id: self.thread_id.clone(), box_id: self.box_id.clone() }
    }
}

struct Wanted {
    thread_id: Option<String>,
    /// A machine-level alias's name is the registry's; a chat's is chosen here.
    fixed_name: Option<String>,
    label: String,
    expires_at: Option<i64>,
}

/// An alias's copy in a box project's own box.
struct Placement {
    thread_id: String,
    alias: String,
    forward: Rc<dyn ProjectBoxForward>,
    home: String,
    /// What was written, to skip a rewrite that changes nothing.
    written: String,
    /// The box's known_hosts holds its pins: offered to the chat only then.
    pinned: Cell<bool>,
}
/// Alias name → its copy.
type Placements = Rc<RefCell<IndexMap<String, Rc<Placement>>>>;

fn key_of(box_id: &str, thread_id: Option<&str>) -> String {
    format!("{box_id}/{}", thread_id.unwrap_or("*"))
}

fn within() -> BoxRequestOptions {
    BoxRequestOptions { timeout_ms: Some(BOX_REQUEST_TIMEOUT_MS), ..Default::default() }
}
fn private() -> BoxWriteFileOptions {
    BoxWriteFileOptions { mode: Some(0o600), ..Default::default() }
}

async fn box_stat(connection: &dyn BoxConnection, path: &str) -> Result<Option<BoxFsStat>> {
    connection.request(box_methods::FsStat, BoxFsStatParams { path: path.to_owned(), ..Default::default() }, within()).await
}

async fn ensure_box_dir(connection: &dyn BoxConnection, path: &str) -> Result<()> {
    if box_stat(connection, path).await?.is_some_and(|info| info.kind == BoxFsKind::Dir) {
        return Ok(());
    }
    connection.request(box_methods::FsMkdir, BoxFsMkdirParams { path: path.to_owned(), recursive: Some(true), mode: Some(0o700) }, within()).await
}

async fn remove(path: &str) -> Result<()> {
    fs::rm(path, RmOptions::new().force(true)).await
}

fn private_dir() -> MkdirOptions {
    MkdirOptions::new().recursive(true).mode(0o700)
}

/// Write `content` to a temp file beside `path` and rename it there; a failure leaves no temp file.
async fn replace_file(path: &str, tmp: &str, content: &str, mode: i64) -> Result<()> {
    let written = async {
        fs::write_file_with(tmp, content, WriteFileOptions::new().mode(mode)).await?;
        fs::chmod(tmp, mode).await?;
        fs::rename(tmp, path).await
    }
    .await;
    if written.is_err() {
        remove(tmp).await?;
    }
    written
}

/// Write `content` atomically (0600), creating the parent dir (0700) when missing.
async fn write_private_file(path: &str, content: &str) -> Result<()> {
    fs::mkdir(&path::dirname(path), private_dir()).await?;
    replace_file(path, &format!("{path}.tmp-{}", random_hex(4)), content, 0o600).await
}

/// `~/.ssh/config` with the Include line added (`enabled`) or removed; mode and every other byte kept.
async fn apply_ssh_config_include(home: &str, enabled: bool) -> Result<()> {
    let path = path::join(&[home, ".ssh", "config"]);
    let read = async {
        let target = fs::realpath(&path).await?;
        let content = fs::read_file_to_string(&target).await?;
        let mode = fs::stat(&target).await?.mode & 0o7777;
        Ok::<_, Error>((target, content, mode))
    };
    let (target, content, mode) = match read.await {
        Ok(found) => found,
        Err(error) if error.code() == Some("ENOENT") => {
            if enabled {
                fs::mkdir(&path::join(&[home, ".ssh"]), private_dir()).await?;
                fs::write_file_with(&path, with_include_line(""), WriteFileOptions::new().mode(0o600).flag("wx")).await?;
            }
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    let next = if enabled { with_include_line(&content) } else { without_include_line(&content) };
    if next == content {
        return Ok(());
    }
    replace_file(&target, &format!("{target}.orquester-{}", random_hex(4)), &next, mode).await
}

/// The aliases of every box (see the module doc). Its async methods carry on to their end even when the caller drops them.
pub struct AgentSsh {
    this: Weak<Self>,
    deps: AgentSshDeps,
    aliases: RefCell<IndexMap<String, Rc<Alias>>>,
    machine_entries: RefCell<IndexMap<String, MachineSshAccessEntry>>,
    /// Project box → its copies.
    placements: RefCell<IndexMap<String, Placements>>,
    closed_threads: RefCell<IndexSet<String>>,
    /// Machines being removed: nothing is issued for them again.
    removed: RefCell<IndexSet<String>>,
    queues: RefCell<IndexMap<String, Promise<()>>>,
    queued: RefCell<IndexSet<String>>,
    /// Boxes (re)connected since their last reconcile: their box side is applied again whatever it was.
    fresh: RefCell<IndexSet<String>>,
    /// Per connected box: what its box side was last brought to (skips box requests that would change nothing).
    applied: RefCell<IndexMap<String, String>>,
    /// Until the registry's first `sync_machines`, the machine-level aliases read back at start are kept.
    machines_synced: Cell<bool>,
    /// The chat list is loaded: `chats.is_open` is believed (before, every chat counts as open).
    chats_known: Cell<bool>,
    unsubscribers: RefCell<Vec<Subscription>>,
    changes: Emitter<()>,
    files: RefCell<Promise<()>>,
    /// Aliases are issued one at a time over all boxes, so that no two of them choose the same name.
    issuing: RefCell<Promise<()>>,
    /// The Include line is in `~/.ssh/config` (the setting is on and writing it worked).
    include_active: Cell<bool>,
    proxy: RefCell<Option<Rc<SshProxyServer>>>,
    deadline_timer: RefCell<Option<Timer>>,
    started: Cell<bool>,
    config_dir: String,
    known_hosts_path: String,
}
impl AgentSsh {
    /// Starts nothing: [`Self::sync_machines`] before [`Self::start`] only keeps the set.
    pub fn new(deps: AgentSshDeps) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            aliases: RefCell::default(),
            machine_entries: RefCell::default(),
            placements: RefCell::default(),
            closed_threads: RefCell::default(),
            removed: RefCell::default(),
            queues: RefCell::default(),
            queued: RefCell::default(),
            fresh: RefCell::default(),
            applied: RefCell::default(),
            machines_synced: Cell::default(),
            chats_known: Cell::default(),
            unsubscribers: RefCell::default(),
            changes: Emitter::new(),
            files: RefCell::new(Promise::resolved(())),
            issuing: RefCell::new(Promise::resolved(())),
            include_active: Cell::default(),
            proxy: RefCell::default(),
            deadline_timer: RefCell::default(),
            started: Cell::default(),
            config_dir: managed_ssh_config_dir(&deps.home),
            known_hosts_path: managed_ssh_known_hosts_path(&deps.home),
            deps,
        })
    }

    fn rc(&self) -> Rc<Self> {
        self.this.upgrade().unwrap_or_else(|| unreachable!("a borrowed AgentSsh is owned by an Rc"))
    }
    fn now(&self) -> i64 {
        self.deps.now.as_ref().map_or_else(rt::time::now_ms, |now| now())
    }

    // Lifecycle

    /// Read the managed configs back, open the proxy socket, follow boxes and connections, reconcile every box.
    pub async fn start(&self) -> Result<()> {
        if self.started.replace(true) {
            return Ok(());
        }
        let this = self.rc();
        rt::spawn(async move { this.run_start().await }).await
    }
    async fn run_start(&self) -> Result<()> {
        // Both ways: a line left by a run whose removal failed goes too (a file without it is not written).
        match (self.deps.include_setting)().await {
            Ok(include) => self.apply_include(include).await,
            Err(error) => self.warn("agent SSH: the Include setting could not be read; leaving ~/.ssh/config alone", &error, json!({})),
        }
        self.recover().await?;
        if !self.aliases.borrow().is_empty() {
            self.changes.emit(&());
        }
        let this = self.this.clone();
        let proxy = SshProxyServer::new(SshProxyServerOptions {
            socket_path: ssh_proxy_socket_path(&self.deps.base_dir),
            open: Rc::new(move |request| {
                let this = this.clone();
                Box::pin(async move { Ok(this.upgrade().ok_or_else(|| Error::new("Agent SSH is gone."))?.open_proxy(request).await) })
            }),
            logger: self.deps.logger.clone(),
        });
        match proxy.start().await {
            Ok(()) => {
                self.proxy.replace(Some(proxy));
            }
            Err(error) => self.warn("agent SSH: the proxy socket could not start; orq-<name> aliases will not connect", &error, json!({})),
        }
        let this = self.this.clone();
        let changes = self.deps.registry.on_change(Rc::new(move |box_id| {
            if let Some(this) = this.upgrade() {
                this.schedule(box_id).detach();
            }
        }));
        // Registered after `ProjectBoxForwards`' own listener (built first in the wiring): its re-listen
        // of a project box's forwards is queued before an alias's `alive()` check asks about them.
        let this = self.this.clone();
        let connections = self.deps.hub.on_connection_change(Rc::new(move |box_id, connected| {
            if let Some(this) = this.upgrade().filter(|_| connected) {
                this.fresh.borrow_mut().insert(box_id.to_owned());
                this.schedule(box_id).detach();
            }
        }));
        self.unsubscribers.borrow_mut().extend([changes, connections]);
        let mut box_ids: IndexSet<String> = self.deps.registry.list().iter().map(|record| record.id.clone()).collect();
        box_ids.extend(self.all_aliases().iter().map(|alias| alias.box_id.clone()));
        self.schedule_all(&box_ids).await;
        Ok(())
    }

    /// Daemon stop: the socket closes; configs and keys stay for the next start (the helper says Orquester is not running meanwhile).
    pub async fn stop(&self) {
        let this = self.rc();
        rt::spawn(async move {
            for subscription in this.unsubscribers.take() {
                subscription.off();
            }
            if let Some(timer) = this.deadline_timer.take() {
                timer.clear();
            }
            let queues: Vec<Promise<()>> = this.queues.borrow().values().cloned().collect();
            for queue in queues {
                queue.await;
            }
            let proxy = this.proxy.borrow().clone();
            if let Some(proxy) = proxy {
                proxy.close().await;
            }
            this.proxy.replace(None);
            let files = this.files.borrow().clone();
            files.await;
        })
        .await;
    }

    // Callers

    /// The chat's live alias for a box, as the chat must type it; `None` when it has none (yet).
    pub fn alias_for(&self, thread_id: &str, box_id: &str) -> Option<AgentSshAliasInfo> {
        let alias = self.alias(&key_of(box_id, Some(thread_id))).filter(|alias| alias.ready.get())?;
        if let Some(placed) = self.placement_of(thread_id, &alias.name).filter(|placed| placed.pinned.get()) {
            let conf = shell_word(&format!("{}/.ssh/orquester/{}.conf", placed.home, alias.name));
            return Some(AgentSshAliasInfo { command: format!("ssh -F {conf} {}", alias.alias), alias: alias.alias.clone() });
        }
        // A box project's chat runs ssh in its box, where the host's config is out of reach.
        if self.chat_project_box(thread_id).is_some() {
            return None;
        }
        Some(AgentSshAliasInfo { alias: alias.alias.clone(), command: self.host_command(&alias) })
    }
    /// The box's live machine-level alias, for `thread_id`'s chat (`None`: anyone on this host); `None` when it has none (yet).
    pub fn machine_alias_for(&self, box_id: &str, thread_id: Option<&str>) -> Option<AgentSshAliasInfo> {
        let alias = self.alias(&key_of(box_id, None)).filter(|alias| alias.ready.get())?;
        // Machine-level aliases have no copy in a project's box, where a box project's chat runs ssh.
        if thread_id.is_some_and(|thread_id| self.chat_project_box(thread_id).is_some()) {
            return None;
        }
        Some(AgentSshAliasInfo { alias: alias.alias.clone(), command: self.host_command(&alias) })
    }
    /// [`Self::alias_for`] once the box's alias work in flight is done (bounded): `create_box` answers with it.
    pub async fn settled(&self, thread_id: &str, box_id: &str) -> Option<AgentSshAliasInfo> {
        let chat_box = self.chat_project_box(thread_id);
        let (this, scheduled) = (self.rc(), self.schedule(box_id));
        let work = rt::spawn(async move {
            scheduled.await;
            if let Some(chat_box) = chat_box {
                this.schedule(&chat_box).await;
            }
        });
        rt::time::timeout(SETTLE_TIMEOUT_MS, work).await;
        self.alias_for(thread_id, box_id)
    }
    /// A chat closed: every alias of it is revoked and its thread `ssh/` dir deleted.
    pub async fn chat_closed(&self, thread_id: &str) {
        let (this, thread_id) = (self.rc(), thread_id.to_owned());
        rt::spawn(async move { this.run_chat_closed(&thread_id).await }).await;
    }
    async fn run_chat_closed(&self, thread_id: &str) {
        self.closed_threads.borrow_mut().insert(thread_id.to_owned());
        let own = |alias: &&Rc<Alias>| alias.thread_id.as_deref() == Some(thread_id);
        let box_ids: IndexSet<String> = self.all_aliases().iter().filter(own).map(|alias| alias.box_id.clone()).collect();
        let mut project_box_ids = IndexSet::new();
        for (project_box_id, placed) in self.placements.borrow().iter() {
            if placed.borrow().values().any(|placement| placement.thread_id == thread_id) {
                project_box_ids.insert(project_box_id.clone());
            }
        }
        // The aliases first, then their copies in a box project's box (which follow the aliases).
        self.schedule_all(&box_ids).await;
        self.schedule_all(&project_box_ids).await;
        let dir = agent_chat_thread_ssh_dir(&self.deps.base_dir, thread_id);
        if let Err(error) = fs::rm(&dir, RmOptions::new().recursive(true).force(true)).await {
            self.warn("agent SSH: a closed chat's ssh dir could not be deleted", &error, json!({ "threadId": thread_id }));
        }
    }
    /// The chat list is loaded (the daemon's session reattach finished): every chat that owns an alias but is no longer open loses them all, with its
    /// keys, pins, `ssh.keys` entries and thread `ssh/` dir, as if it had just closed.
    pub async fn chats_loaded(&self) {
        self.chats_known.set(true);
        let mut threads: IndexSet<String> = self.all_aliases().iter().filter_map(|alias| alias.thread_id.clone()).collect();
        for placed in self.placements.borrow().values() {
            threads.extend(placed.borrow().values().map(|placement| placement.thread_id.clone()));
        }
        threads.retain(|thread_id| !self.chat_open(thread_id));
        let closing: Vec<Promise<()>> = threads
            .into_iter()
            .map(|thread_id| {
                let this = self.rc();
                rt::spawn(async move { this.run_chat_closed(&thread_id).await })
            })
            .collect();
        for closed in closing {
            closed.await;
        }
    }
    /// A machine is about to be removed (while orq-agent is still connected): every alias of it is revoked and every line Orquester added to its
    /// `authorized_keys` removed.
    pub async fn machine_removing(&self, box_id: &str) {
        self.removed.borrow_mut().insert(box_id.to_owned());
        self.schedule(box_id).await;
    }
    /// [`MachineSshAccessPort::sync`]: the complete set of machine-level aliases.
    pub async fn sync_machines(&self, entries: Vec<MachineSshAccessEntry>) {
        let mut next: IndexMap<String, MachineSshAccessEntry> = IndexMap::new();
        for entry in entries {
            if agent_ssh_alias_name(&entry.alias).as_deref() != Some(&entry.alias) {
                self.log_warn("agent SSH: a machine alias name is not usable; skipped", json!({ "machineId": entry.machine_id }));
                continue;
            }
            // One alias per machine, and one machine per name.
            if !next.contains_key(&entry.box_id) && !next.values().any(|taken| taken.alias == entry.alias) {
                next.insert(entry.box_id.clone(), entry);
            }
        }
        let mut box_ids: IndexSet<String> = self.machine_entries.borrow().keys().cloned().collect();
        box_ids.extend(next.keys().cloned());
        self.machines_synced.set(true);
        self.machine_entries.replace(next);
        // Before `start` the set is only kept: start reconciles every box with it.
        if self.started.get() {
            self.schedule_all(&box_ids).await;
        }
    }
    /// The `agentPrefs.sshConfigInclude` setting changed: the line goes in or out at once.
    pub async fn set_include_enabled(&self, enabled: bool) {
        let this = self.rc();
        rt::spawn(async move { this.apply_include(enabled).await }).await;
    }

    /// An alias started or stopped working, or the command that opens it changed.
    pub fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription {
        self.changes.on(move |()| listener())
    }

    // The proxy (socket and project-box forwards)

    /// Authorize `request` and open its upstream: a chat's own alias, or a live machine-level one.
    pub async fn open_proxy(&self, request: SshProxyRequest) -> SshProxyOutcome {
        let name = &request.alias;
        let refused = |code, message: String, fix: Option<&str>| SshProxyOutcome::Refused(SshProxyRefusal { code, message, fix: fix.map(str::to_owned) });
        let found = self.all_aliases().into_iter().find(|candidate| candidate.alias == *name);
        let Some(alias) = found.filter(|alias| alias.ready.get() && self.still_wanted(alias)) else {
            let why = "its box was destroyed or given back, its time ran out, or it was revoked.";
            return refused(SshProxyErrorCode::AliasUnknown, format!("{name} is not a live Orquester alias: {why}"), None);
        };
        if alias.thread_id.is_some() && request.thread_id != alias.thread_id {
            return refused(SshProxyErrorCode::NotAllowed, format!("{name} belongs to another chat."), None);
        }
        let Some(connection) = self.deps.hub.get(&alias.box_id).filter(|connection| connection.connected()) else {
            let fix = "Wait for it to reconnect, or check that the machine is on.";
            return refused(SshProxyErrorCode::MachineOffline, format!("{name} is offline: orq-agent on it is not connected to Orquester."), Some(fix));
        };
        let built_in = connection.capabilities().contains(&BoxAgentCapability::SshServer);
        let via = alias.via.get().unwrap_or(if built_in { SshProxyVia::SshServer } else { SshProxyVia::Sshd });
        // The pins were taken for the other server: re-pin now (this connection still uses the pinned one).
        if (via == SshProxyVia::SshServer) != built_in {
            self.schedule(&alias.box_id).detach();
        }
        match via {
            SshProxyVia::SshServer => match connection.open_channel(BoxChannelSpec::Ssh).await {
                Ok(stream) => SshProxyOutcome::Open { via, stream },
                Err(_) => refused(SshProxyErrorCode::SshUnavailable, format!("orq-agent on {name} did not open its SSH server."), None),
            },
            SshProxyVia::Sshd => match connection.open_tcp(22, None).await {
                Ok(stream) => SshProxyOutcome::Open { via, stream },
                Err(_) => {
                    let fix = "Start sshd there, or update orq-agent to a build with its own SSH server.";
                    refused(SshProxyErrorCode::SshUnavailable, format!("Nothing answered on port 22 of {name}."), Some(fix))
                }
            },
        }
    }

    // Reconciling one box

    fn alias(&self, key: &str) -> Option<Rc<Alias>> {
        self.aliases.borrow().get(key).cloned()
    }
    fn all_aliases(&self) -> Vec<Rc<Alias>> {
        self.aliases.borrow().values().cloned().collect()
    }
    fn aliases_of(&self, box_id: &str) -> Vec<Rc<Alias>> {
        self.aliases.borrow().values().filter(|alias| alias.box_id == box_id).cloned().collect()
    }

    /// Schedule every box now, then wait for all of them.
    async fn schedule_all(&self, box_ids: &IndexSet<String>) {
        let runs: Vec<Promise<()>> = box_ids.iter().map(|box_id| self.schedule(box_id)).collect();
        for run in runs {
            run.await;
        }
    }

    /// Run (or join the queued run of) the box's reconcile. Never fails.
    fn schedule(&self, box_id: &str) -> Promise<()> {
        let tail = self.queues.borrow().get(box_id).cloned();
        if let Some(tail) = tail.as_ref().filter(|_| self.queued.borrow().contains(box_id)) {
            return tail.clone();
        }
        self.queued.borrow_mut().insert(box_id.to_owned());
        let (this, id) = (self.rc(), box_id.to_owned());
        let run = rt::spawn(async move {
            if let Some(tail) = tail {
                tail.await;
            }
            tick().await;
            this.queued.borrow_mut().shift_remove(&id);
            if let Err(error) = this.reconcile(&id).await {
                this.warn("agent SSH: reconciling a box failed", &error, json!({ "boxId": id }));
            }
        });
        self.queues.borrow_mut().insert(box_id.to_owned(), run.clone());
        let (this, id, done) = (self.rc(), box_id.to_owned(), run.clone());
        rt::spawn(async move {
            done.clone().await;
            let mut queues = this.queues.borrow_mut();
            if queues.get(&id).is_some_and(|last| last.ptr_eq(&done)) {
                queues.shift_remove(&id);
            }
        })
        .detach();
        run
    }

    async fn reconcile(&self, box_id: &str) -> Result<()> {
        let fresh = self.fresh.borrow_mut().shift_remove(box_id);
        let wanted = self.wanted(box_id);
        let mut revoked = self.aliases_of(box_id);
        revoked.retain(|alias| {
            let want = wanted.iter().find(|candidate| candidate.thread_id == alias.thread_id);
            want.is_none_or(|want| want.fixed_name.as_ref().is_some_and(|name| *name != alias.name))
        });
        for alias in &revoked {
            self.revoke_on_host(alias).await?;
        }
        for want in wanted {
            if let Some(existing) = self.alias(&key_of(box_id, want.thread_id.as_deref())) {
                existing.expires_at.set(want.expires_at);
                continue;
            }
            let (this, id, before) = (self.rc(), box_id.to_owned(), self.issuing.borrow().clone());
            let issued = rt::spawn(async move {
                before.await;
                if let Err(error) = this.issue_on_host(&id, &want).await {
                    this.warn("agent SSH: an alias could not be issued", &error, json!({ "boxId": id }));
                }
            });
            self.issuing.replace(issued.clone());
            issued.await;
        }
        self.sync_box(box_id, fresh).await?;
        self.write_known_hosts().await;
        // Chats in box projects: their copies follow (in the project box's own queue).
        let mut project_boxes = IndexSet::new();
        for alias in revoked.into_iter().chain(self.all_aliases()) {
            let Some(thread_id) = alias.thread_id.as_deref().filter(|_| alias.box_id == box_id) else { continue };
            project_boxes.extend(self.chat_project_box(thread_id).filter(|chat_box| chat_box != box_id));
            for (project_box_id, placed) in self.placements.borrow().iter() {
                if placed.borrow().contains_key(&alias.name) {
                    project_boxes.insert(project_box_id.clone());
                }
            }
        }
        for project_box_id in &project_boxes {
            self.schedule(project_box_id).detach();
        }
        self.reconcile_placements(box_id, fresh).await;
        self.arm_deadline();
        Ok(())
    }

    /// The aliases this box should have now.
    fn wanted(&self, box_id: &str) -> Vec<Wanted> {
        let record = self.deps.registry.get(box_id);
        let Some(record) = record.filter(|record| !GONE_STATES.contains(&record.state.as_str()) && !self.removed.borrow().contains(box_id)) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let thread_id = record.thread_id.clone().flatten().filter(|_| record.purpose == "temporary");
        if let Some(thread_id) = thread_id.filter(|thread_id| self.chat_open(thread_id)) {
            let expires_at = record.deadline_at.iter().flatten().find_map(|deadline| date::parse_ms(deadline));
            let has = self.aliases.borrow().contains_key(&key_of(box_id, Some(&thread_id)));
            let live = expires_at.is_none_or(|at| at > self.now());
            if live && (record.state == "ready" || (has && KEEP_STATES.contains(&record.state.as_str()))) {
                out.push(Wanted { thread_id: Some(thread_id), fixed_name: None, label: label_of(&record), expires_at });
            }
        }
        if let Some(entry) = self.machine_entries.borrow().get(box_id) {
            out.push(Wanted { thread_id: None, fixed_name: Some(entry.alias.clone()), label: entry.alias.clone(), expires_at: None });
        }
        out
    }

    fn still_wanted(&self, alias: &Alias) -> bool {
        let same = |want: &Wanted| want.thread_id == alias.thread_id && want.fixed_name.as_ref().is_none_or(|name| *name == alias.name);
        self.wanted(&alias.box_id).iter().any(same)
    }

    fn chat_open(&self, thread_id: &str) -> bool {
        !self.closed_threads.borrow().contains(thread_id) && (!self.chats_known.get() || self.deps.chats.is_open(thread_id))
    }

    /// The project box a chat's CLI runs in, or `None` for a host project.
    fn chat_project_box(&self, thread_id: &str) -> Option<String> {
        let project_path = self.deps.chats.project_path(thread_id).filter(|path| !path.is_empty())?;
        match self.deps.registry.locate(&project_path) {
            ProjectLocation::Box { box_id, .. } => Some(box_id),
            ProjectLocation::Host => None,
        }
    }

    /// A name no live alias holds (a machine-level name moves a chat's alias that held it aside).
    async fn claim_name(&self, want: &Wanted) -> Result<String> {
        if let Some(name) = &want.fixed_name {
            let holder = self.all_aliases().into_iter().find(|alias| alias.name == *name);
            if let Some(holder) = holder {
                self.revoke_on_host(&holder).await?;
                self.schedule(&holder.box_id).detach();
            }
            return Ok(name.clone());
        }
        let base = agent_ssh_alias_name(&want.label).unwrap_or_else(|| "box".to_owned());
        let taken = |name: &str| {
            self.aliases.borrow().values().any(|alias| alias.name == name) || self.machine_entries.borrow().values().any(|entry| entry.alias == name)
        };
        let mut index = 1;
        loop {
            let suffix = if index == 1 { String::new() } else { format!("-{index}") };
            // ASCII: characters are bytes.
            let name = format!("{}{suffix}", base[..base.len().min(40 - suffix.len())].trim_end_matches('-'));
            if !taken(&name) {
                return Ok(name);
            }
            index += 1;
        }
    }

    fn key_path(&self, thread_id: Option<&str>, alias: &str) -> String {
        match thread_id {
            None => machine_ssh_key_path(&self.deps.base_dir, alias),
            Some(thread_id) => agent_chat_thread_ssh_key_path(&self.deps.base_dir, thread_id, alias),
        }
    }

    async fn issue_on_host(&self, box_id: &str, want: &Wanted) -> Result<()> {
        let name = self.claim_name(want).await?;
        let alias = agent_ssh_alias(&name);
        let tag = AgentSshKeyTag { thread_id: want.thread_id.clone(), box_id: box_id.to_owned() };
        let key_path = self.key_path(want.thread_id.as_deref(), &alias);
        let public_path = format!("{key_path}.pub");
        if !fs::is_file(&key_path).await || !fs::is_file(&public_path).await {
            self.generate_key(&key_path, &agent_ssh_key_comment(&tag)?).await?;
        }
        let record = Rc::new(Alias {
            key: key_of(box_id, want.thread_id.as_deref()),
            name,
            alias,
            box_id: box_id.to_owned(),
            thread_id: want.thread_id.clone(),
            key_path,
            public_key: normalize_host_key(&fs::read_file_to_string(&public_path).await?),
            user: RefCell::default(),
            host_keys: RefCell::default(),
            via: Cell::default(),
            expires_at: Cell::new(want.expires_at),
            ready: Cell::default(),
        });
        self.aliases.borrow_mut().insert(record.key.clone(), record.clone());
        self.log_info("agent SSH: alias issued", &record);
        Ok(())
    }

    /// Forget an alias on this host: its config, key and pin. The box side follows in [`Self::sync_box`].
    async fn revoke_on_host(&self, alias: &Rc<Alias>) -> Result<()> {
        self.aliases.borrow_mut().shift_remove(&alias.key);
        if alias.ready.get() {
            self.changes.emit(&());
        }
        let files = [managed_ssh_config_path(&self.deps.home, &alias.name), alias.key_path.clone(), format!("{}.pub", alias.key_path)];
        self.serial_files(async move {
            for file in &files {
                remove(file).await?;
            }
            Ok(())
        })
        .await?;
        self.log_info("agent SSH: alias revoked", alias);
        Ok(())
    }

    /// The box side of every alias of a connected box: Phase 2 pushes the key set and pins the
    /// built-in server's host key; Phase 1 writes the tagged `authorized_keys` lines and pins sshd's
    /// host keys. Either way, tagged lines of this box that are no longer live are removed.
    async fn sync_box(&self, box_id: &str, fresh: bool) -> Result<()> {
        let aliases = self.aliases_of(box_id);
        let Some(connection) = self.deps.hub.get(box_id).filter(|connection| connection.connected()) else {
            // Away: what it had stays offered (connecting says it is offline); configs stay as written.
            // Its next connect applies the box side again (a revoked key's line goes then).
            self.applied.borrow_mut().shift_remove(box_id);
            return Ok(());
        };
        let built_in = connection.capabilities().contains(&BoxAgentCapability::SshServer);
        let keys: Vec<Value> = aliases.iter().map(|alias| json!([alias.key, alias.name, alias.public_key, alias.expires_at.get()])).collect();
        let signature = json!({ "builtIn": built_in, "hostKey": connection.ssh_host_key(), "user": connection.sys().user, "keys": keys }).to_string();
        if !fresh && self.applied.borrow().get(box_id) == Some(&signature) {
            return Ok(());
        }
        self.applied.borrow_mut().shift_remove(box_id);
        let mut via = None;
        let host_keys = match self.apply_box_side(&*connection, box_id, &aliases, built_in, &mut via).await {
            Ok(host_keys) => {
                self.applied.borrow_mut().insert(box_id.to_owned(), signature);
                host_keys
            }
            Err(error) => {
                self.warn("agent SSH: the box side could not be set up; its aliases are not offered until it reconnects", &error, json!({ "boxId": box_id }));
                Vec::new()
            }
        };
        let mut changed = false;
        for alias in &aliases {
            let was_ready = alias.ready.get();
            alias.user.replace(Some(connection.sys().user.clone()));
            alias.host_keys.replace(host_keys.clone());
            alias.via.set(via);
            alias.ready.set(!host_keys.is_empty() && alias.public_key.is_some());
            if let Err(error) = self.write_config(alias).await {
                alias.ready.set(false);
                self.warn("agent SSH: an alias config could not be written", &error, json!({ "boxId": box_id }));
            }
            changed |= alias.ready.get() != was_ready;
        }
        if changed {
            self.changes.emit(&());
        }
        Ok(())
    }

    /// The box requests of [`Self::sync_box`]: the host keys to pin. `via` is set as far as it got.
    async fn apply_box_side(
        &self,
        connection: &dyn BoxConnection,
        box_id: &str,
        aliases: &[Rc<Alias>],
        built_in: bool,
        via: &mut Option<SshProxyVia>,
    ) -> Result<Vec<String>> {
        let posix = connection.sys().os != BoxOs::Win32;
        let mut host_keys = Vec::new();
        if built_in {
            let mut keys = Vec::new();
            for alias in aliases {
                if let Some(public_key) = &alias.public_key {
                    let comment = agent_ssh_key_comment(&alias.tag())?;
                    keys.push(BoxSshAuthorizedKey { public_key: public_key.clone(), comment, expires_at: alias.expires_at.get() });
                }
            }
            connection.request(box_methods::SshKeys, BoxSshKeysParams { keys }, within()).await?;
            host_keys.extend(connection.ssh_host_key().and_then(|key| normalize_host_key(&key)));
            *via = Some(SshProxyVia::SshServer);
            if host_keys.is_empty() && !aliases.is_empty() {
                self.log_warn("agent SSH: orq-agent reported no SSH host key; its aliases are not offered", json!({ "boxId": box_id }));
            }
        } else if posix && !aliases.is_empty() {
            host_keys = self.read_sshd_host_keys(connection).await;
            *via = Some(SshProxyVia::Sshd);
            if host_keys.is_empty() {
                self.log_warn("agent SSH: no sshd host key on the box and no built-in SSH server; its aliases are not offered", json!({ "boxId": box_id }));
            }
        }
        if posix {
            self.write_authorized_keys(connection, box_id, if !built_in && !host_keys.is_empty() { aliases } else { &[] }).await?;
        }
        Ok(host_keys)
    }

    /// Phase 1: `~/.ssh/authorized_keys` of the work user holds exactly `aliases`' lines among this box's tagged ones.
    async fn write_authorized_keys(&self, connection: &dyn BoxConnection, box_id: &str, aliases: &[Rc<Alias>]) -> Result<()> {
        let ssh_dir = format!("{}/.ssh", connection.sys().home.trim_end_matches('/'));
        let mut path = format!("{ssh_dir}/authorized_keys");
        let exists = box_stat(connection, &path).await?.is_some();
        if !exists && aliases.is_empty() {
            return Ok(());
        }
        let mut content = String::new();
        if exists {
            path = connection.request(box_methods::FsRealpath, BoxPathParams { path }, within()).await?;
            let Some(read) = read_box_text(connection, &path, Some(MAX_BOX_FILE_BYTES)).await? else {
                // Written back from what was read, a file not read whole would lose the owner's keys.
                if !aliases.is_empty() {
                    return Err(Error::new("authorized_keys is not a regular file of at most 1 MiB; it is left as it is."));
                }
                self.log_warn("agent SSH: authorized_keys is not a regular file of at most 1 MiB; lines Orquester left there stay", json!({ "boxId": box_id }));
                return Ok(());
            };
            content = read;
        }
        let mut lines = Vec::new();
        for alias in aliases {
            if let Some(public_key) = &alias.public_key {
                lines.push(authorized_key_line(public_key, &agent_ssh_key_comment(&alias.tag())?, alias.expires_at.get())?);
            }
        }
        let live = |tag: &AgentSshKeyTag| aliases.iter().any(|alias| alias.thread_id == tag.thread_id);
        let next = rewrite_authorized_keys(&content, |tag| tag.box_id == box_id && !live(tag), &lines);
        if next == content {
            return Ok(());
        }
        if !exists {
            ensure_box_dir(connection, &ssh_dir).await?;
        }
        connection.write_file(&path, next.into(), private()).await
    }

    async fn read_sshd_host_keys(&self, connection: &dyn BoxConnection) -> Vec<String> {
        let files = self.deps.sshd_host_key_files.clone();
        let mut keys = Vec::new();
        for path in files.unwrap_or_else(|| SSHD_HOST_KEY_FILES.iter().map(|path| (*path).to_owned()).collect()) {
            let text = read_box_text(connection, &path, Some(MAX_BOX_FILE_BYTES)).await.ok().flatten();
            keys.extend(text.and_then(|text| normalize_host_key(&text)));
        }
        keys
    }

    // Box-project chats: the copies in their project box

    fn placement_of(&self, thread_id: &str, name: &str) -> Option<Rc<Placement>> {
        let placements = self.placements.borrow();
        placements.values().find_map(|placed| placed.borrow().get(name).filter(|placement| placement.thread_id == thread_id).cloned())
    }

    /// If `project_box_id` is a box project's box: its `~/.ssh/orquester/` holds the live aliases of its chats, and nothing else.
    async fn reconcile_placements(&self, project_box_id: &str, fresh: bool) {
        let record = self.deps.registry.get(project_box_id);
        let current: Placements = self.placements.borrow().get(project_box_id).cloned().unwrap_or_default();
        let connection = self.deps.hub.get(project_box_id);
        let is_project_box = record.is_some_and(|record| record.purpose == "project" && !GONE_STATES.contains(&record.state.as_str()));
        let mut wanted = if is_project_box { self.all_aliases() } else { Vec::new() };
        wanted.retain(|alias| {
            let in_this_box = |thread_id: &String| self.chat_project_box(thread_id).as_deref() == Some(project_box_id);
            alias.ready.get() && alias.box_id != project_box_id && alias.thread_id.as_ref().is_some_and(in_this_box)
        });
        // Nothing placed or wanted: only a project box that just connected is checked for leftovers.
        if current.borrow().is_empty() && wanted.is_empty() && !(fresh && is_project_box) {
            return;
        }
        // Gone (or not this project's box any more): the forwards stop; the files go with the box or are swept on its next connect.
        let mut changed = fresh;
        let placed: Vec<(String, Rc<Placement>)> = current.borrow().iter().map(|(name, placement)| (name.clone(), placement.clone())).collect();
        for (name, placement) in placed {
            if wanted.iter().any(|alias| alias.name == name && alias.thread_id.as_ref() == Some(&placement.thread_id)) {
                continue;
            }
            current.borrow_mut().shift_remove(&name);
            changed = true;
            _ = placement.forward.close().await;
        }
        let connection = connection.filter(|connection| connection.connected() && connection.sys().os != BoxOs::Win32);
        if let (Some(connection), Some(forwards)) = (connection, &self.deps.project_forwards)
            && let Err(error) = self.place(&*connection, &**forwards, project_box_id, &wanted, &current, fresh, changed).await
        {
            self.warn("agent SSH: a box project's ssh files could not be written", &error, json!({ "boxId": project_box_id }));
            // The next reconcile writes and sweeps everything again.
            self.fresh.borrow_mut().insert(project_box_id.to_owned());
        }
        if current.borrow().is_empty() {
            self.placements.borrow_mut().shift_remove(project_box_id);
        } else {
            self.placements.borrow_mut().insert(project_box_id.to_owned(), current);
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn place(
        &self,
        connection: &dyn BoxConnection,
        forwards: &dyn ProjectBoxForwardOpener,
        project_box_id: &str,
        wanted: &[Rc<Alias>],
        current: &Placements,
        fresh: bool,
        mut changed: bool,
    ) -> Result<()> {
        let home = connection.sys().home.trim_end_matches('/').to_owned();
        let dir = format!("{home}/.ssh/orquester");
        if wanted.is_empty() && box_stat(connection, &dir).await?.is_none() {
            return Ok(());
        }
        ensure_box_dir(connection, &format!("{home}/.ssh")).await?;
        ensure_box_dir(connection, &format!("{dir}/keys")).await?;
        for alias in wanted {
            let Some(thread_id) = alias.thread_id.clone() else { continue };
            let existing = current.borrow().get(&alias.name).cloned();
            let mut forward = existing.as_ref().map(|existing| existing.forward.clone());
            if let Some(open) = &forward
                && !open.alive().await
            {
                forward = None;
            }
            let forward = match forward {
                Some(forward) => forward,
                None => {
                    let upstream = self.upstream(alias.alias.clone(), thread_id.clone());
                    forwards.open(project_box_id, FORWARD_PREFERRED_PORT, upstream, ProjectBoxForwardOptions::default()).await?
                }
            };
            let key_file = format!("{dir}/keys/{}", alias.alias);
            let user = alias.user.borrow().clone();
            let conf = render_alias_config(&AliasConfig {
                alias: alias.alias.clone(),
                tag: alias.tag(),
                user: user.unwrap_or_else(|| connection.sys().user.clone()),
                identity_file: key_file.clone(),
                known_hosts_file: format!("{dir}/known_hosts"),
                transport: AliasTransport::Forward { port: forward.box_port() },
            })?;
            // Its pins too: the box's known_hosts is rewritten when the target's host key changed.
            let written = format!("{conf}\0{}\0{}", alias.key_path, alias.host_keys.borrow().join(","));
            let same = existing.as_ref().is_some_and(|existing| existing.written == written && Rc::ptr_eq(&existing.forward, &forward));
            if fresh || !same {
                connection.write_file(&key_file, fs::read_file(&alias.key_path).await?.into(), private()).await?;
                connection.write_file(&format!("{dir}/{}.conf", alias.name), conf.into(), private()).await?;
                changed = true;
            }
            let pinned = Cell::new(existing.is_some_and(|existing| existing.written == written && existing.pinned.get()));
            let placement = Placement { thread_id, alias: alias.alias.clone(), forward, home: home.clone(), written, pinned };
            current.borrow_mut().insert(alias.name.clone(), Rc::new(placement));
        }
        if changed {
            let mut pins = IndexMap::new();
            for alias in wanted.iter().filter(|alias| current.borrow().contains_key(&alias.name)) {
                pins.insert(alias.alias.clone(), alias.host_keys.borrow().clone());
            }
            connection.write_file(&format!("{dir}/known_hosts"), render_known_hosts(&pins).into(), private()).await?;
            for placement in current.borrow().values() {
                placement.pinned.set(true);
            }
            self.sweep_box_dir(connection, &dir, current).await?;
        }
        Ok(())
    }

    /// Each connection of a project box's forward goes through the checks of [`Self::open_proxy`].
    fn upstream(&self, alias: String, thread_id: String) -> ProjectBoxUpstream {
        let this = self.this.clone();
        Rc::new(move || {
            let request = SshProxyRequest { v: SSH_PROXY_PROTOCOL_VERSION, alias: alias.clone(), thread_id: Some(thread_id.clone()) };
            let this = this.clone();
            Box::pin(async move {
                match this.upgrade().ok_or_else(|| Error::new("Agent SSH is gone."))?.open_proxy(request).await {
                    SshProxyOutcome::Open { stream, .. } => Ok(stream),
                    SshProxyOutcome::Refused(refusal) => Err(Error::new(refusal.message)),
                }
            })
        })
    }

    /// Remove what `~/.ssh/orquester/` of a project box holds beyond its live placements.
    async fn sweep_box_dir(&self, connection: &dyn BoxConnection, dir: &str, live: &Placements) -> Result<()> {
        let confs: Vec<String> = live.borrow().keys().map(|name| format!("{name}.conf")).collect();
        let keys: Vec<String> = live.borrow().values().map(|placement| placement.alias.clone()).collect();
        let read = |path: String| connection.request(box_methods::FsReaddir, BoxPathParams { path }, within());
        let remove = |path: String| connection.request(box_methods::FsRm, BoxFsRmParams { path, recursive: Some(true), force: Some(true) }, within());
        let entries: Vec<BoxFsDirEntry> = read(dir.to_owned()).await?;
        for BoxFsDirEntry { name, .. } in entries {
            if name != "keys" && name != "known_hosts" && !confs.contains(&name) {
                remove(format!("{dir}/{name}")).await?;
            }
        }
        for BoxFsDirEntry { name, .. } in read(format!("{dir}/keys")).await? {
            if !keys.contains(&name) {
                remove(format!("{dir}/keys/{name}")).await?;
            }
        }
        Ok(())
    }

    // Host files

    fn host_command(&self, alias: &Alias) -> String {
        if self.include_active.get() {
            return format!("ssh {}", alias.alias);
        }
        format!("ssh -F {} {}", shell_word(&managed_ssh_config_path(&self.deps.home, &alias.name)), alias.alias)
    }

    async fn write_config(&self, alias: &Alias) -> Result<()> {
        if !self.aliases.borrow().contains_key(&alias.key) {
            return Ok(());
        }
        let path = managed_ssh_config_path(&self.deps.home, &alias.name);
        let user = alias.user.borrow().clone().filter(|_| alias.ready.get());
        let Some(user) = user else {
            return self.serial_files(async move { remove(&path).await }).await;
        };
        let mut command = vec![
            self.deps.helper_program.clone().unwrap_or_else(rt::process::exec_path),
            SSH_PROXY_HELPER_COMMAND.to_owned(),
            ssh_proxy_socket_path(&self.deps.base_dir),
            alias.alias.clone(),
        ];
        command.extend(alias.thread_id.clone());
        let content = render_alias_config(&AliasConfig {
            alias: alias.alias.clone(),
            tag: alias.tag(),
            user,
            identity_file: alias.key_path.clone(),
            known_hosts_file: self.known_hosts_path.clone(),
            transport: AliasTransport::Proxy { command },
        })?;
        self.serial_files(async move {
            if fs::read_file_to_string(&path).await.is_ok_and(|before| before == content) {
                return Ok(());
            }
            write_private_file(&path, &content).await
        })
        .await
    }

    /// The pins of every alias that has one, as one file.
    async fn write_known_hosts(&self) {
        let mut pins = IndexMap::new();
        for alias in self.all_aliases() {
            let host_keys = alias.host_keys.borrow().clone();
            if !host_keys.is_empty() {
                pins.insert(alias.alias.clone(), host_keys);
            }
        }
        let content = render_known_hosts(&pins);
        let path = self.known_hosts_path.clone();
        let written = self.serial_files(async move {
            let before = fs::read_file_to_string(&path).await.ok();
            if before.as_ref() == Some(&content) || (before.is_none() && content.is_empty()) {
                return Ok(());
            }
            write_private_file(&path, &content).await
        });
        if let Err(error) = written.await {
            self.warn("agent SSH: the pinned host keys could not be written", &error, json!({}));
        }
    }

    async fn generate_key(&self, key_path: &str, comment: &str) -> Result<()> {
        let dir = path::dirname(key_path);
        fs::mkdir(&dir, private_dir()).await?;
        fs::chmod(&dir, 0o700).await?;
        let tmp = format!("{key_path}.tmp-{}", random_hex(4));
        let tmp_public = format!("{tmp}.pub");
        let made = async {
            let args = ["-q", "-t", "ed25519", "-N", "", "-C", comment, "-f", &tmp];
            let running = exec_file("ssh-keygen", &args, ExecFileOptions { timeout: 30_000, ..Default::default() });
            // Only a child that never started for its arguments fails as it is.
            let Some(child) = running.child.clone() else { return running.await.map(|_| ()) };
            child.stdin().end();
            running.await.map_err(|error| {
                let status = error.downcast_ref::<ExecException>().and_then(|failed| failed.exit_code).map(|code| code.to_string());
                let code = error.code().map(str::to_owned).or(status);
                Error::new(format!("ssh-keygen failed ({})", code.as_deref().unwrap_or("error")))
            })?;
            fs::chmod(&tmp, 0o600).await?;
            fs::chmod(&tmp_public, 0o600).await?;
            fs::rename(&tmp_public, &format!("{key_path}.pub")).await?;
            fs::rename(&tmp, key_path).await
        }
        .await;
        remove(&tmp).await?;
        remove(&tmp_public).await?;
        made
    }

    /// Read back the managed configs of a previous run: each one ours keeps its name, key and pins.
    async fn recover(&self) -> Result<()> {
        let Ok(names) = fs::readdir(&self.config_dir).await else { return Ok(()) };
        let mut pins = parse_known_hosts(&fs::read_file_to_string(&self.known_hosts_path).await.unwrap_or_default());
        for file in names {
            let Some(name) = file.strip_suffix(".conf") else { continue };
            let path = path::join(&[&self.config_dir, &file]);
            let parsed = parse_managed_config(&fs::read_file_to_string(&path).await.unwrap_or_default());
            let ours = parsed.filter(|parsed| parsed.alias == agent_ssh_alias(name));
            let Some(parsed) = ours else { continue };
            let AgentSshKeyTag { thread_id, box_id } = parsed.tag;
            let key_path = self.key_path(thread_id.as_deref(), &parsed.alias);
            let public_key = normalize_host_key(&fs::read_file_to_string(&format!("{key_path}.pub")).await.unwrap_or_default());
            let key = key_of(&box_id, thread_id.as_deref());
            if self.aliases.borrow().contains_key(&key) || public_key.is_none() || !fs::is_file(&key_path).await {
                // A config without its key (or a second one for the same chat and box) is of no use.
                remove(&path).await?;
                continue;
            }
            let host_keys = pins.shift_remove(&parsed.alias).unwrap_or_default();
            let alias = Rc::new(Alias {
                key: key.clone(),
                name: name.to_owned(),
                alias: parsed.alias,
                box_id,
                thread_id,
                key_path,
                public_key,
                ready: Cell::new(!host_keys.is_empty() && parsed.user.is_some()),
                user: RefCell::new(parsed.user),
                host_keys: RefCell::new(host_keys),
                via: Cell::default(),
                expires_at: Cell::default(),
            });
            self.aliases.borrow_mut().insert(key, alias);
        }
        // The machine-level entries come from the registry's first sync; until then theirs stay as read.
        if !self.machines_synced.get() {
            let mut entries = self.machine_entries.borrow_mut();
            for alias in self.all_aliases().iter().filter(|alias| alias.thread_id.is_none()) {
                entries.entry(alias.box_id.clone()).or_insert_with(|| MachineSshAccessEntry {
                    machine_id: String::new(),
                    box_id: alias.box_id.clone(),
                    alias: alias.name.clone(),
                });
            }
        }
        Ok(())
    }

    async fn apply_include(&self, enabled: bool) {
        // Off at once: until the line is surely in, agents are shown the `-F` form, which always works.
        self.include_active.set(false);
        let home = self.deps.home.clone();
        match self.serial_files(async move { apply_ssh_config_include(&home, enabled).await }).await {
            Ok(()) => self.include_active.set(enabled),
            Err(error) => {
                let change = if enabled { "added to" } else { "removed from" };
                self.warn(&format!("agent SSH: the Include line could not be {change} ~/.ssh/config"), &error, json!({}));
            }
        }
        self.changes.emit(&());
    }

    /// Host file work, one at a time in the order asked.
    fn serial_files(&self, run: impl Future<Output = Result<()>> + 'static) -> Promise<Result<()>> {
        let before = self.files.borrow().clone();
        let result = rt::spawn(async move {
            before.await;
            tick().await;
            run.await
        });
        let done = result.clone();
        self.files.replace(rt::spawn(async move {
            _ = done.await;
        }));
        result
    }

    /// One timer for the next alias deadline: its box is reconciled then (the box's own destroy usually comes first).
    fn arm_deadline(&self) {
        if let Some(timer) = self.deadline_timer.take() {
            timer.clear();
        }
        if !self.started.get() || self.unsubscribers.borrow().is_empty() {
            return;
        }
        let now = self.now();
        let next = self.aliases.borrow().values().filter_map(|alias| alias.expires_at.get()).filter(|at| *at > now).min();
        let Some(next) = next else { return };
        let this = self.this.clone();
        let timer = set_timeout((next - now + 1).min(MAX_TIMER_MS), move || {
            let Some(this) = this.upgrade() else { return };
            this.deadline_timer.replace(None);
            let due = this.now();
            for alias in this.all_aliases() {
                if alias.expires_at.get().is_some_and(|at| at <= due) {
                    this.schedule(&alias.box_id).detach();
                }
            }
            this.arm_deadline();
        });
        self.deadline_timer.replace(Some(timer.unref()));
    }

    fn warn(&self, message: &str, error: &Error, mut meta: Value) {
        meta["error"] = error.message().into();
        self.log_warn(message, meta);
    }
    fn log_warn(&self, message: &str, meta: Value) {
        if let (Some(logger), Value::Object(meta)) = (&self.deps.logger, &meta) {
            logger.warn(message, meta);
        }
    }
    fn log_info(&self, message: &str, alias: &Alias) {
        if let (Some(logger), Value::Object(meta)) = (&self.deps.logger, &json!({ "alias": alias.alias, "boxId": alias.box_id, "threadId": alias.thread_id })) {
            logger.info(message, meta);
        }
    }
}

/// What an alias of a box is named after: the owner's name for their machine, else the box id (`orq-<id>` like the instance).
fn label_of(record: &StoredBox) -> String {
    let machine_name = record.machine_name.as_ref().filter(|name| record.provider == "byo" && !name.is_empty());
    machine_name.unwrap_or(&record.id).clone()
}

/// What the temporary-box tools read (`TemporaryBoxesConnection::ssh`).
#[async_trait(?Send)]
impl TemporaryBoxSsh for AgentSsh {
    fn alias_for(&self, thread_id: &str, box_id: &str) -> Option<TemporaryBoxSshAlias> {
        AgentSsh::alias_for(self, thread_id, box_id)
    }
    async fn settled(&self, thread_id: &str, box_id: &str) -> Result<Option<TemporaryBoxSshAlias>> {
        Ok(AgentSsh::settled(self, thread_id, box_id).await)
    }
}

/// The machines registry's port onto the agent SSH service (`machines/ports.rs`).
pub fn create_machine_ssh_access(agent_ssh: Rc<AgentSsh>) -> Rc<dyn MachineSshAccessPort> {
    Rc::new(MachineSshAccess(agent_ssh))
}

struct MachineSshAccess(Rc<AgentSsh>);
#[async_trait(?Send)]
impl MachineSshAccessPort for MachineSshAccess {
    async fn sync(&self, entries: Vec<MachineSshAccessEntry>) -> Result<()> {
        self.0.sync_machines(entries).await;
        Ok(())
    }
    fn machine_alias(&self, box_id: &str, thread_id: Option<&str>) -> Option<MachineSshAlias> {
        self.0.machine_alias_for(box_id, thread_id).map(|AgentSshAliasInfo { alias, command }| MachineSshAlias { alias, command })
    }
    fn chat_alias(&self, thread_id: &str, box_id: &str) -> Option<MachineSshAlias> {
        self.0.alias_for(thread_id, box_id).map(|AgentSshAliasInfo { alias, command }| MachineSshAlias { alias, command })
    }
    fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription {
        self.0.on_change(listener)
    }
}
