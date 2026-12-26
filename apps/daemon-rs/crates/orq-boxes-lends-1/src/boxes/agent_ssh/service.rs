//! Port of apps/daemon/src/boxes/agent-ssh/service.ts
//!
//! Direct SSH for agents (spec docs/superpowers/specs/2026-11-22-tailnet-machines-and-agent-ssh-design.md §4.3):
//! `ssh orq-<name>` (and scp, rsync, git, `docker -H ssh://`) from an agent's bash reaches a
//! box its chat owns, or a Free-use machine, through the daemon's `BoxConnection` to `orq-agent`. No
//! public IP, no inbound port, and no SSH from the daemon to anything.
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
//! Security (spec §7.3): agents run as the daemon's user and can read the appdir; the per-chat
//! scoping is bookkeeping and cleanup, not isolation. No key, config body or host key is logged.
use super::proxy_server::SshProxyOutcome;
use async_trait::async_trait;
use orq_api_5::api_pkg::SshProxyRequest;
use orq_boxes_1::boxes::contracts::{BoxHub, BoxRegistry};
use orq_boxes_service_2::machines::ports::{MachineSshAccessEntry, MachineSshAccessPort};
use orq_boxes_temporary_1::boxes::temporary::contract::{TemporaryBoxSsh, TemporaryBoxSshAlias};
use orq_boxes_temporary_1::boxes::temporary::project_forwards::ProjectBoxForwardOpener;
use rt::{LocalBoxFuture, Result};
use serde_json::{Map, Value};
use std::rc::{Rc, Weak};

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
    /// That program's first argument (TS `helperPath`). Default [`SSH_PROXY_HELPER_COMMAND`](super::ssh_proxy_helper::SSH_PROXY_HELPER_COMMAND).
    pub helper_command: Option<String>,
    /// Default `ssh-keygen` (from PATH).
    pub ssh_keygen: Option<String>,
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
            helper_command: None,
            ssh_keygen: None,
            sshd_host_key_files: None,
            now: None,
            logger: None,
        }
    }
}

/// The aliases of every box (see the module doc). Its async methods carry on to their end even when the caller drops them.
pub struct AgentSsh {
    this: Weak<Self>,
    deps: AgentSshDeps,
}
impl AgentSsh {
    /// Starts nothing: [`Self::sync_machines`] before [`Self::start`] only keeps the set.
    pub fn new(deps: AgentSshDeps) -> Rc<Self> {
        Rc::new_cyclic(|this| Self { this: this.clone(), deps })
    }

    // Lifecycle

    /// Read the managed configs back, open the proxy socket, follow boxes and connections, reconcile every box.
    pub async fn start(&self) -> Result<()> {
        todo!()
    }
    /// Daemon stop: the socket closes; configs and keys stay for the next start (the helper says Orquester is not running meanwhile).
    pub async fn stop(&self) {
        todo!()
    }

    // Callers

    /// The chat's live alias for a box, as the chat must type it; `None` when it has none (yet).
    pub fn alias_for(&self, thread_id: &str, box_id: &str) -> Option<AgentSshAliasInfo> {
        todo!()
    }
    /// A machine-level alias of a box (for `list_machines`), as any chat on the host types it.
    pub fn machine_alias(&self, box_id: &str) -> Option<AgentSshAliasInfo> {
        todo!()
    }
    /// [`Self::alias_for`] once the box's alias work in flight is done (bounded): `create_box` answers with it.
    pub async fn settled(&self, thread_id: &str, box_id: &str) -> Option<AgentSshAliasInfo> {
        todo!()
    }
    /// A chat closed: every alias of it is revoked and its thread `ssh/` dir deleted.
    pub async fn chat_closed(&self, thread_id: &str) {
        todo!()
    }
    /// The chat list is loaded (the daemon's session reattach finished): every chat that owns an alias but is no longer open loses them all, with its
    /// keys, pins, `ssh.keys` entries and thread `ssh/` dir, as if it had just closed.
    pub async fn chats_loaded(&self) {
        todo!()
    }
    /// A machine is about to be removed (while orq-agent is still connected): every alias of it is revoked and every line Orquester added to its
    /// `authorized_keys` removed.
    pub async fn machine_removing(&self, box_id: &str) {
        todo!()
    }
    /// [`MachineSshAccessPort::sync`]: the complete set of machine-level aliases.
    pub async fn sync_machines(&self, entries: Vec<MachineSshAccessEntry>) {
        todo!()
    }
    /// The `agentPrefs.sshConfigInclude` setting changed: the line goes in or out at once.
    pub async fn set_include_enabled(&self, enabled: bool) {
        todo!()
    }

    // The proxy (socket and project-box forwards)

    /// Authorize `request` and open its upstream: a chat's own alias, or a live machine-level one.
    pub async fn open_proxy(&self, request: SshProxyRequest) -> SshProxyOutcome {
        todo!()
    }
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
}
