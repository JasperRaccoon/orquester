//! Port of apps/daemon/src/agent-host/adapters/codex/fork.ts
//!
//! Codex adapter: forking a conversation into ANOTHER thread (thread lineage, spec 2026-10-14 §6).
//!
//! Native: app-server `thread/fork {threadId, lastTurnId}` (`generated`'s `v2/ThreadForkParams`: "Optional last turn id to fork through,
//! inclusive … The referenced turn cannot be in progress"). It reads the source's rollout from disk, so it needs no live session of the source
//! and never touches one: a short-lived `codex app-server` under the source's `CODEX_HOME` asks for the fork and is killed, exactly as a probe is.
//!
//! Verified against codex-cli 0.159.0: the forked rollout is on disk when that process exits, a NEW process resumes it by id, and the fork
//! keeps the source's turn ids through `lastTurnId`, inclusive.
//!
//! Beside a LIVE parent (its own app-server running a turn) this is safe, because the fork only READS the source's append-only rollout and
//! writes a new one, and `lastTurnId` names a settled turn (the host refuses an unsettled one), so every line the fork needs is complete; a torn
//! trailing line the parent is still writing lies past it and is skipped. `deferGoalContinuation` keeps a goal the parent is continuing from
//! starting a turn inside this throwaway process. Should the fork fail anyway, the host falls back to the transcript handoff.
//!
//! No MCP server runs in it (§12.1): no turn ever does, so every server the thread's effective config defines (`config/read` with the cwd) is
//! switched off in the fork's own `config`. The override is NOT persisted: the child's own session, resumed later, loads its servers (and its
//! denials) as any resume does. A config that cannot be read leaves the fork as it was (logged).
use super::ThrowawayPeerHandlers;
use indexmap::IndexSet;
use orq_adapter_codex_3::agent_host::adapters::codex::generated::ClientNotificationMethod;
use orq_adapter_codex_3::agent_host::adapters::codex::protocol::{CodexPeer, CodexPeerOptions};
use orq_adapter_codex_4::agent_host::adapters::codex::session_tools::{CodexThreadConfig, codex_deny_config};
use orq_agent_host_boxes_1::agent_host::adapter::AdapterLogger;
use orq_agent_host_boxes_1::agent_host::boxes::BoxSpawnFn;
use orq_agent_host_session_tools_1::agent_host::support::spawn::{SpawnProviderChildOptions, describe_exit, spawn_provider_child};
use orq_agent_host_store_1::agent_host::orchestration::resume::is_usable_conversation_id;
use orq_agent_host_support_2::agent_host::support::deadline::{AGENT_HOST_DEADLINES, DeadlineOptions, with_deadline};
use rt::{Env, Error, Result, json};
use serde_json::{Value, json};
use std::rc::Rc;

/// The refusal of a thread without a provider conversation or a kept turn.
pub const CODEX_FORK_NO_THREAD: &str = "Codex has no saved conversation for this thread yet, so there is nothing to fork.";

/// The Codex thread a source cursor names, or `None` for a cursor that does not read (§4.1).
pub fn codex_thread_id_of(cursor: Option<&Value>) -> Option<String> {
    json::get_str(cursor?, &["threadId"]).filter(|id| is_usable_conversation_id(id)).map(str::to_owned)
}

/// [`fork_codex_thread`]'s input.
#[derive(Clone)]
pub struct ForkCodexThreadInput {
    pub bin: String,
    /// The complete child env, the SOURCE's `CODEX_HOME` included.
    pub env: Env,
    pub cwd: String,
    /// The source's Codex thread id.
    pub source_codex_thread_id: String,
    /// The last turn the fork keeps, inclusive.
    pub last_turn_id: String,
    pub logger: Rc<dyn AdapterLogger>,
    /// How the child is started (a box's `spawn_fn`, a test's); `None`: `spawn_provider_child`.
    pub spawn: Option<BoxSpawnFn>,
}

/// Fork the source thread through `last_turn_id` and answer the new Codex thread id.
pub async fn fork_codex_thread(input: ForkCodexThreadInput) -> Result<String> {
    let options = SpawnProviderChildOptions {
        command: input.bin.clone(),
        args: vec!["app-server".to_owned()],
        env: input.env.clone(),
        cwd: input.cwd.clone(),
        kill_grace_ms: None,
    };
    let child = match &input.spawn {
        Some(spawn) => spawn(options)?,
        None => spawn_provider_child(options)?,
    };
    let peer = CodexPeer::new(CodexPeerOptions {
        stdin: child.stdin.clone(),
        stdout: child.stdout.clone(),
        handlers: Rc::new(ThrowawayPeerHandlers { refusal: "a fork answers no server requests" }),
        on_frame: None,
    });
    // A fork's noise is not a session's problem, as for a probe.
    child.stderr.resume();
    let (exited, closing) = (child.exited.clone(), peer.clone());
    rt::spawn(async move { closing.close(&format!("fork child {}", describe_exit(&exited.await))) }).detach();
    let forked = ask_fork(&input, &peer).await;
    peer.close("fork finished");
    child.kill().await;
    forked
}

async fn ask_fork(input: &ForkCodexThreadInput, peer: &CodexPeer) -> Result<String> {
    let initialize = json!({
        "clientInfo": { "name": "orquester", "title": "Orquester", "version": "1" },
        "capabilities": { "experimentalApi": true, "requestAttestation": false }
    });
    with_deadline(
        peer.request_raw("initialize", Some(initialize)),
        DeadlineOptions::new("codex fork initialize", AGENT_HOST_DEADLINES.handshake_ms),
    )
    .await?;
    peer.notify(ClientNotificationMethod::Initialized, None);
    let read = with_deadline(
        peer.request_raw("config/read", Some(json!({ "cwd": input.cwd }))),
        DeadlineOptions::new("codex fork config/read", AGENT_HOST_DEADLINES.session_open_ms),
    )
    .await;
    let config = match read {
        Ok(read) => {
            let servers = json::get_object(&read, &["config", "mcp_servers"]);
            let defined: Vec<String> = servers.map(json::keys).unwrap_or_default().into_iter().map(str::to_owned).collect();
            let configured: IndexSet<String> = defined.iter().cloned().collect();
            codex_deny_config(&defined, "", Some(&configured), None)
        }
        Err(error) => {
            input.logger.warn(
                "codex: could not read the MCP servers for a fork; they may start in its short-lived process",
                Some(json!({ "error": error.message() }).into()),
            );
            CodexThreadConfig::new()
        }
    };
    let mut params = json!({
        "threadId": input.source_codex_thread_id,
        "lastTurnId": input.last_turn_id,
        "cwd": input.cwd,
        // Metadata only: the child replays its history through `thread/turns/list` like any resumed thread (observation 17).
        "excludeTurns": true,
        // A goal is carried into the fork without its automatic continuation: no turn may start in this short-lived process; the child's own
        // next turn owns the goal.
        "deferGoalContinuation": true
    });
    if !config.is_empty() {
        params["config"] = json!(config);
    }
    let forked = with_deadline(
        peer.request_raw("thread/fork", Some(params)),
        DeadlineOptions::new("codex thread/fork", AGENT_HOST_DEADLINES.session_open_ms),
    )
    .await?;
    let thread = match json::get(&forked, &["thread"]) {
        None => return Err(Error::type_error("Cannot read properties of undefined (reading 'id')")),
        Some(Value::Null) => return Err(Error::type_error("Cannot read properties of null (reading 'id')")),
        Some(thread) => thread,
    };
    let Some(id) = json::get_str(thread, &["id"]).filter(|id| is_usable_conversation_id(id)) else {
        return Err(Error::new("Codex answered the fork without a usable thread id."));
    };
    input.logger.info(
        "codex: forked a conversation",
        Some(json!({ "from": input.source_codex_thread_id, "to": id, "lastTurnId": input.last_turn_id }).into()),
    );
    Ok(id.to_owned())
}
