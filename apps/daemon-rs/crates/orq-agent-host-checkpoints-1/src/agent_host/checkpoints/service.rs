//! Port of apps/daemon/src/agent-host/checkpoints/service.ts
//!
//! Checkpoints: the [`CheckpointService`] implementation.
//!
//! What this service does NOT do is as load-bearing as what it does: there is no restore path at all. A rewind reverts the conversation
//! only, so nothing here ever writes the working tree, the index, HEAD, a branch or the stash. The one write is `update-ref` under
//! `refs/orquester/checkpoints/**`, plus the loose objects a capture's tree needs.
//!
//! Ported from T3 Code (MIT): apps/server/src/orchestration/Layers/CheckpointReactor.ts,
//! apps/server/src/checkpointing/CheckpointDiffQuery.ts
use indexmap::{IndexMap, IndexSet};
use orq_agent_host_1::agent_host::services::{
    CaptureBaselineInput, CaptureResult, CaptureTurnEndInput, CheckpointService, Clock, DeleteThreadRefsInput, PruneAboveInput, ReadTurnDiffInput,
    TurnDiffSummary,
};
use super::capture::{CaptureInput, capture_checkpoint, is_inside_work_tree, resolve_checkpoint_commit};
use super::numstat::parse_turn_diff_files_from_numstat;
use super::refs::{MAX_SAFE_INTEGER, checkpoint_ref_for_thread_turn, checkpoint_ref_namespace, turn_count_from_checkpoint_ref};
use async_trait::async_trait;
use orq_agent_host_orchestration_1::agent_host::checkpoints::git::{
    GitOutputMode, GitRunInput, GitRunResult, GitRunner, GitRunnerFiles, GitRunnerOptions, create_git_runner,
};
use orq_agent_host_orchestration_2::agent_host::orchestration::runtime_seams::system_clock;
use orq_agent_host_support_1::agent_host::support::stderr::{RedactOptions, redact_stderr};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentAdapterId, Checkpoint, CheckpointFile, CheckpointStatus};
use rt::{Env, Error, ErrorClass, LocalBoxFuture, Promise, Result, str16};
use serde_json::{Map, Value, json};
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

/// At most this many checkpoint refs per thread; older ones prune oldest-first.
const CHECKPOINT_REF_LIMIT: usize = 200;

/// Diff output is capped at 10 MB.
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

/// A turn inside the range whose ref is gone (pruned, or never captured).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckpointRefUnavailableError {
    pub turn_count: i64,
}
impl CheckpointRefUnavailableError {
    /// `new CheckpointRefUnavailableError(turnCount)`.
    pub fn new(turn_count: i64) -> Self {
        Self { turn_count }
    }
}
impl ErrorClass for CheckpointRefUnavailableError {
    fn name(&self) -> Cow<'static, str> {
        "CheckpointRefUnavailableError".into()
    }
    fn message(&self) -> String {
        format!("checkpoint ref for turn {} is unavailable", self.turn_count)
    }
    fn props(&self) -> Map<String, Value> {
        props([("turnCount", self.turn_count.into())])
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
/// [`CheckpointServiceOptions::repository_gone`]: whether the repository at a `cwd` is gone for good.
pub type RepositoryGone = Rc<dyn Fn(String) -> LocalBoxFuture<'static, bool>>;
/// [`CheckpointServiceOptions::log`]: a message and its detail object.
pub type CheckpointLog = Rc<dyn Fn(&str, Option<&Value>)>;

/// What [`create_checkpoint_service`] is built with. TS extends `GitRunnerOptions`, of which the service reads only `gitEnv`.
#[derive(Clone, Default)]
pub struct CheckpointServiceOptions {
    /// The complete environment for every git child on this machine.
    pub git_env: Env,
    /// boxes: the git runner for a repository that is not on this machine (a box project's), by the command's `cwd`; `None`, or no
    /// function, runs git here. Fails when the box cannot be reached, which reports as any capture failure does.
    pub runner_for: Option<GitRunnerFor>,
    /// boxes: true when the repository at `cwd` is gone for good (its box was destroyed): a deleted thread then has no refs left to delete.
    pub repository_gone: Option<RepositoryGone>,
    /// Default: the system clock.
    pub clock: Option<Rc<dyn Clock>>,
    /// Best-effort diagnostics; never fails a turn.
    pub log: Option<CheckpointLog>,
}

/// The service's state. Every borrow ends before an `.await`.
struct Checkpoints {
    /// Picks the box's or the local runner per command, by its `cwd`.
    runner: Rc<dyn GitRunner>,
    repository_gone: Option<RepositoryGone>,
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
    /// Per thread: what a revert has yet to delete ([`Checkpoints::settle_owed_prune`]).
    owed_prunes: RefCell<HashMap<String, Rc<OwedPrune>>>,
}

struct OwedPrune {
    target_turn_count: i64,
    dropped_turn_counts: Vec<i64>,
}

/// Diffs by `thread\0from\0to\0ignore_whitespace`, in insertion order, and their total bytes.
#[derive(Default)]
struct DiffCache {
    entries: IndexMap<String, String>,
    bytes: usize,
}

impl DiffCache {
    /// Forget a thread's diffs.
    fn drop_thread(&mut self, thread_id: &str) {
        let prefix = format!("{thread_id}\0");
        let bytes = &mut self.bytes;
        self.entries.retain(|key, diff| {
            let keep = !key.starts_with(&prefix);
            if !keep {
                *bytes -= diff.len();
            }
            keep
        });
    }
    /// Insertion-ordered eviction against both cache bounds.
    fn insert(&mut self, key: String, diff: String) {
        let size = diff.len();
        if size > CHECKPOINT_DIFF_CACHE_MAX_BYTES {
            return;
        }
        if let Some(existing) = self.entries.shift_remove(&key) {
            self.bytes -= existing.len();
        }
        while self.entries.len() >= CHECKPOINT_DIFF_CACHE_LIMIT || self.bytes + size > CHECKPOINT_DIFF_CACHE_MAX_BYTES {
            let Some((_, evicted)) = self.entries.shift_remove_index(0) else { break };
            self.bytes -= evicted.len();
        }
        self.entries.insert(key, diff);
        self.bytes += size;
    }
}

/// The turn count a caller named, when a ref can carry it (`turn/<n>` takes a non-negative safe integer). Anything else counts as not named:
/// the derived counter still produces a checkpoint, because a bad number
/// from a caller must never cost the turn its checkpoint, nor fail it.
fn named_turn_count(value: Option<i64>, minimum: i64) -> Option<i64> {
    value.filter(|count| (minimum..=MAX_SAFE_INTEGER).contains(count))
}

/// The highest turn count the thread has, counting both the refs on disk and the fold's rows (a placeholder has a turn count but no ref yet).
/// Derived, never stored: a lost `meta.json` cannot desynchronise it.
///
/// Only the fallback now: the host numbers checkpoints by turn ORDER and says so through `turn_count`. This is what a caller that cannot
/// name the turn gets.
fn resolve_current_turn_count(ref_turn_counts: &[i64], checkpoints: &[Checkpoint]) -> i64 {
    let rows = checkpoints.iter().map(|checkpoint| checkpoint.checkpoint_turn_count);
    ref_turn_counts.iter().copied().chain(rows).fold(0, i64::max)
}

/// Add `turn_id` to the thread's window of [`COMPLETED_TURN_MEMORY`] ids.
fn remember(store: &RefCell<HashMap<String, IndexSet<String>>>, thread_id: &str, turn_id: &str) {
    let mut store = store.borrow_mut();
    let seen = store.entry(thread_id.to_owned()).or_default();
    seen.insert(turn_id.to_owned());
    // Insertion-ordered: drop the oldest ids once the window is full.
    while seen.len() > COMPLETED_TURN_MEMORY {
        seen.shift_remove_index(0);
    }
}
fn remembers(store: &RefCell<HashMap<String, IndexSet<String>>>, thread_id: &str, turn_id: &str) -> bool {
    store.borrow().get(thread_id).is_some_and(|seen| seen.contains(turn_id))
}

fn args(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| (*part).to_owned()).collect()
}

impl Checkpoints {
    /// Git errors reach timeline rows, so redact their paths and credentials.
    fn describe_error(&self, error: &Error) -> String {
        redact_stderr(error.message(), RedactOptions { home_dirs: &self.home_dirs, ..Default::default() })
    }

    fn drop_cache(&self, thread_id: &str) {
        self.diff_cache.borrow_mut().drop_thread(thread_id);
    }

    /// Every ref under the thread's prefix, whatever its shape.
    async fn list_ref_names(&self, thread_id: &str, cwd: &str) -> Result<Vec<String>> {
        let result = self
            .runner
            .run(GitRunInput {
                operation: "checkpoints.listRefs".to_owned(),
                cwd: cwd.to_owned(),
                args: args(&["for-each-ref", "--format=%(refname)", &checkpoint_ref_namespace(thread_id)?]),
                max_output_bytes: Some(1_000_000),
                // A truncated listing would silently leave refs behind during pruning.
                output_mode: Some(GitOutputMode::Error),
                ..Default::default()
            })
            .await?;
        Ok(result.stdout.split('\n').map(str16::trim).filter(|line| !line.is_empty()).map(str::to_owned).collect())
    }

    /// Every turn count this thread has a ref for, ascending.
    async fn list_ref_turn_counts(&self, thread_id: &str, cwd: &str) -> Result<Vec<i64>> {
        let mut counts = vec![];
        for name in self.list_ref_names(thread_id, cwd).await? {
            counts.extend(turn_count_from_checkpoint_ref(thread_id, &name)?);
        }
        counts.sort();
        Ok(counts)
    }

    /// Delete refs and **prove it**. A swallowed failure here is not cosmetic: the rewind would report
    /// a completed revert while `turn/<target+1…N>` still exist, and the next `capture_turn_end` would
    /// then derive its turn count, and its baseline, from the branch the user just discarded.
    ///
    /// Ref deletion is also the operation most exposed to `packed-refs.lock` contention with a user's own git, which is exactly what the
    /// runner's transient retry exists for.
    async fn delete_refs(&self, thread_id: &str, cwd: &str, refs: &[String]) -> Result<()> {
        if refs.is_empty() {
            return Ok(());
        }
        let command = |args: Vec<String>| GitRunInput {
            operation: "checkpoints.deleteRefs".to_owned(),
            cwd: cwd.to_owned(),
            args,
            retry_transient: true,
            ..Default::default()
        };
        let stdin: String = refs.iter().map(|name| format!("delete {name}\0\0")).collect();
        let batch = self.runner.run(GitRunInput { stdin: Some(stdin), ..command(args(&["update-ref", "-z", "--stdin"])) }).await;
        let Err(batch_error) = batch else { return Ok(()) };
        (self.log)(
            "checkpoint batch ref delete failed; falling back to one at a time",
            Some(&json!({ "detail": self.describe_error(&batch_error) })),
        );
        for name in refs {
            let _ = self.runner.run(GitRunInput { allow_non_zero_exit: true, ..command(args(&["update-ref", "-d", name])) }).await;
        }
        // Only the fallback path pays for a re-listing: it is the only one whose per-ref failures were deliberately tolerated.
        let remaining: IndexSet<String> = self.list_ref_names(thread_id, cwd).await?.into_iter().collect();
        let survivors: Vec<String> = refs.iter().filter(|name| remaining.contains(*name)).cloned().collect();
        if !survivors.is_empty() {
            return Err(CheckpointRefDeleteError::new(survivors, self.describe_error(&batch_error)).into());
        }
        Ok(())
    }

    /// Keep the newest [`CHECKPOINT_REF_LIMIT`] refs; prune oldest-first.
    async fn prune_to_cap(&self, thread_id: &str, cwd: &str) -> Result<()> {
        let turn_counts = self.list_ref_turn_counts(thread_id, cwd).await?;
        if turn_counts.len() <= CHECKPOINT_REF_LIMIT {
            return Ok(());
        }
        let excess = turn_counts.len() - CHECKPOINT_REF_LIMIT;
        let doomed = refs_of(thread_id, turn_counts.into_iter().take(excess))?;
        self.delete_refs(thread_id, cwd, &doomed).await?;
        self.drop_cache(thread_id);
        Ok(())
    }

    /// Every turn count the thread has a ref for; `None` when `cwd` is in no git work tree. Fails when git, or its box, could not answer.
    async fn published_turn_counts(&self, thread_id: &str, cwd: &str) -> Result<Option<Vec<i64>>> {
        if !is_inside_work_tree(&*self.runner, cwd).await? {
            return Ok(None);
        }
        self.settle_owed_prune(thread_id, cwd).await?;
        self.list_ref_turn_counts(thread_id, cwd).await.map(Some)
    }

    /// Delete the refs a revert drops; owed until it succeeds. Nothing is captured for the thread before that: a dropped turn's ref would pass for
    /// the new turn's baseline, and a new ref would be deleted with the dropped ones.
    async fn settle_owed_prune(&self, thread_id: &str, cwd: &str) -> Result<()> {
        let owed = self.owed_prunes.borrow().get(thread_id).cloned();
        let Some(owed) = owed else { return Ok(()) };
        let turn_counts = self.list_ref_turn_counts(thread_id, cwd).await?;
        // Above the target, plus the dropped turns' own counts: a thread written before checkpoints were numbered by turn order carries dense
        // counts, so the 28th turn of a resumed thread can own `turn/2`, well below any target that drops it.
        let dropped = |count: &i64| *count > owed.target_turn_count || owed.dropped_turn_counts.contains(count);
        let doomed = refs_of(thread_id, turn_counts.into_iter().filter(dropped))?;
        self.delete_refs(thread_id, cwd, &doomed).await?;
        self.drop_cache(thread_id);
        let mut owed_prunes = self.owed_prunes.borrow_mut();
        if owed_prunes.get(thread_id).is_some_and(|current| Rc::ptr_eq(current, &owed)) {
            owed_prunes.remove(thread_id);
        }
        Ok(())
    }

    async fn capture_baseline(&self, input: CaptureBaselineInput) -> Result<Option<CaptureResult>> {
        let CaptureBaselineInput { thread_id, cwd, .. } = &input;
        // Recorded before the early returns: knowing which turn started is useful even when the ref is already there (the second, idempotent
        // call).
        if let Some(turn_id) = input.turn_id.as_ref().filter(|turn_id| !turn_id.is_empty()) {
            self.started_turns.borrow_mut().insert(thread_id.clone(), turn_id.clone());
        }
        let turn_count_above = |ref_turn_counts: &[i64]| {
            named_turn_count(input.turn_count, 0)
                .unwrap_or_else(|| resolve_current_turn_count(ref_turn_counts, input.checkpoints.as_ref().map_or(&[], |rows| rows.as_slice())))
        };
        let failed = |turn_count: i64, error: Error| {
            let detail = self.describe_error(&error);
            (self.log)(
                "checkpoint baseline capture failed",
                Some(&json!({ "threadId": thread_id, "turnCount": turn_count, "detail": detail })),
            );
            let name = checkpoint_ref_for_thread_turn(thread_id, turn_count)?;
            Ok(Some(CaptureResult { turn_count, r#ref: name, status: CheckpointStatus::Error, detail: Some(detail) }))
        };
        let ref_turn_counts = match self.published_turn_counts(thread_id, cwd).await {
            Ok(Some(counts)) => counts,
            Ok(None) => return Ok(None),
            Err(error) => return failed(turn_count_above(&[]), error),
        };
        let turn_count = turn_count_above(&ref_turn_counts);
        let name = checkpoint_ref_for_thread_turn(thread_id, turn_count)?;
        if ref_turn_counts.contains(&turn_count) {
            // Idempotent: the baseline for this turn is already published. This answers `ready`, NOT `None`: `None` means "this project has no
            // checkpoints at all", and a caller that conflates the two would mark every thread checkpoint-less from its second turn onwards,
            // when the baseline is always already there.
            return Ok(Some(CaptureResult { turn_count, r#ref: name, status: CheckpointStatus::Ready, detail: None }));
        }
        if let Err(error) = capture_checkpoint(&*self.runner, CaptureInput { cwd: cwd.clone(), r#ref: name.clone() }).await {
            return failed(turn_count, error);
        }
        self.drop_cache(thread_id);
        let _ = self.prune_to_cap(thread_id, cwd).await;
        Ok(Some(CaptureResult { turn_count, r#ref: name, status: CheckpointStatus::Ready, detail: None }))
    }

    async fn capture_turn_end(&self, input: CaptureTurnEndInput) -> Result<Option<TurnDiffSummary>> {
        let CaptureTurnEndInput { thread_id, cwd, turn_id, active_turn_id, .. } = &input;
        let checkpoints: &[Checkpoint] = input.checkpoints.as_ref().map_or(&[], |rows| rows.as_slice());
        if let Some(turn_id) = turn_id {
            // When a primary turn is active, only that turn may produce a completion checkpoint.
            if active_turn_id.as_ref().is_some_and(|active| active != turn_id) {
                return Ok(None);
            }
            // A late or replayed `turn.completed`/`turn.aborted` for a turn this service already captured must not mint a second checkpoint: it
            // would consume a slot in the 200-ref cap and shift every later turn count. The fold's rows below say the same thing when the
            // caller passes them; this memory holds even when it does not.
            if remembers(&self.completed_turns, thread_id, turn_id) {
                return Ok(None);
            }
            // A turn a revert truncated no longer exists; its late capture would land a checkpoint above the revert target and undo the rewind
            // .
            if remembers(&self.truncated_turns, thread_id, turn_id) {
                return Ok(None);
            }
            // A turn the host never recorded as started is not the session's turn either (T3: `CheckpointReactor.ts:981-987`). Only positive
            // knowledge skips: with no record at all the capture proceeds, as before.
            let other_turn_started = self.started_turns.borrow().get(thread_id).is_some_and(|started| started != turn_id);
            if other_turn_started && active_turn_id.as_ref() != Some(turn_id) {
                return Ok(None);
            }
            // Only skip for a real (non-placeholder) checkpoint: ingestion may insert a `missing` placeholder before this runs, and that must
            // not prevent the real git capture.
            if checkpoints.iter().any(|row| row.turn_id.as_ref() == Some(turn_id) && row.status != CheckpointStatus::Missing) {
                return Ok(None);
            }
        }

        let placeholder = turn_id
            .as_ref()
            .and_then(|turn_id| checkpoints.iter().find(|row| row.turn_id.as_ref() == Some(turn_id) && row.status == CheckpointStatus::Missing));
        // The turn's own ordinal when the host names it: the numbers are the turns', not a counter over whatever happened to be captured.
        // Else a placeholder is reused at its own turn count rather than incremented past, or the turn the user sees would point at a ref
        // nothing captured.
        let turn_count_above = |ref_turn_counts: &[i64]| {
            named_turn_count(input.turn_count, 1).unwrap_or_else(|| match placeholder {
                Some(placeholder) => placeholder.checkpoint_turn_count,
                // A fold row may carry any count: one past every integer is refused below, as TS's `TypeError`.
                None => resolve_current_turn_count(ref_turn_counts, checkpoints).saturating_add(1),
            })
        };
        let assistant_message_id =
            input.assistant_message_id.clone().or_else(|| placeholder.and_then(|placeholder| placeholder.assistant_message_id.clone()));

        // Stamped when the turn end was OBSERVED, deliberately not when the diff finished: the rule is that a late diff never extends the
        // turn's recorded duration. (The turn itself is settled by the fold from session status; this event carries no turn timing at all.)
        let completed_at = self.clock.now_iso();

        let summary = |capture: CaptureResult, files: Vec<CheckpointFile>| TurnDiffSummary {
            capture,
            turn_id: turn_id.clone(),
            files,
            assistant_message_id: assistant_message_id.clone(),
            completed_at: completed_at.clone(),
        };
        let failed = |turn_count: i64, error: Error| {
            let detail = self.describe_error(&error);
            (self.log)("checkpoint capture failed", Some(&json!({ "threadId": thread_id, "turnCount": turn_count, "detail": detail })));
            let name = checkpoint_ref_for_thread_turn(thread_id, turn_count)?;
            Ok(Some(summary(CaptureResult { turn_count, r#ref: name, status: CheckpointStatus::Error, detail: Some(detail) }, vec![])))
        };

        let ref_turn_counts = match self.published_turn_counts(thread_id, cwd).await {
            Ok(Some(counts)) => counts,
            Ok(None) => return Ok(None),
            Err(error) => return failed(turn_count_above(&[]), error),
        };
        let turn_count = turn_count_above(&ref_turn_counts);
        let name = checkpoint_ref_for_thread_turn(thread_id, turn_count)?;

        let from_turn_count = (turn_count - 1).max(0);
        let from_ref = checkpoint_ref_for_thread_turn(thread_id, from_turn_count)?;
        // Git may have been initialised during this turn, leaving no baseline.
        let baseline_commit = resolve_checkpoint_commit(&*self.runner, cwd, &from_ref).await.unwrap_or(None);

        if let Err(error) = capture_checkpoint(&*self.runner, CaptureInput { cwd: cwd.clone(), r#ref: name.clone() }).await {
            return failed(turn_count, error);
        }
        self.drop_cache(thread_id);
        if let Some(turn_id) = turn_id {
            remember(&self.completed_turns, thread_id, turn_id);
        }

        let mut files = vec![];
        let mut detail = None;
        if baseline_commit.is_some() {
            let numstat = self
                .runner
                .run(GitRunInput {
                    operation: "checkpoints.numstat".to_owned(),
                    cwd: cwd.clone(),
                    args: args(&[
                        "diff",
                        "--numstat",
                        "-z",
                        "--no-color",
                        "--no-ext-diff",
                        "--no-textconv",
                        &format!("{from_ref}^{{commit}}"),
                        &format!("{name}^{{commit}}"),
                    ]),
                    max_output_bytes: Some(CHECKPOINT_DIFF_MAX_OUTPUT_BYTES),
                    // A half-read numstat would under-report the turn's changed files, which is worse than reporting none.
                    output_mode: Some(GitOutputMode::Error),
                    ..Default::default()
                })
                .await;
            match numstat {
                Ok(numstat) => files = parse_turn_diff_files_from_numstat(&numstat.stdout),
                Err(error) => {
                    let text = format!("Checkpoint captured, but the turn diff summary is unavailable: {}", self.describe_error(&error));
                    (self.log)("checkpoint diff summary failed", Some(&json!({ "threadId": thread_id, "turnCount": turn_count, "detail": text })));
                    detail = Some(text);
                }
            }
        } else {
            // Keep the completion checkpoint for future turns, but do not invent a baseline or diff against a ref that does not exist.
            (self.log)("checkpoint capture has no pre-turn baseline", Some(&json!({ "threadId": thread_id, "fromTurnCount": from_turn_count })));
        }

        let _ = self.prune_to_cap(thread_id, cwd).await;

        Ok(Some(summary(CaptureResult { turn_count, r#ref: name, status: CheckpointStatus::Ready, detail }, files)))
    }

    /// What a diff uses when the `from` checkpoint has no ref: the current HEAD commit, or the empty tree when the repository has no commit at
    /// all (the oid is computed, never hard-coded: it differs between sha1 and sha256 repositories, and `hash-object` without `-w` writes
    /// nothing).
    async fn baseline_fallback_revision(&self, cwd: &str) -> Result<String> {
        let head = self
            .runner
            .run(GitRunInput {
                operation: "checkpoints.resolveHeadCommit".to_owned(),
                cwd: cwd.to_owned(),
                args: args(&["rev-parse", "--verify", "--quiet", "HEAD^{commit}"]),
                allow_non_zero_exit: true,
                max_output_bytes: Some(4_096),
                ..Default::default()
            })
            .await?;
        let commit = str16::trim(&head.stdout);
        if head.exit_code == 0 && !commit.is_empty() {
            return Ok(commit.to_owned());
        }
        let empty_tree = self
            .runner
            .run(GitRunInput {
                operation: "checkpoints.emptyTree".to_owned(),
                cwd: cwd.to_owned(),
                args: args(&["hash-object", "-t", "tree", "/dev/null"]),
                max_output_bytes: Some(4_096),
                ..Default::default()
            })
            .await?;
        Ok(str16::trim(&empty_tree.stdout).to_owned())
    }

    async fn read_turn_diff(&self, input: ReadTurnDiffInput) -> Result<String> {
        let ReadTurnDiffInput { thread_id, cwd, from_turn_count, to_turn_count, ignore_whitespace } = &input;
        let (from_turn_count, to_turn_count) = (*from_turn_count, *to_turn_count);
        let ignore_whitespace = ignore_whitespace.unwrap_or(false);
        // `from === to` short-circuits without touching git.
        if from_turn_count == to_turn_count {
            return Ok(String::new());
        }
        let cache_key = format!("{thread_id}\0{from_turn_count}\0{to_turn_count}\0{}", i32::from(ignore_whitespace));
        let cached = self.diff_cache.borrow().entries.get(&cache_key).cloned();
        if let Some(cached) = cached {
            return Ok(cached);
        }

        let in_repo = is_inside_work_tree(&*self.runner, cwd).await?;
        let ref_turn_counts = if in_repo { self.list_ref_turn_counts(thread_id, cwd).await? } else { vec![] };
        let available_turn_count = ref_turn_counts.iter().copied().fold(0, i64::max);
        // A turn above the thread's highest checkpoint is a 404, not an empty diff.
        if to_turn_count > available_turn_count {
            return Err(CheckpointTurnRangeError::new(to_turn_count, available_turn_count).into());
        }
        if !ref_turn_counts.contains(&to_turn_count) {
            return Err(CheckpointRefUnavailableError::new(to_turn_count).into());
        }

        let to_ref = checkpoint_ref_for_thread_turn(thread_id, to_turn_count)?;
        // 404 is reserved for a turn ABOVE the highest checkpoint. A turn at or below it whose baseline is simply gone (git was initialised
        // during the turn, or the 200-ref cap pruned it) still has a real answer: diff it against HEAD, and against the empty tree when there is
        // not even a HEAD. (T3 does the same through `diffCheckpoints({fallbackFromToHead})`.)
        let from_revision = if ref_turn_counts.contains(&from_turn_count) {
            format!("{}^{{commit}}", checkpoint_ref_for_thread_turn(thread_id, from_turn_count)?)
        } else {
            self.baseline_fallback_revision(cwd).await?
        };
        let mut args = args(&["diff", "--patch", "--no-color", "--no-ext-diff", "--no-textconv", "--src-prefix=a/", "--dst-prefix=b/"]);
        if ignore_whitespace {
            args.push("--ignore-all-space".to_owned());
        }
        args.extend([from_revision, format!("{to_ref}^{{commit}}")]);
        let result = self
            .runner
            .run(GitRunInput {
                operation: "checkpoints.diff".to_owned(),
                cwd: cwd.clone(),
                args,
                max_output_bytes: Some(CHECKPOINT_DIFF_MAX_OUTPUT_BYTES),
                output_mode: Some(GitOutputMode::Truncate),
                append_truncation_marker: true,
                ..Default::default()
            })
            .await?;

        self.diff_cache.borrow_mut().insert(cache_key, result.stdout.clone());
        Ok(result.stdout)
    }

    async fn prune_above(&self, input: PruneAboveInput) -> Result<()> {
        let PruneAboveInput { thread_id, cwd, target_turn_count, dropped_turn_counts } = input;
        // A revert truncates the conversation, and a turn that was in flight when it happened is now a turn that no longer exists (its
        // late capture otherwise lands a `thread.turn-diff-completed` above the revert target and visibly undoes the rewind in the head).
        // Remember exactly those ids, ids we positively know were started before the revert, and refuse their completion checkpoints. An id we
        // never saw start is left alone, so no legitimate capture is lost.
        let started = self.started_turns.borrow_mut().remove(&thread_id);
        if let Some(started) = started {
            remember(&self.truncated_turns, &thread_id, &started);
        }
        let mut owed = OwedPrune { target_turn_count, dropped_turn_counts: dropped_turn_counts.unwrap_or_default() };
        if let Some(before) = self.owed_prunes.borrow().get(&thread_id) {
            owed.target_turn_count = owed.target_turn_count.min(before.target_turn_count);
            owed.dropped_turn_counts.extend(&before.dropped_turn_counts);
        }
        self.owed_prunes.borrow_mut().insert(thread_id.clone(), Rc::new(owed));
        if !is_inside_work_tree(&*self.runner, &cwd).await? {
            self.owed_prunes.borrow_mut().remove(&thread_id);
            return Ok(());
        }
        self.settle_owed_prune(&thread_id, &cwd).await
    }

    async fn delete_thread_refs(&self, input: DeleteThreadRefsInput) -> Result<()> {
        let DeleteThreadRefsInput { thread_id, cwd } = &input;
        // Per-thread memory goes whatever git says: the thread is being deleted, so nothing may keep growing on its behalf.
        self.started_turns.borrow_mut().remove(thread_id);
        self.completed_turns.borrow_mut().remove(thread_id);
        self.truncated_turns.borrow_mut().remove(thread_id);
        self.owed_prunes.borrow_mut().remove(thread_id);
        self.drop_cache(thread_id);
        if let Some(repository_gone) = &self.repository_gone
            && repository_gone(cwd.clone()).await
        {
            return Ok(());
        }
        if !is_inside_work_tree(&*self.runner, cwd).await? {
            return Ok(());
        }
        let refs = self.list_ref_names(thread_id, cwd).await?;
        self.delete_refs(thread_id, cwd, &refs).await
    }
}

fn refs_of(thread_id: &str, turn_counts: impl Iterator<Item = i64>) -> Result<Vec<String>> {
    turn_counts.map(|turn_count| checkpoint_ref_for_thread_turn(thread_id, turn_count)).collect()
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

/// boxes: a box project's git runs in its box, and its refs live in the box's repository. Picked per command by its
/// `cwd`, so every step of the service is unchanged.
struct PickingRunner {
    local: Rc<dyn GitRunner>,
    runner_for: Option<GitRunnerFor>,
}
impl PickingRunner {
    /// The runner of a repository elsewhere; `None` is the local one.
    async fn elsewhere(&self, cwd: &str) -> Result<Option<Rc<dyn GitRunner>>> {
        match &self.runner_for {
            Some(runner_for) => runner_for(cwd.to_owned()).await,
            None => Ok(None),
        }
    }
}
#[async_trait(?Send)]
impl GitRunner for PickingRunner {
    async fn run(&self, input: GitRunInput) -> Result<GitRunResult> {
        let runner = self.elsewhere(&input.cwd).await?.unwrap_or_else(|| self.local.clone());
        runner.run(input).await
    }
    async fn files_for(&self, cwd: &str) -> Result<Option<Rc<dyn GitRunnerFiles>>> {
        match self.elsewhere(cwd).await? {
            Some(runner) => runner.files_for(cwd).await,
            None => Ok(None),
        }
    }
}

/// A checkpoint service with its own git permit pool: the host builds one.
pub fn create_checkpoint_service(options: CheckpointServiceOptions) -> Rc<dyn CheckpointService> {
    let CheckpointServiceOptions { git_env, runner_for, repository_gone, clock, log } = options;
    let home_dirs = ["HOME", "USERPROFILE"].iter().filter_map(|key| git_env.get(*key)).filter(|dir| str16::len(dir) > 1).cloned().collect();
    let local = create_git_runner(GitRunnerOptions { git_env, ..Default::default() });
    Rc::new(SharedCheckpoints(Rc::new(Checkpoints {
        runner: Rc::new(PickingRunner { local, runner_for }),
        repository_gone,
        clock: clock.unwrap_or_else(system_clock),
        log: log.unwrap_or_else(|| Rc::new(|_, _| {})),
        home_dirs,
        diff_cache: RefCell::default(),
        started_turns: RefCell::default(),
        completed_turns: RefCell::default(),
        truncated_turns: RefCell::default(),
        owed_prunes: RefCell::default(),
    })))
}

#[cfg(test)]
#[path = "box_runner_test.rs"]
mod box_runner_test;
#[cfg(test)]
#[path = "service_test.rs"]
mod service_test;
