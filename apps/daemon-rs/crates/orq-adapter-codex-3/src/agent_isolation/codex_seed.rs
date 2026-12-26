//! Port of apps/daemon/src/agent-isolation/codex-seed.ts
//!
//! Agent isolation: seeding a prepared `CODEX_HOME`'s state DB before its `sessions/` is linked to the shared one (spec §6.2
//! "Index seeding").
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
use rt::crypto::random_hex;
use rt::fs::{self, MkdirOptions, RmOptions};
use rt::path::join;
use rt::{Env, Error, Promise, Result, str16};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

/// The state DB codex-cli 0.159.0 creates in `CODEX_HOME` (the number is the DB format generation; a Codex upgrade that changes it
/// leaves the file missing, and [`codex_state_db_present`] tells the caller to re-seed).
pub const CODEX_STATE_DB_FILE: &str = "state_5.sqlite";

const DEFAULT_SEED_TIMEOUT_MS: i64 = 30_000;
/// How long a child that got stdin EOF may take to exit before it is killed.
const EXIT_GRACE_MS: i64 = 5_000;
const STDERR_TAIL_BYTES: i64 = 2048;

/// What [`seed_codex_home`] needs.
#[derive(Clone, Debug, Default)]
pub struct SeedCodexHomeOptions {
    /// The prepared profile home (it must exist).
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

/// What [`seed_codex_home`] did: `{"action": "none" | "linked" | "seeded"}`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "lowercase")]
pub enum SeedCodexHomeResult {
    /// `sessions/` already linked to `sessions_target` and the state DB present: nothing done.
    None,
    /// The DB was present; only the link was created or retargeted.
    Linked,
    /// `codex app-server` ran through `initialize` on an empty `sessions/`, then the link was made.
    Seeded,
}

/// Whether `<codex_home>/state_5.sqlite` exists (see [`CODEX_STATE_DB_FILE`]).
pub async fn codex_state_db_present(codex_home: &str) -> bool {
    fs::lstat(&join(&[codex_home, CODEX_STATE_DB_FILE])).await.is_ok_and(|st| st.is_file())
}

thread_local! {
    /// One seed per home at a time, in this process; a second caller joins the first.
    static IN_FLIGHT: RefCell<HashMap<String, Promise<Result<SeedCodexHomeResult>>>> = RefCell::default();
}

/// Makes `<codex_home>/sessions` a symlink to `sessions_target` with the state DB already built, seeding it first when needed (see
/// the module header). Idempotent; concurrent calls for the same home share one run. Fails, naming the problem, when Codex cannot
/// be started, does not answer in time, or answers without creating the expected DB; `sessions/` is then left an empty real
/// directory, so the next call seeds again. A non-empty real `sessions/` directory is never deleted: that fails too.
pub fn seed_codex_home(options: SeedCodexHomeOptions) -> Promise<Result<SeedCodexHomeResult>> {
    let key = rt::path::resolve(&[&options.codex_home]);
    if let Some(running) = IN_FLIGHT.with_borrow(|runs| runs.get(&key).cloned()) {
        return running;
    }
    let done = key.clone();
    let run = rt::spawn(async move {
        let result = seed(options).await;
        IN_FLIGHT.with_borrow_mut(|runs| runs.remove(&done));
        result
    });
    if !run.is_settled() {
        IN_FLIGHT.with_borrow_mut(|runs| runs.insert(key, run.clone()));
    }
    run
}

enum SessionsState {
    Missing,
    Link { target: String },
    Dir { empty: bool },
    Other,
}

async fn sessions_state(path: &str) -> Result<SessionsState> {
    let st = match fs::lstat(path).await {
        Ok(st) => st,
        Err(error) if error.code() == Some("ENOENT") => return Ok(SessionsState::Missing),
        Err(error) => return Err(error),
    };
    if st.is_symbolic_link() {
        return Ok(SessionsState::Link { target: fs::readlink(path).await? });
    }
    if st.is_directory() {
        return Ok(SessionsState::Dir { empty: fs::readdir(path).await?.is_empty() });
    }
    Ok(SessionsState::Other)
}

async fn seed(options: SeedCodexHomeOptions) -> Result<SeedCodexHomeResult> {
    let sessions = join(&[&options.codex_home, "sessions"]);
    let state = sessions_state(&sessions).await?;
    let db_present = codex_state_db_present(&options.codex_home).await;

    match &state {
        SessionsState::Other => return Err(Error::new(format!("{sessions} is neither a directory nor a symlink."))),
        SessionsState::Dir { empty: false } => {
            return Err(Error::new(format!("{sessions} is a non-empty directory; refusing to replace it with a link.")));
        }
        _ => {}
    }
    if db_present {
        // The DB is built (a finished seed, or one that crashed before linking): Codex never rescans an existing DB, so only the
        // link may be missing.
        if matches!(&state, SessionsState::Link { target } if *target == options.sessions_target) {
            return Ok(SeedCodexHomeResult::None);
        }
        place_link(&options.codex_home, &options.sessions_target).await?;
        return Ok(SeedCodexHomeResult::Linked);
    }

    // Seed: an empty real `sessions/` while Codex builds its DB.
    if matches!(state, SessionsState::Link { .. }) {
        fs::unlink(&sessions).await?;
    }
    if !matches!(state, SessionsState::Dir { .. }) {
        fs::mkdir(&sessions, MkdirOptions::new().mode(0o700)).await?;
    }
    initialize_once(&options).await?;
    if !codex_state_db_present(&options.codex_home).await {
        return Err(Error::new(format!(
            "codex app-server answered initialize but {CODEX_STATE_DB_FILE} was not created in {}; \
             the Codex state DB name may have changed (update CODEX_STATE_DB_FILE).",
            options.codex_home
        )));
    }
    place_link(&options.codex_home, &options.sessions_target).await?;
    Ok(SeedCodexHomeResult::Seeded)
}

/// Replaces `<home>/sessions` (an empty dir, a link, or nothing) with a link to `target`.
async fn place_link(codex_home: &str, target: &str) -> Result<()> {
    let tag = random_hex(6);
    let tmp_link = join(&[codex_home, &format!(".sessions.link-{tag}")]);
    fs::symlink(target, &tmp_link).await?;
    let placed = swap_sessions(codex_home, &tmp_link, &tag).await;
    if placed.is_err() {
        let _ = fs::unlink(&tmp_link).await;
    }
    placed
}

async fn swap_sessions(codex_home: &str, tmp_link: &str, tag: &str) -> Result<()> {
    let sessions = join(&[codex_home, "sessions"]);
    if matches!(sessions_state(&sessions).await?, SessionsState::Dir { .. }) {
        // rename(2) cannot put a link over a directory: move the (seed-only) directory aside first, then drop it once the link is
        // in place.
        let aside = join(&[codex_home, &format!(".sessions.seed-{tag}")]);
        fs::rename(&sessions, &aside).await?;
        fs::rename(tmp_link, &sessions).await?;
        if fs::rmdir(&aside).await.is_err() {
            fs::rm(&aside, RmOptions::RECURSIVE_FORCE).await?;
        }
        return Ok(());
    }
    // A link (or nothing) is replaced in one rename.
    fs::rename(tmp_link, &sessions).await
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
