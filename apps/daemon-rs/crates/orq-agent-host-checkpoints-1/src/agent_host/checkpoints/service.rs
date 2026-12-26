//! Port of apps/daemon/src/agent-host/checkpoints/service.ts
//!
//! Checkpoints: the [`CheckpointService`] implementation (spec §5.4, §5.5).
//!
//! What this service does NOT do is as load-bearing as what it does: there is no restore path at all. §5.5 reverts the conversation only, so
//! nothing here ever writes the working tree, the index, HEAD, a branch or the stash. The one write is `update-ref` under
//! `refs/orquester/checkpoints/**`, plus the loose objects a capture's tree needs.
//!
//! Ported from T3 Code (MIT): apps/server/src/orchestration/Layers/CheckpointReactor.ts,
//! apps/server/src/checkpointing/CheckpointDiffQuery.ts
use indexmap::{IndexMap, IndexSet};
use orq_agent_host_1::agent_host::services::{
    CaptureBaselineInput, CaptureResult, CaptureTurnEndInput, CheckpointService, Clock, DeleteThreadRefsInput, PruneAboveInput, ReadTurnDiffInput,
    TurnDiffSummary,
};
use orq_agent_host_orchestration_1::agent_host::checkpoints::git::GitRunner;
use orq_api_agent_chat_13::api_pkg::agent_chat::AgentAdapterId;
use rt::{Env, ErrorClass, LocalBoxFuture, Promise, Result};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

/// At most this many checkpoint refs per thread; older ones prune oldest-first.
const CHECKPOINT_REF_LIMIT: usize = 200;

/// §5.4: diff output is capped at 10 MB.
const CHECKPOINT_DIFF_MAX_OUTPUT_BYTES: usize = 10_000_000;

/// Derived state, dropped freely. Entry bound; the byte bound below is the real one.
const CHECKPOINT_DIFF_CACHE_LIMIT: usize = 32;

/// The cache's total footprint. A patch may be up to [`CHECKPOINT_DIFF_MAX_OUTPUT_BYTES`], so entries alone bound nothing: 32 of them would
/// be ~320 MB of retained strings on a 2 GB VPS.
const CHECKPOINT_DIFF_CACHE_MAX_BYTES: usize = 32 * 1024 * 1024;

/// How many completed turn ids are remembered per thread, for replay refusal.
const COMPLETED_TURN_MEMORY: usize = 64;

fn props<const N: usize>(entries: [(&str, Value); N]) -> Map<String, Value> {
    entries.into_iter().map(|(key, value)| (key.to_owned(), value)).collect()
}

/// A revert asked of an adapter that cannot roll its conversation back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckpointRollbackUnsupportedError {
    pub adapter: AgentAdapterId,
}
impl CheckpointRollbackUnsupportedError {
    /// `new CheckpointRollbackUnsupportedError(adapter)`.
    pub fn new(adapter: AgentAdapterId) -> Self {
        Self { adapter }
    }
}
impl ErrorClass for CheckpointRollbackUnsupportedError {
    fn name(&self) -> Cow<'static, str> {
        "CheckpointRollbackUnsupportedError".into()
    }
    fn message(&self) -> String {
        format!("{} cannot rewind a conversation: the provider has no rollback. Start a new thread instead.", self.adapter)
    }
    fn props(&self) -> Map<String, Value> {
        props([("adapter", self.adapter.to_string().into())])
    }
}

/// A turn above the thread's highest checkpoint: the route answers 404.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckpointTurnRangeError {
    pub requested_turn_count: i64,
    pub available_turn_count: i64,
}
impl CheckpointTurnRangeError {
    /// `new CheckpointTurnRangeError(requestedTurnCount, availableTurnCount)`.
    pub fn new(requested_turn_count: i64, available_turn_count: i64) -> Self {
        Self { requested_turn_count, available_turn_count }
    }
}
impl ErrorClass for CheckpointTurnRangeError {
    fn name(&self) -> Cow<'static, str> {
        "CheckpointTurnRangeError".into()
    }
    fn message(&self) -> String {
        format!("checkpoint turn {} is above this thread's highest checkpoint ({})", self.requested_turn_count, self.available_turn_count)
    }
    fn props(&self) -> Map<String, Value> {
        props([("requestedTurnCount", self.requested_turn_count.into()), ("availableTurnCount", self.available_turn_count.into())])
    }
}

rt::string_enum! {
    /// Which end of a diff [`CheckpointRefUnavailableError`] is about.
    pub enum CheckpointDiffSide { From = "from", To = "to" }
}

/// A turn inside the range whose ref is gone (pruned, or never captured).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckpointRefUnavailableError {
    pub turn_count: i64,
    pub side: CheckpointDiffSide,
}
impl CheckpointRefUnavailableError {
    /// `new CheckpointRefUnavailableError(turnCount, side)`.
    pub fn new(turn_count: i64, side: CheckpointDiffSide) -> Self {
        Self { turn_count, side }
    }
}
impl ErrorClass for CheckpointRefUnavailableError {
    fn name(&self) -> Cow<'static, str> {
        "CheckpointRefUnavailableError".into()
    }
    fn message(&self) -> String {
        format!("checkpoint ref for turn {} is unavailable ({})", self.turn_count, self.side)
    }
    fn props(&self) -> Map<String, Value> {
        props([("turnCount", self.turn_count.into()), ("side", self.side.as_str().into())])
    }
}

/// Refs that are still on disk after both delete attempts. Raised rather than swallowed: a revert that leaves `turn/<target+1…N>` behind
/// would report success and then anchor the next turn on the branch the user discarded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckpointRefDeleteError {
    pub refs: Vec<String>,
    /// Why the batch delete failed; the message's tail.
    detail: String,
}
impl CheckpointRefDeleteError {
    /// `new CheckpointRefDeleteError(refs, detail)`.
    pub fn new(refs: Vec<String>, detail: impl Into<String>) -> Self {
        Self { refs, detail: detail.into() }
    }
}
impl ErrorClass for CheckpointRefDeleteError {
    fn name(&self) -> Cow<'static, str> {
        "CheckpointRefDeleteError".into()
    }
    fn message(&self) -> String {
        format!("could not delete {} checkpoint ref(s): {}", self.refs.len(), self.detail)
    }
    fn props(&self) -> Map<String, Value> {
        props([("refs", self.refs.clone().into())])
    }
}

/// [`CheckpointServiceOptions::runner_for`]: a command's `cwd` to the runner of a repository elsewhere.
pub type GitRunnerFor = Rc<dyn Fn(String) -> LocalBoxFuture<'static, Result<Option<Rc<dyn GitRunner>>>>>;
/// [`CheckpointServiceOptions::log`]: a message and its detail object.
pub type CheckpointLog = Rc<dyn Fn(&str, Option<&Value>)>;

/// What [`create_checkpoint_service`] is built with. TS extends `GitRunnerOptions`, of which the service reads only `gitEnv`.
#[derive(Clone, Default)]
pub struct CheckpointServiceOptions {
    /// The complete environment for every git child on this machine (§3.1).
    pub git_env: Env,
    /// boxes: the git runner for a repository that is not on this machine (a box project's), by the command's `cwd`; `None`, a failure, or no
    /// function runs git here. A box's runner fails the step when the box cannot be reached, which reports as any capture failure does (§5.4).
    pub runner_for: Option<GitRunnerFor>,
    /// Default: the system clock.
    pub clock: Option<Rc<dyn Clock>>,
    /// Best-effort diagnostics; never fails a turn.
    pub log: Option<CheckpointLog>,
}

/// The service's state. Every borrow ends before an `.await`.
struct Checkpoints {
    /// Picks the box's or the local runner per command, by its `cwd`.
    runner: Rc<dyn GitRunner>,
    clock: Rc<dyn Clock>,
    log: CheckpointLog,
    /// Collapsed to `~` in any detail that reaches a timeline row. The git env is the only home this service knows, and it is the one git's
    /// own messages name.
    home_dirs: Vec<String>,
    diff_cache: RefCell<DiffCache>,
    /// Per thread: the turn `capture_baseline` was last called for.
    started_turns: RefCell<HashMap<String, String>>,
    /// Per thread: the turns that already produced a completion checkpoint.
    completed_turns: RefCell<HashMap<String, IndexSet<String>>>,
    /// Per thread: turns a revert truncated, whose late capture must be dropped.
    truncated_turns: RefCell<HashMap<String, IndexSet<String>>>,
}

/// Diffs by `thread\0from\0to\0ignore_whitespace`, in insertion order, and their total bytes.
#[derive(Default)]
struct DiffCache {
    entries: IndexMap<String, String>,
    bytes: usize,
}

impl Checkpoints {
    async fn capture_baseline(&self, input: CaptureBaselineInput) -> Result<Option<CaptureResult>> {
        todo!()
    }
    async fn capture_turn_end(&self, input: CaptureTurnEndInput) -> Result<Option<TurnDiffSummary>> {
        todo!()
    }
    async fn read_turn_diff(&self, input: ReadTurnDiffInput) -> Result<String> {
        todo!()
    }
    async fn prune_above(&self, input: PruneAboveInput) -> Result<()> {
        todo!()
    }
    async fn delete_thread_refs(&self, input: DeleteThreadRefsInput) -> Result<()> {
        todo!()
    }
}

/// [`Checkpoints`] behind the seam: each call starts at once and runs to its end whoever awaits it.
struct SharedCheckpoints(Rc<Checkpoints>);
impl CheckpointService for SharedCheckpoints {
    fn capture_baseline(&self, input: CaptureBaselineInput) -> Promise<Result<Option<CaptureResult>>> {
        let service = self.0.clone();
        rt::spawn(async move { service.capture_baseline(input).await })
    }
    fn capture_turn_end(&self, input: CaptureTurnEndInput) -> Promise<Result<Option<TurnDiffSummary>>> {
        let service = self.0.clone();
        rt::spawn(async move { service.capture_turn_end(input).await })
    }
    fn read_turn_diff(&self, input: ReadTurnDiffInput) -> Promise<Result<String>> {
        let service = self.0.clone();
        rt::spawn(async move { service.read_turn_diff(input).await })
    }
    fn prune_above(&self, input: PruneAboveInput) -> Promise<Result<()>> {
        let service = self.0.clone();
        rt::spawn(async move { service.prune_above(input).await })
    }
    fn delete_thread_refs(&self, input: DeleteThreadRefsInput) -> Promise<Result<()>> {
        let service = self.0.clone();
        rt::spawn(async move { service.delete_thread_refs(input).await })
    }
    fn assert_rollback_supported(&self, adapter: AgentAdapterId) -> Result<()> {
        if matches!(adapter, AgentAdapterId::Grok | AgentAdapterId::Antigravity) {
            return Err(CheckpointRollbackUnsupportedError::new(adapter).into());
        }
        Ok(())
    }
}

/// A checkpoint service with its own git permit pool: the host builds one.
pub fn create_checkpoint_service(options: CheckpointServiceOptions) -> Rc<dyn CheckpointService> {
    todo!()
}
