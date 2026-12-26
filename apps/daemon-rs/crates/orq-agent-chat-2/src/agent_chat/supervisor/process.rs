//! The host processes: tokens, sockets, clients, launch environment, spawn, readiness and confirmed kills (`supervisor.ts`).
use super::{AgentHostEnvInput, AgentHostState, AgentHostSupervisor, NewServiceSessionOptions, ProbeOutcome};
use crate::agent_chat::host_client::{AgentHostClient, AgentHostClientOptions};
use crate::agent_chat::host_registry::write_foreign_threads;
use indexmap::{IndexMap, IndexSet};
use orq_agent_host_support_1::agent_host::host_protocol::{
    AGENT_HOST_ENV, AGENT_HOST_PREPARED_TIMEOUT_MS, AgentHostHealthResponse, agent_host_service_session,
};
use orq_config_3::config_pkg::{agent_host_foreign_threads_path, agent_host_socket_path, agent_host_token_path};
use rt::path::dirname;
use rt::process::{SIGKILL, Signal};
use rt::{Error, fs, str16};
use std::rc::Rc;

/// The subcommand of this binary that runs an agent host (TS: `--import tsx <agent-host/main.ts>`), before `--appdir <appdir>`.
pub const AGENT_HOST_SUBCOMMAND: &str = "agent-host";

/// Spawn→readiness poll interval. The gate can take a moment to open.
const SPAWN_PROBE_INTERVAL_MS: i64 = 250;

/// How long the daemon waits for a stopped host to actually EXIT before killing its tmux session. `/stop` returns once the
/// continuation markers are written; the teardown that follows closes the socket first, then stops every provider child (each with a
/// 2 s kill grace, adapters in sequence), and only then writes the last `session.exited`. The wait is on the process (the service
/// session ends when its command does), never on the socket going quiet, which is the FIRST step of that teardown, not the last (owner
/// incident 2026-09-23: the session was killed ~400 ms after `/stop`, one "Task stopped" row landed out of five, and the other
/// threads got no notice at all). T3's `TERMINATE_GRACE_MS` is 5 s against a socket that stays up through its teardown; ours is
/// generous because a wedged child costs the full grace.
pub(super) const HOST_EXIT_GRACE_MS: i64 = 30_000;
const HOST_EXIT_POLL_MS: i64 = 100;

/// I1/I4: how long a killed host has to be confirmed gone (its tmux session ended or its direct child exited, and its socket silent)
/// before the kill is escalated (SIGKILL, the session killed again), and again after that before the kill counts as unconfirmed. A
/// direct child's SIGTERM teardown is bounded at 3 s by the host itself.
const HOST_KILL_GRACE_MS: i64 = 10_000;

impl AgentHostSupervisor {
    /// The token the primary's client authenticates with. `None` before the first adoption/spawn.
    pub fn current_token(&self) -> Option<String> {
        self.tokens.borrow().get(&self.primary_generation.get()).cloned()
    }

    /// Every live host's token: the primary's and each retiring one's. A host calls back on the daemon's socket with its own (design
    /// 2026-10-14 §1.1), so each must be accepted. Never logged.
    pub fn host_tokens(&self) -> Vec<String> {
        let mut live = IndexSet::from([self.primary_generation.get()]);
        live.extend(self.retiring.borrow().keys());
        live.extend(self.switch_keeps.borrow().as_ref().map(|keeps| keeps.starting));
        let tokens = self.tokens.borrow();
        live.iter().filter_map(|generation| tokens.get(generation).cloned()).collect()
    }

    /// The plain client of host `generation`: its own socket and token, no routing. What the adapters probe, stop, retire and adopt
    /// through, and each [`HostEndpoint::client`](crate::agent_chat::host_directory::HostEndpoint).
    pub fn client_for(&self, generation: i64) -> Rc<AgentHostClient> {
        let known = self.clients.borrow().get(&generation).cloned();
        known.unwrap_or_else(|| {
            let tokens = self.tokens.clone();
            let options = AgentHostClientOptions {
                socket_path: self.socket_path_of(generation),
                token: Rc::new(move || tokens.borrow().get(&generation).cloned()),
            };
            let client = match &self.opts.create_client {
                Some(create) => create(options),
                None => Rc::new(AgentHostClient::new(options)),
            };
            self.clients.borrow_mut().insert(generation, client.clone());
            client
        })
    }

    /// The primary's plain client, for the global calls a pending restart makes (the goal hold).
    pub fn primary_client(&self) -> Rc<AgentHostClient> {
        self.client_for(self.primary_generation.get())
    }

    /// Pids the `/api/system/processes/kill` guard must refuse (§3.1 "Kill guard"): every host. With tmux the host lives in the
    /// `orqsvc-` service session the guard already excludes; without it the host is a plain daemon child and would otherwise be a
    /// legal target. **Provider children stay legal targets**: only the host itself is protected.
    pub fn protected_pids(&self) -> Vec<i64> {
        let primary = self.primary_generation.get();
        let handles = self.direct_handles.borrow();
        let mut pids = vec![handles.get(&primary).and_then(|handle| handle.pid()), self.health.borrow().as_ref().map(|health| health.pid)];
        pids.extend(handles.iter().filter(|(generation, _)| **generation != primary).map(|(_, handle)| handle.pid()));
        pids.extend(self.retiring.borrow().values().map(|host| host.health.borrow().as_ref().map(|health| health.pid)));
        pids.into_iter().flatten().filter(|pid| *pid > 0).collect::<IndexSet<_>>().into_iter().collect()
    }

    pub(super) fn host_pid(&self) -> Option<i64> {
        let handle = self.direct_handles.borrow().get(&self.primary_generation.get()).cloned();
        handle.and_then(|handle| handle.pid()).or_else(|| self.health.borrow().as_ref().map(|health| health.pid))
    }

    /// Whether a host's process still exists: its tmux service session (which ends with its command), or the direct child. A host
    /// adopted from outside our session reads as not alive, so it is restarted as before. A tmux that cannot tell reads as alive: a
    /// death is never assumed (I1).
    pub(super) async fn host_process_alive(&self, generation: i64) -> bool {
        match &self.opts.adapters.tmux {
            Some(tmux) => tmux.has_service_session(&agent_host_service_session(generation)).await.unwrap_or(true),
            None => self.direct_child_alive(generation),
        }
    }

    fn direct_child_alive(&self, generation: i64) -> bool {
        let handle = self.direct_handles.borrow().get(&generation).cloned();
        handle.is_some_and(|handle| handle.is_alive() == Some(true))
    }

    /// Poll until host `generation` is GONE (its process has exited and its socket no longer answers), bounded by `grace_ms`. True
    /// when it is gone.
    pub(super) async fn await_host_exit(&self, generation: i64, grace_ms: i64) -> bool {
        let deadline = self.now() + grace_ms;
        loop {
            if self.host_gone(generation).await {
                return true;
            }
            if self.now() >= deadline {
                if grace_ms == HOST_EXIT_GRACE_MS {
                    self.warn("agent host did not exit within the drain grace; killing it");
                }
                return false;
            }
            (self.opts.adapters.sleep)(HOST_EXIT_POLL_MS).await;
        }
    }

    /// "Gone" is the process, not the listener: the host closes its socket FIRST and stops its provider children after, so a quiet
    /// socket still has a teardown running behind it. Under tmux the service session ends when its command exits; the direct child
    /// reports its own exit. The socket is checked as well, so a host running outside our session (a developer's hand-started one) is
    /// never mistaken for an exited one. tmux itself failing to answer: not known to be gone (I1).
    async fn host_gone(&self, generation: i64) -> bool {
        !self.host_process_alive(generation).await && !self.probe(generation).await.is_ok()
    }

    /// Regenerate the token (only ever after the previous host is gone: §3.1's "regenerated only when no host is alive"), spawn, and
    /// poll READINESS, not the socket.
    pub(super) async fn spawn_and_wait(&self, kill_first: bool) -> bool {
        if let Some(reason) = self.unstoppable_reason() {
            // I1: the new host would own every chat that one may still be writing.
            self.set_state(AgentHostState::Error, Some(reason.clone()));
            self.error(&format!("{reason}; not starting an agent host until it is"));
            return false;
        }
        self.set_state(AgentHostState::Starting, None);
        *self.health.borrow_mut() = None;
        // Both steps fail on ordinary operational failures: a full disk on the token write, and `tmux new-session` exiting non-zero
        // because a kill raced the respawn ("duplicate session: orqsvc-agent-host"), the cwd vanished, or the tmux socket died.
        // Neither may escape: the contract is "latch error and retry", never "exit".
        let primary = self.primary_generation.get();
        let spawned = async {
            // I5 (spec 2026-11-01 P2.5): the registry names this host before it exists.
            if !self.persist_registry().await {
                return Err(Error::new("the agent host registry could not be written"));
            }
            // The token is regenerated AFTER the kill, immediately before the new session: §3.1 says "regenerated only when no host is
            // alive", and rewriting it while the old host still answers would leave the daemon unable to authenticate to the host it
            // is waiting on.
            self.spawn(primary, kill_first).await
        };
        if let Err(error) = spawned.await {
            // `stopped`, not `error`: a duplicate-session or a transient tmux failure must stay retryable. `check_health` counts the
            // attempt and latches `error` only at MAX_RESPAWNS, which is the documented cap.
            self.set_state(AgentHostState::Stopped, Some(format!("agent host spawn failed: {}", error.message())));
            self.error(&format!("agent host spawn failed {error:?}"));
            return false;
        }
        match self.probe_until_ready(self.primary_generation.get()).await {
            ProbeOutcome::Healthy { health } => {
                self.adopt(&health);
                true
            }
            ProbeOutcome::Rejected => {
                self.set_state(AgentHostState::Foreign, Some("another process owns the agent host socket".into()));
                false
            }
            _ => {
                self.set_state(AgentHostState::Stopped, Some("agent host did not reach readiness".into()));
                false
            }
        }
    }

    /// Start host `generation`: its own tmux service session (or direct child), socket and token (spec 2026-11-01 P2.2), regenerating
    /// the token after the kill. With hosts retiring, it boots with a foreign-threads file naming every thread they own (I3), so it
    /// never touches one.
    pub(super) async fn spawn(&self, generation: i64, kill_first: bool) -> rt::Result<()> {
        let args = vec![AGENT_HOST_SUBCOMMAND.to_owned(), "--appdir".to_owned(), self.opts.appdir.clone()];
        let session = agent_host_service_session(generation);
        let tmux = self.opts.adapters.tmux.clone();
        match &tmux {
            Some(tmux) if kill_first => {
                let _ = tmux.kill_service_session(&session).await;
            }
            Some(_) => {}
            None => {
                // No-tmux hosts (Windows, stock macOS dev): a direct child that dies with the daemon (§3.1). The §3.3 reconcile recovers
                // on the next boot.
                let previous = self.direct_handles.borrow_mut().shift_remove(&generation);
                if let Some(previous) = previous {
                    previous.kill(None);
                }
            }
        }
        let token = self.regenerate_token(generation).await?;
        self.tokens.borrow_mut().insert(generation, token);
        let env = self.host_env(generation).await?;
        let bin = self.opts.node_bin.clone();
        if let Some(tmux) = tmux {
            return tmux.new_service_session(NewServiceSessionOptions { name: session, cwd: self.opts.cwd.clone(), env, bin, args }).await;
        }
        let handle = (self.opts.adapters.spawn_direct)(&bin, &args, &env)?;
        self.direct_handles.borrow_mut().insert(generation, handle);
        Ok(())
    }

    /// The launch environment of host `generation` (§8, P2.3 R15): the daemon's explicit one, with this generation's socket, token
    /// file and number, and, while other hosts own threads, the foreign-threads file, written here. Generation 0 alone, as before
    /// generations, names none.
    async fn host_env(&self, generation: i64) -> rt::Result<IndexMap<String, String>> {
        let mut env = self.opts.env.clone();
        env.insert(AGENT_HOST_ENV.token_path.to_owned(), self.token_path_of(generation));
        env.insert(AGENT_HOST_ENV.generation.to_owned(), generation.to_string());
        if generation != 0 {
            env.insert(AGENT_HOST_ENV.socket.to_owned(), self.socket_path_of(generation));
        }
        let (foreign, others) = {
            let mut foreign: IndexSet<String> = IndexSet::new();
            let retiring = self.retiring.borrow();
            for host in retiring.values().filter(|host| host.generation != generation) {
                foreign.extend(host.owned.borrow().iter().cloned());
            }
            let keeps = self.switch_keeps.borrow();
            if let Some(keeps) = keeps.as_ref().filter(|keeps| keeps.generation != generation) {
                foreign.extend(keeps.thread_ids.iter().cloned());
            }
            // A thread whose adoption is pending reaches the new host through `/adopt` (which sweeps what its previous host left
            // running), not through its boot reconcile.
            foreign.extend(self.pending_adoption_ids.borrow().iter().cloned());
            (foreign, !retiring.is_empty() || keeps.is_some())
        };
        if others || generation != 0 || !foreign.is_empty() {
            let path = agent_host_foreign_threads_path(&self.opts.appdir, generation);
            write_foreign_threads(&path, foreign).await?;
            env.insert(AGENT_HOST_ENV.foreign_threads.to_owned(), path);
        }
        Ok(env)
    }

    /// Poll until the host answers `/health` (which it does only once its command gate is open) or the prepared deadline lapses. A
    /// bare probe right after a spawn races the bind, so every spawn→verdict path must come through here.
    pub(super) async fn probe_until_ready(&self, generation: i64) -> ProbeOutcome {
        let deadline = self.now() + AGENT_HOST_PREPARED_TIMEOUT_MS;
        loop {
            let last = self.probe(generation).await;
            // A token rejection cannot resolve itself by waiting.
            if last.is_ok() || last == ProbeOutcome::Rejected || self.now() >= deadline {
                return last;
            }
            (self.opts.adapters.sleep)(SPAWN_PROBE_INTERVAL_MS).await;
        }
    }

    /// `/health` of host `generation`, authenticated.
    pub(super) async fn probe(&self, generation: i64) -> ProbeOutcome {
        (self.opts.adapters.probe)(generation).await
    }

    pub(super) fn adopt(&self, health: &AgentHostHealthResponse) {
        // A moved revision means the host refreshed a provider snapshot on its own (§4.6.4). A host restart resets the counter, and the
        // instance id changing is itself a "re-read everything" signal, so only compare within one instance.
        let previous_revision = {
            let previous = self.health.borrow();
            previous.as_ref().filter(|previous| previous.host_instance_id == health.host_instance_id).and_then(|h| h.providers_revision)
        };
        let moved = health.providers_revision.zip(previous_revision).is_some_and(|(now, before)| now != before);
        if let (true, Some(on_providers_revision)) = (moved, &self.opts.adapters.on_providers_revision) {
            on_providers_revision();
        }
        *self.health.borrow_mut() = Some(health.clone());
        self.respawn_attempts.set(0);
        self.next_respawn_at.set(0);
        self.missed_probes.set(0);
        if !self.is_stale(health) {
            self.pending_version_restart.set(false);
            self.pending_restart_since.set(None);
            self.clear_grace_timer();
        }
        self.set_state(AgentHostState::Healthy, None);
    }

    pub(super) async fn read_token(&self, generation: i64) -> Option<String> {
        let raw = fs::read_file_to_string(&self.token_path_of(generation)).await.ok()?;
        Some(str16::trim(&raw).to_owned()).filter(|token| !token.is_empty())
    }

    /// 0600, written atomically. Only ever called when no host of `generation` is alive (§3.1).
    async fn regenerate_token(&self, generation: i64) -> rt::Result<String> {
        let path = self.token_path_of(generation);
        let token = rt::base64::encode_url(rt::crypto::random_bytes(32));
        let tmp = format!("{path}.tmp");
        fs::mkdir(&dirname(&path), fs::MkdirOptions::RECURSIVE).await?;
        fs::write_file_with(&tmp, format!("{token}\n"), fs::WriteFileOptions::default().mode(0o600)).await?;
        let _ = fs::chmod(&tmp, 0o600).await;
        fs::rename(&tmp, &path).await?;
        Ok(token)
    }

    pub(super) fn token_path_of(&self, generation: i64) -> String {
        if generation == 0 { self.opts.token_path.clone() } else { agent_host_token_path(&self.opts.appdir, generation) }
    }

    pub(super) fn platform(&self) -> &str {
        self.opts.platform.as_deref().unwrap_or(rt::process::platform())
    }

    pub(super) fn socket_path_of(&self, generation: i64) -> String {
        let legacy = self.opts.env.get(AGENT_HOST_ENV.socket).filter(|path| generation == 0 && !path.is_empty());
        legacy.cloned().unwrap_or_else(|| agent_host_socket_path(&self.opts.appdir, self.platform(), generation))
    }

    /// Kill host `generation` (its tmux service session, or its direct child) and wait until it is confirmed gone (I1/I4: nothing
    /// moves its threads while it may still write them, and a direct child's SIGTERM teardown writes them). Not gone within
    /// [`HOST_KILL_GRACE_MS`]: SIGKILL, the session killed again, and as long again. False when its death still is not confirmed.
    pub(super) async fn kill_host(&self, generation: i64) -> bool {
        self.kill_once(generation, None).await;
        let mut gone = self.await_host_exit(generation, HOST_KILL_GRACE_MS).await;
        if !gone {
            self.warn(&format!("agent host {generation} did not exit after it was killed; killing it with SIGKILL"));
            self.kill_once(generation, Some(SIGKILL)).await;
            gone = self.await_host_exit(generation, HOST_KILL_GRACE_MS).await;
        }
        if gone {
            self.direct_handles.borrow_mut().shift_remove(&generation);
        }
        gone
    }

    async fn kill_once(&self, generation: i64, signal: Option<Signal>) {
        if let Some(tmux) = &self.opts.adapters.tmux {
            let session = agent_host_service_session(generation);
            if let Err(error) = tmux.kill_service_session(&session).await {
                self.warn(&format!("tmux could not kill {session} {error:?}"));
            }
        }
        let handle = self.direct_handles.borrow().get(&generation).cloned();
        if let Some(handle) = handle {
            handle.kill(signal);
        }
    }

    /// R27: a gone host's socket, token and foreign file, and what the daemon held of it.
    pub(super) async fn remove_host_files(&self, generation: i64) {
        let mut paths = vec![self.token_path_of(generation), agent_host_foreign_threads_path(&self.opts.appdir, generation)];
        if self.platform() != "win32" {
            paths.push(self.socket_path_of(generation));
        }
        let removals = paths.into_iter().map(|path| async move {
            let _ = fs::rm(&path, fs::RmOptions::FORCE).await;
        });
        rt::promise::all_settled(removals).await;
        self.tokens.borrow_mut().shift_remove(&generation);
        self.clients.borrow_mut().shift_remove(&generation);
        self.endpoints.borrow_mut().retain(|_, endpoint| endpoint.generation != generation);
    }
}

/// The explicit launch environment of §8: the host inherits `TMPDIR`, `NPM_CONFIG_PREFIX`, `PATH` and `HOME` **by explicit copy**,
/// never by spreading the daemon's own environment, which holds push and daemon secrets.
///
/// `PATH` is the SESSION path: the host resolves provider binaries the user installed into `~/.local/bin`, `~/.npm-global/bin` and
/// friends, exactly as a terminal tab would.
pub fn build_agent_host_env(input: &AgentHostEnvInput) -> IndexMap<String, String> {
    let set = |value: &Option<String>| value.clone().filter(|value| !value.is_empty());
    [
        ("PATH", Some(input.session_path.clone())),
        ("ORQUESTER_APPDIR", Some(input.appdir.clone())),
        ("ORQUESTER_AGENT_HOST", Some("1".to_owned())),
        ("ORQUESTER_AGENT_HOST_SOCK", Some(input.socket_path.clone())),
        ("ORQUESTER_DAEMON_SOCK", input.daemon_socket_path.clone()),
        // Provider CLIs inherit it, as they did from the TypeScript host.
        ("NODE_ENV", Some("production".to_owned())),
        ("TMPDIR", set(&input.tmpdir)),
        ("HOME", set(&input.home)),
        ("NPM_CONFIG_PREFIX", set(&input.npm_config_prefix)),
    ]
    .into_iter()
    .filter_map(|(name, value)| Some((name.to_owned(), value?)))
    .collect()
}
