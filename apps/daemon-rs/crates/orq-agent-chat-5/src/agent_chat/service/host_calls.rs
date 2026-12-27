//! Port of apps/daemon/src/agent-chat/service.ts
//!
//! The control calls of the host: the supervisor's effects, provider nudges, OpenCode recycling, leases, thread deletes, renames and notices.
use super::{AgentChatService, AgentChatServiceOptions};
use indexmap::{IndexMap, IndexSet};
use orq_agent_chat_2::agent_chat::host_client::{HostClient, HostJsonInit, HostJsonResponse, HostUnavailableError};
use orq_agent_chat_2::agent_chat::supervisor::{AdoptOutcome, DirectHostHandle, LegacyGoalTurn, ProbeOutcome, SupervisorAdapters, legacy_goal_turn_of};
use orq_agent_host_support_1::agent_host::host_protocol::{AgentHostHealthResponse, AgentHostRecycleOpenCodeRequest, AppendThreadNoticeRequest, agent_host_routes};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentAdapterId, AgentProvidersChangedPayload};
use rt::console::Logger;
use rt::json::{self, Value};
use rt::process::{ChildProcess, Signal, SpawnOptions, Stdio};
use rt::{Error, LocalBoxFuture, Result};
use serde_json::json;
use std::cell::Cell;
use std::rc::{Rc, Weak};

/// How long one adapter is left alone after a registry-driven provider refresh. An install, an update and the version re-detection that follows are
/// three separate registry events for the same binary; the window collapses them into one probe and makes a flapping detector unable to loop. It is only
/// ever a *nudge*: the host re-probes a moved binary on its next read anyway, so a dropped nudge costs latency, never correctness.
const PROVIDER_REFRESH_DEBOUNCE_MS: i64 = 10_000;
/// Deadline on the refresh hop. Wider than the host's own 10 s auth probe so a provider that must start a server first (OpenCode) still fits, and finite
/// because nothing else bounds a fire-and-forget call.
const PROVIDER_REFRESH_DEADLINE_MS: i64 = 30_000;
/// Deadline on the agent goals §5.7 `POST /goals/hold`. Short: the host only pauses goals and writes a few head files. The supervisor never awaits it
/// (one request in flight at a time), so it bounds only how long a request can occupy that slot. A missed renewal costs nothing: the next evaluation asks
/// again, well inside the host's lease.
const GOAL_HOLD_DEADLINE_MS: i64 = 5_000;
/// Deadline on the agent profile §4.8 `POST /opencode/recycle-idle`. The host answers once every idle server it stopped is gone (each within its 1 s kill
/// grace), so this only bounds a host that hangs.
const OPENCODE_RECYCLE_DEADLINE_MS: i64 = 15_000;
/// Deadline on `GET /profiles/leases` (Agent Profiles): an in-memory read on the host.
const PROFILE_LEASES_DEADLINE_MS: i64 = 5_000;
/// Deadlines on the agent goals §5.7 legacy handover's host calls (a host from before the goal hold): a thread snapshot, a session stop, and, on the
/// replacement, the resume of the sessions stopped. The supervisor awaits the first two inside its transition queue, never on boot adoption, so each
/// stays short; a missed one is simply tried on the next evaluation.
const LEGACY_GOAL_CALL_DEADLINE_MS: i64 = 5_000;
/// Host updates (spec 2026-11-01 P2.3): `/retire`, `/unretire` and `.../adopt`. Each runs under the host's per-thread command serialisation, so it is
/// given as long as a `/stop`. A timeout is a failure the supervisor handles (fall back, retry).
const HOST_CONTROL_DEADLINE_MS: i64 = 30_000;

/// A host's non-2xx answer to a control call, with its message when it gave one.
fn host_answer_error(response: &HostJsonResponse, call: &str) -> Error {
    let message = response.value.as_ref().and_then(|value| json::get_str(value, &["error", "message"])).filter(|message| !message.is_empty());
    Error::new(format!("agent host answered {} to {call}{}", response.status, message.map(|message| format!(": {message}")).unwrap_or_default()))
}

/// The strings of an array; `None` when `key` does not hold one.
fn strings(response: &HostJsonResponse, key: &str) -> Option<Vec<String>> {
    let items = response.value.as_ref()?.get(key)?.as_array()?;
    Some(items.iter().filter_map(Value::as_str).map(str::to_owned).collect())
}

/// The no-tmux host: a direct child.
struct DirectChild {
    child: ChildProcess,
    alive: Rc<Cell<bool>>,
}
impl DirectHostHandle for DirectChild {
    fn kill(&self, signal: Option<Signal>) {
        self.child.kill(signal.unwrap_or(rt::process::SIGTERM));
    }
    fn pid(&self) -> Option<i64> {
        self.child.pid
    }
    /// The supervisor waits for the process to exit before replacing a stopped host.
    fn is_alive(&self) -> Option<bool> {
        Some(self.alive.get())
    }
}

fn spawn_direct(cwd: &str, logger: Option<Rc<dyn Logger>>, bin: &str, args: &[String], env: &IndexMap<String, String>) -> Result<Rc<dyn DirectHostHandle>> {
    let options = SpawnOptions { cwd: Some(cwd.to_owned()), detached: false, stdio: Stdio::Ignore.into(), env: Some(env.clone()), ..SpawnOptions::default() };
    let child = rt::process::spawn(bin, args, options)?;
    child.on_error(move |error| {
        if let Some(logger) = &logger {
            logger.error(&format!("agent host spawnDirect failed {error:?}"));
        }
    });
    let alive = Rc::new(Cell::new(true));
    let exited = alive.clone();
    child.on_exit(move |_, _| exited.set(false));
    Ok(Rc::new(DirectChild { child, alive }))
}

/// The service is gone: nothing answers the supervisor any more.
fn service_gone() -> Error {
    Error::new("The agent-chat service is gone.")
}

impl AgentChatService {
    /// The supervisor's effects over the service being built (`service` is live once [`Self::new`] returns).
    pub(super) fn supervisor_adapters(service: &Weak<Self>, opts: &AgentChatServiceOptions) -> SupervisorAdapters {
        /// `(args) => service.call(args)`, the future starting where the supervisor awaits it.
        macro_rules! call {
            (|$service:ident $(, $arg:ident)*| $body:expr) => {{
                let service = service.clone();
                Rc::new(move |$($arg),*| {
                    let service = service.clone();
                    Box::pin(async move {
                        let $service = service.upgrade().ok_or_else(service_gone)?;
                        $body.await
                    }) as LocalBoxFuture<'static, _>
                })
            }};
        }
        let probe = {
            let service = service.clone();
            Rc::new(move |generation| {
                let service = service.clone();
                Box::pin(async move {
                    match service.upgrade() {
                        Some(service) => service.probe(generation).await,
                        None => ProbeOutcome::Unreachable,
                    }
                }) as LocalBoxFuture<'static, _>
            })
        };
        let spawn = {
            let (cwd, logger) = (opts.cwd.clone(), opts.logger.clone());
            Rc::new(move |bin: &str, args: &[String], env: &IndexMap<String, String>| spawn_direct(&cwd, logger.clone(), bin, args, env))
        };
        let (adapters, revision, background) = (service.clone(), service.clone(), service.clone());
        SupervisorAdapters {
            // Host updates (spec 2026-11-01 P2.3/P2.4): retire the old host instead of stopping it.
            request_retire: Some(call!(|service, generation| service.request_host_retire(generation))),
            request_unretire: Some(call!(|service, generation| service.request_host_unretire(generation))),
            request_adopt: Some(call!(|service, generation, thread_id| service.request_host_adopt(generation, thread_id))),
            // Agent goals §5.7: asked on every blocked drain evaluation while a deploy waits, which is what keeps the host's hold lease alive.
            request_hold_goals: Some(call!(|service| service.request_host_hold_goals())),
            // ...and, on a host from before that route, the legacy handover's calls.
            inspect_legacy_goal_turn: Some(call!(|service, thread_id| async move { Ok(service.inspect_legacy_goal_turn(thread_id).await) })),
            thread_adapter: Some(Rc::new(move |thread_id| {
                let service = adapters.upgrade()?;
                let tab = service.chat.get(thread_id)?;
                service.adapter_of_ref(&tab.ref_id).map(|adapter| adapter.as_str().to_owned())
            })),
            stop_thread_session: Some(call!(|service, thread_id| service.request_host_session_stop(thread_id))),
            resume_goal_sessions: Some(call!(|service, thread_ids| service.request_host_resume_goal_sessions(thread_ids))),
            // The host's OWN refresh (§4.6.4) reaches the bus through here; the explicit refresh route publishes separately.
            on_providers_revision: Some(Rc::new(move || {
                if let Some(service) = revision.upgrade() {
                    service.summary.publish_providers_changed(AgentProvidersChangedPayload::default());
                }
            })),
            // The daemon's own liveness view for the §3.1 drain: the host a deploy replaces may predate `backgroundWorkThreadIds` on `/health`. Unknown
            // (`None`) until the first poll round: boot adoption runs before the poll starts, and an empty view would read as "nothing running".
            background_work_thread_ids: Some(Rc::new(move || {
                let service = background.upgrade().filter(|service| service.summary.has_polled())?;
                Some(service.summary.threads_with_background_liveness())
            })),
            // Tells a starved host from a dead one before it is restarted.
            load_per_cpu: Some(Rc::new(|| rt::os::loadavg()[0] / rt::os::available_parallelism() as f64)),
            logger: opts.logger.clone(),
            ..SupervisorAdapters::new(probe, call!(|service, generation| service.request_host_stop(generation)), opts.tmux.clone(), spawn)
        }
    }

    /// Authenticated `GET /health` on host `generation`; classifies exactly the five §3.1 cases.
    async fn probe(&self, generation: i64) -> ProbeOutcome {
        let client = self.supervisor.client_for(generation);
        let Ok(response) = client.json("GET", agent_host_routes::HEALTH, None, HostJsonInit::timeout(5_000)).await else {
            return ProbeOutcome::Unreachable;
        };
        if response.status == 401 || response.status == 403 {
            return ProbeOutcome::Rejected;
        }
        let status = response.status;
        let health = response.value.filter(|value| status == 200 && json::truthy_opt(value.get("ok")));
        match health.and_then(|health| json::from_value::<AgentHostHealthResponse>(health).ok()) {
            Some(health) => ProbeOutcome::Healthy { health },
            None => ProbeOutcome::NotReady { status: Some(status) },
        }
    }

    /// A control call on host `generation`.
    async fn control(&self, generation: i64, path: &str, body: Option<Value>, timeout_ms: i64) -> Result<HostJsonResponse> {
        self.supervisor.client_for(generation).json("POST", path, body, HostJsonInit::timeout(timeout_ms)).await
    }

    async fn request_host_stop(&self, generation: i64) -> Result<()> {
        let response = self.control(generation, agent_host_routes::STOP, Some(json!({})), 30_000).await?;
        // "Restart now" may stop several hosts (spec 2026-11-01 P2.4 R30): it answers them all.
        if let Some(marked) = strings(&response, "markedThreadIds")
            && let Some(collected) = self.marked_thread_ids.borrow().as_ref()
        {
            collected.borrow_mut().extend(marked);
        }
        Ok(())
    }

    /// Host updates (spec 2026-11-01 P2.3 R18): `POST /retire` on host `generation` → the threads it keeps. `None` for a host that predates the route (its
    /// route-miss 404); fails on anything else.
    async fn request_host_retire(&self, generation: i64) -> Result<Option<Vec<String>>> {
        let response = self.control(generation, agent_host_routes::RETIRE, None, HOST_CONTROL_DEADLINE_MS).await?;
        match response.status {
            404 => Ok(None),
            200 => strings(&response, "ownedThreadIds").map(Some).ok_or_else(|| Error::new("agent host answered /retire without its owned threads")),
            _ => Err(host_answer_error(&response, "/retire")),
        }
    }

    /// P2.3 R21: `POST /unretire` on host `generation`. Fails on anything but 200.
    async fn request_host_unretire(&self, generation: i64) -> Result<()> {
        let response = self.control(generation, agent_host_routes::UNRETIRE, None, HOST_CONTROL_DEADLINE_MS).await?;
        if response.status == 200 { Ok(()) } else { Err(host_answer_error(&response, "/unretire")) }
    }

    /// P2.3 R17: `POST /threads/:id/adopt` on host `generation`. A 404 is a thread that no longer exists (deleted): nothing to adopt. Fails on anything
    /// else but 200, and the supervisor retries.
    async fn request_host_adopt(&self, generation: i64, thread_id: String) -> Result<AdoptOutcome> {
        let response = self.control(generation, &agent_host_routes::adopt(&thread_id), None, HOST_CONTROL_DEADLINE_MS).await?;
        let adopted = response.value.as_ref().and_then(|value| json::get_bool(value, &["adopted"])) == Some(true);
        match response.status {
            404 => Ok(AdoptOutcome::Missing),
            200 => Ok(if adopted { AdoptOutcome::Adopted } else { AdoptOutcome::Owned }),
            _ => Err(host_answer_error(&response, "the adopt")),
        }
    }

    /// Agent goals §5.7: `POST /goals/hold` → the threads the host holds after this request. `None` is a host that predates the route (its generic
    /// route-miss 404), which the supervisor then stops asking; every other non-200 fails, for the supervisor to log. The answer is another process's
    /// JSON, so it is read field-wise: anything but an array reads as nothing held, and a non-string entry is dropped.
    async fn request_host_hold_goals(&self) -> Result<Option<Vec<String>>> {
        let client = self.supervisor.primary_client();
        let response = client.json("POST", agent_host_routes::HOLD_GOALS, Some(json!({})), HostJsonInit::timeout(GOAL_HOLD_DEADLINE_MS)).await?;
        match response.status {
            404 => Ok(None),
            200 => Ok(Some(strings(&response, "heldThreadIds").unwrap_or_default())),
            _ => Err(host_answer_error(&response, "the goal hold")),
        }
    }

    /// Agent goals §5.7 legacy handover: one blocking thread's running turn, off the host's own snapshot.
    async fn inspect_legacy_goal_turn(&self, thread_id: String) -> Option<LegacyGoalTurn> {
        let init = HostJsonInit::timeout(LEGACY_GOAL_CALL_DEADLINE_MS);
        let response = self.client.json("GET", &agent_host_routes::read(&thread_id), None, init).await.ok()?;
        if response.status == 200 { legacy_goal_turn_of(&response.value.unwrap_or_default()) } else { None }
    }

    /// Agent goals §5.7 legacy handover: stop one Codex goal thread's provider session.
    async fn request_host_session_stop(&self, thread_id: String) -> Result<()> {
        let body = json!({ "commandId": format!("goal-handover:{}", rt::crypto::random_uuid()) });
        let init = HostJsonInit::timeout(LEGACY_GOAL_CALL_DEADLINE_MS);
        let response = self.client.json("POST", &agent_host_routes::session_stop(&thread_id), Some(body), init).await?;
        if (200..300).contains(&response.status) { Ok(()) } else { Err(host_answer_error(&response, "the session stop")) }
    }

    /// Agent goals §5.7 legacy handover: the replacement resumes the sessions stopped, without a turn.
    async fn request_host_resume_goal_sessions(&self, thread_ids: Vec<String>) -> Result<Option<Vec<String>>> {
        let (client, init) = (self.supervisor.primary_client(), HostJsonInit::timeout(LEGACY_GOAL_CALL_DEADLINE_MS));
        let response = client.json("POST", agent_host_routes::RESUME_GOAL_SESSIONS, Some(json!({ "threadIds": thread_ids })), init).await?;
        match response.status {
            404 => Ok(None),
            200 => Ok(Some(strings(&response, "threadIds").unwrap_or_default())),
            _ => Err(host_answer_error(&response, "the goal session resume")),
        }
    }

    /// Nudge the host to re-probe one provider. **Fire-and-forget**: it is never awaited by the route that triggered it, and a failure is logged and
    /// dropped: an install response must never fail because the host was busy.
    ///
    /// A refresh that actually changed something publishes the same coarse `agent.providers.changed` the manual refresh route does, so an open client
    /// re-reads §6.3 exactly as it does today. (The host also bumps `providersRevision`, which the supervisor's health poll turns into the same event;
    /// this only makes it immediate.)
    pub(super) fn refresh_provider(self: &Rc<Self>, adapter_id: AgentAdapterId, reason: String) {
        if self.provider_refresh_in_flight.borrow().contains(&adapter_id) {
            return;
        }
        // Every host route answers 503 now, and a host that comes up later probes every provider at boot anyway.
        if !self.supervisor.is_healthy() {
            return;
        }
        let now = rt::time::now_ms();
        let last = self.provider_refresh_at.borrow().get(&adapter_id).copied();
        if last.is_some_and(|last| now - last < PROVIDER_REFRESH_DEBOUNCE_MS) {
            return;
        }
        self.provider_refresh_at.borrow_mut().insert(adapter_id, now);
        self.provider_refresh_in_flight.borrow_mut().insert(adapter_id);
        let service = self.clone();
        rt::spawn(async move {
            let path = agent_host_routes::provider_refresh(adapter_id.as_str());
            match service.client.json("POST", &path, Some(json!({})), HostJsonInit::timeout(PROVIDER_REFRESH_DEADLINE_MS)).await {
                Ok(response) => {
                    if response.value.is_some_and(|value| json::get_bool(&value, &["changed"]) == Some(true)) {
                        service.summary.publish_providers_changed(AgentProvidersChangedPayload { adapter_id: Some(adapter_id) });
                    }
                }
                Err(error) => service.warn(&format!("agent host provider refresh failed for {adapter_id} ({reason}) {error:?}")),
            }
            service.provider_refresh_in_flight.borrow_mut().shift_remove(&adapter_id);
        })
        .detach();
    }

    /// [`Self::recycle_idle_open_code_servers`].
    pub(super) async fn request_open_code_recycle(&self, pool_key: Option<&str>) {
        if !self.supervisor.is_healthy() {
            return self.log("agent host unavailable; OpenCode servers not recycled");
        }
        let body = AgentHostRecycleOpenCodeRequest { pool_key: pool_key.map(str::to_owned) };
        let init = HostJsonInit::timeout(OPENCODE_RECYCLE_DEADLINE_MS);
        let response = match self.client.json("POST", agent_host_routes::RECYCLE_IDLE_OPEN_CODE, Some(json::to_value(&body)), init).await {
            Ok(response) => response,
            Err(error) if error.is::<HostUnavailableError>() => {
                return self.log(&format!("agent host unavailable; OpenCode servers not recycled ({})", error.message()));
            }
            Err(error) => return self.warn(&format!("OpenCode server recycle failed {error:?}")),
        };
        if response.status == 404 {
            return self.log("agent host predates OpenCode server recycling; servers not recycled");
        }
        if response.status != 200 {
            return self.warn(host_answer_error(&response, "the OpenCode server recycle").message());
        }
        let count = |key: &str| response.value.as_ref().and_then(|value| json::get_num(value, &[key])).map_or_else(|| "0".into(), rt::num::to_string);
        self.log(&format!("OpenCode servers recycled: {} now, {} when idle", count("recycled"), count("deferred")));
    }

    /// [`Self::profile_leases`].
    pub(super) async fn read_profile_leases(&self) -> Result<IndexSet<String>> {
        let hosts = self.host_directory.hosts();
        if !self.supervisor.is_healthy() || hosts.is_empty() {
            return Err(Error::new("The agent host is not running; prepared-dir leases are unknown."));
        }
        let answers = rt::promise::all(hosts.into_iter().map(|host| async move {
            let response = host.client.json("GET", agent_host_routes::PROFILE_LEASES, None, HostJsonInit::timeout(PROFILE_LEASES_DEADLINE_MS)).await?;
            let dirs = response.value.as_ref().filter(|_| response.status == 200).and_then(|value| json::get_array(value, &["preparedDirs"]));
            let dirs = dirs.and_then(|dirs| dirs.iter().map(|dir| dir.as_str().map(str::to_owned)).collect::<Option<Vec<_>>>());
            dirs.ok_or_else(|| Error::new(format!("The agent host did not report its prepared-dir leases ({}).", response.status)))
        }));
        Ok(answers.await?.into_iter().flatten().collect())
    }

    /// One delete attempt. Clears the retry only on a definitive host answer.
    pub(super) async fn attempt_thread_delete(&self, id: &str) {
        match self.client.json("DELETE", &agent_host_routes::delete_thread(id), None, HostJsonInit::default()).await {
            // 404 is definitive too: the host has no such thread, so there is nothing left to reconcile. Anything 5xx stays queued.
            Ok(response) if response.status < 500 => self.chat.resolve_thread_delete(id),
            Ok(response) => self.warn(&format!("agent host refused the thread delete for {id} ({}); will retry", response.status)),
            Err(error) => self.warn(&format!("agent host thread delete failed for {id}; will retry {error:?}")),
        }
    }

    /// [`Self::rename_thread`].
    pub(super) fn send_rename(self: &Rc<Self>, id: &str, title: &str, seed: bool) {
        let (service, id, body) = (self.clone(), id.to_owned(), json!({ "title": title, "seed": seed }));
        rt::spawn(async move {
            if let Err(error) = service.client.json("PUT", &agent_host_routes::update_thread(&id), Some(body), HostJsonInit::default()).await {
                service.warn(&format!("agent host thread rename failed for {id} {error:?}"));
            }
        })
        .detach();
    }

    /// [`Self::append_timeline_notice`].
    pub(super) async fn write_timeline_notice(&self, id: &str, input: AppendThreadNoticeRequest) {
        match self.client.json("POST", &agent_host_routes::notice(id), Some(json::to_value(&input)), HostJsonInit::default()).await {
            Ok(response) if response.status >= 400 => {
                let message = response.value.as_ref().and_then(|value| json::get_str(value, &["error", "message"]));
                let reason = message.map_or_else(|| response.status.to_string(), str::to_owned);
                self.warn(&format!("agent chat: the host did not take the timeline notice for {id} {reason}"));
            }
            Ok(_) => {}
            Err(error) => self.warn(&format!("agent chat: could not write the timeline notice for {id} {error:?}")),
        }
    }
}
