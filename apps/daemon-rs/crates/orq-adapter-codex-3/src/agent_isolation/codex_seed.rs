//! Port of apps/daemon/src/agent-isolation/codex-seed.ts
//!
//! Agent isolation: seeding a prepared `CODEX_HOME`'s state
//! DB before its `sessions/` is linked to the shared one.
//!
//! A fresh home's state DB backfills from every rollout under `sessions/` (tens of seconds to minutes on a large history), and the
//! app server answers nothing meanwhile. Seeding starts `codex app-server` once against an EMPTY real `sessions/` directory, waits
//! for `initialize` (the DB file exists by the time it answers: observed with codex-cli 0.159.0), stops it, and only then replaces
//! `sessions/` with the symlink. Later starts never rescan, and old threads resume through Codex's filename fallback.
//!
//! The transport is the chat adapter's (`spawn_provider_child`, `CodexPeer`, `with_deadline`) with the same `initialize` /
//! `initialized` handshake.
use crate::agent_host::adapters::codex::generated::ClientNotificationMethod;
use crate::agent_host::adapters::codex::protocol::{CodexPeer, CodexPeerHandlers, CodexPeerOptions, CodexRequestRefusal, CodexServerRequest};
use async_trait::async_trait;
use orq_agent_host_session_tools_1::agent_host::support::spawn::{SpawnProviderChildOptions, describe_exit, spawn_provider_child};
use orq_agent_host_support_2::agent_host::support::deadline::{DeadlineOptions, with_deadline};
use rt::fs::{self, MkdirOptions, RmOptions};
use rt::path::join;
use rt::{Env, Error, Result, str16};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;

/// The state DB codex-cli 0.159.0 creates in `CODEX_HOME` (the number is the DB format generation; a Codex upgrade that changes it
/// leaves the file missing, and [`codex_state_db_present`] tells the caller to prepare a new home).
pub const CODEX_STATE_DB_FILE: &str = "state_5.sqlite";

const DEFAULT_SEED_TIMEOUT_MS: i64 = 30_000;
/// How long a child that got stdin EOF may take to exit before it is killed.
const EXIT_GRACE_MS: i64 = 5_000;
const STDERR_TAIL_BYTES: i64 = 2048;

/// What [`seed_codex_home`] needs.
#[derive(Clone, Debug, Default)]
pub struct SeedCodexHomeOptions {
    /// The new profile home (it must exist, without `sessions/`).
    pub codex_home: String,
    /// What `<codexHome>/sessions` will link to: the account home's `sessions/`.
    pub sessions_target: String,
    /// Absolute path to the `codex` binary.
    pub codex_bin: String,
    /// The child's complete environment (PATH, HOME, …); `CODEX_HOME` is set here.
    pub env: Env,
    /// Deadline for spawn → `initialize` reply (default 30 s).
    pub timeout_ms: Option<i64>,
    /// Arguments to `codex_bin`; `["app-server"]` unless a test runs a fake.
    pub args: Option<Vec<String>>,
    /// How long the child may take to exit after stdin EOF before it is killed (default 5 s).
    pub exit_grace_ms: Option<i64>,
}

/// Whether `<codex_home>/state_5.sqlite` exists (see [`CODEX_STATE_DB_FILE`]).
pub async fn codex_state_db_present(codex_home: &str) -> bool {
    fs::lstat(&join(&[codex_home, CODEX_STATE_DB_FILE])).await.is_ok_and(|st| st.is_file())
}

/// Makes `<codex_home>/sessions` a symlink to `sessions_target` with the state DB already built (see the module header). `codex_home`
/// is a new home: an existing `sessions/` is refused. Fails, naming the problem, when Codex cannot be started, does not answer in time,
/// or answers without creating the expected DB; the home is unusable then.
pub async fn seed_codex_home(options: SeedCodexHomeOptions) -> Result<()> {
    let sessions = join(&[&options.codex_home, "sessions"]);
    fs::mkdir(&sessions, MkdirOptions::new().mode(0o700)).await?;
    initialize_once(&options).await?;
    if !codex_state_db_present(&options.codex_home).await {
        return Err(Error::new(format!(
            "codex app-server answered initialize but {CODEX_STATE_DB_FILE} was not created in {}; \
             the Codex state DB name may have changed (update CODEX_STATE_DB_FILE).",
            options.codex_home
        )));
    }
    fs::rm(&sessions, RmOptions::RECURSIVE).await?;
    fs::symlink(&options.sessions_target, &sessions).await
}

/// Refuses every server request and ignores everything else.
struct SeedHandlers;

#[async_trait(?Send)]
impl CodexPeerHandlers for SeedHandlers {
    async fn on_request(&self, request: CodexServerRequest) -> Result<Value> {
        Err(CodexRequestRefusal::method_not_found(request.method.as_str()).into())
    }
    fn on_notification(&self, _method: &str, _params: Option<&Value>) -> Result<()> {
        Ok(())
    }
    fn on_unknown_frame(&self, _frame: &Value, _reason: &str) {}
    fn on_malformed_line(&self, _line: &str, _error: &Error) {}
}

/// Spawns the app-server, completes the handshake under the deadline, and stops it.
async fn initialize_once(options: &SeedCodexHomeOptions) -> Result<()> {
    let timeout_ms = options.timeout_ms.unwrap_or(DEFAULT_SEED_TIMEOUT_MS);
    let mut env = options.env.clone();
    env.insert("CODEX_HOME".into(), options.codex_home.clone());
    let child = spawn_provider_child(SpawnProviderChildOptions {
        command: options.codex_bin.clone(),
        args: options.args.clone().unwrap_or_else(|| vec!["app-server".into()]),
        env,
        cwd: options.codex_home.clone(),
        kill_grace_ms: None,
    })?;
    let stderr = Rc::new(RefCell::new(String::new()));
    let tail = stderr.clone();
    child.stderr.on_data(move |chunk| {
        let mut tail = tail.borrow_mut();
        tail.push_str(&rt::stream::text(chunk));
        let kept = str16::slice_from(&tail, -STDERR_TAIL_BYTES).into_owned();
        *tail = kept;
    });
    let peer = CodexPeer::new(CodexPeerOptions {
        stdin: child.stdin.clone(),
        stdout: child.stdout.clone(),
        handlers: Rc::new(SeedHandlers),
        on_frame: None,
    });
    let (exited, closing) = (child.exited.clone(), peer.clone());
    rt::spawn(async move { closing.close(&describe_exit(&exited.await)) }).detach();
    let initialize = json!({
        "clientInfo": { "name": "orquester", "title": "Orquester", "version": "1" },
        "capabilities": { "experimentalApi": false, "requestAttestation": false }
    });
    let expired = child.clone();
    let deadline = DeadlineOptions::new("codex app-server initialize (state DB seeding)", timeout_ms).on_timeout(move || expired.kill().detach());
    if let Err(error) = with_deadline(peer.request_raw("initialize", Some(initialize)), deadline).await {
        child.kill().await;
        let stderr = stderr.borrow();
        let lines: Vec<&str> = str16::trim(&stderr).split('\n').collect();
        let tail = lines[lines.len().saturating_sub(5)..].join("\n");
        let tail = if tail.is_empty() { tail } else { format!("\n{tail}") };
        return Err(Error::new(format!("Seeding {} failed: {}{tail}", options.codex_home, error.message())));
    }
    // `initialized` takes no params; the server rejects an explicit null.
    peer.notify(ClientNotificationMethod::Initialized, None);
    // Clean shutdown: the app-server exits on stdin EOF; kill it if it lingers.
    child.stdin.end();
    let exited = child.exited.clone();
    let grace = DeadlineOptions::new("codex app-server exit", options.exit_grace_ms.unwrap_or(EXIT_GRACE_MS));
    if with_deadline(async move { Ok(exited.await) }, grace).await.is_err() {
        child.kill().await;
    }
    Ok(())
}

#[cfg(test)]
#[path = "codex_seed_test.rs"]
mod codex_seed_test;
