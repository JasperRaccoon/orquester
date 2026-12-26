//! Port of apps/daemon/src/knowledge/linking/mykg-files.ts
//!
//! Knowledge Graph linking: where myKG keeps a session and how far a run is (myKG 0.4.10: `cli.py` `_make_session_dirs`, `orchestrator.py`
//! `PipelineState.save`, `pass2.py` `run_pass2_batched`).
//!
//! `<mykgDir>/mykg_sessions/<session>/{input,intermediate,output}`; the graph is `output/nodes.jsonl` + `output/edges.jsonl`.
//! `intermediate/pipeline_state.json` holds a status per step (`pending | running | waiting | done | failed`) and the failed steps' `errors`; its
//! top-level `status` is ALWAYS "running", so it is never read. `intermediate/pass2_progress.json` (`total_batches`, `completed`, `failed`) is advisory
//! and only exists in Pass 2.
use indexmap::IndexSet;
use rt::{Result, path, re};

pub const MYKG_SESSIONS_DIR: &str = "mykg_sessions";

/// Where one session's files are.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MykgSessionPaths {
    pub root: String,
    pub input: String,
    pub intermediate: String,
    pub output: String,
    pub nodes: String,
    pub edges: String,
}

/// The paths of `session` under `mykg_dir`.
pub fn mykg_session_paths(mykg_dir: &str, session: &str) -> MykgSessionPaths {
    let root = path::join(&[mykg_dir, MYKG_SESSIONS_DIR, session]);
    let output = path::join(&[&root, "output"]);
    MykgSessionPaths {
        input: path::join(&[&root, "input"]),
        intermediate: path::join(&[&root, "intermediate"]),
        nodes: path::join(&[&output, "nodes.jsonl"]),
        edges: path::join(&[&output, "edges.jsonl"]),
        output,
        root,
    }
}

/// myKG session names are UTC timestamps (`2026-10-23T10-00-00`); anything path-like is refused.
pub fn is_mykg_session_name(name: &str) -> bool {
    re!(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$").test(name) && !name.contains("..")
}

/// myKG's corpus record (`step_ingest.py`): relative `.md` path → `{content, sha256, token_count}`.
pub const MYKG_MANIFEST_FILE: &str = "file_manifest.json";
/// The daemon's copy of the manifest as of the last run that succeeded (in the session root, beside myKG's dirs).
pub const COMMITTED_MANIFEST_FILE: &str = "orquester-committed-manifest.json";
/// The daemon's copy of `output/` as of the last run that succeeded (in the session root, beside myKG's dirs).
pub const GOOD_GRAPH_DIR: &str = "orquester-good-graph";

/// Before an `--update` / `--append-with-grow-schema` run: myKG's append ingest rewrites `file_manifest.json` (new hashes in, deleted entries out)
/// BEFORE Pass 2 evicts and re-extracts the changed entries, so a run that dies or fails after its ingest leaves a manifest that already "has" its edits:
/// the next `--update` sees nothing to do, the evicted entries drop out of the graph for good, and with no change no graph is written at all (verified on
/// the installed 0.4.10). So the manifest of the last good run is kept beside the session and put back before every update until a run succeeds
/// ([`commit_mykg_manifest`]); myKG then re-detects every change since that run, and the tasks the failed attempt answered are reused from its outbox cache.
pub async fn guard_mykg_manifest(paths: &MykgSessionPaths) -> Result<()> {
    todo!()
}

/// A run succeeded: `output/` is kept as the good graph ([`GOOD_GRAPH_DIR`], the files written to a fresh directory, then swapped in). myKG's `--update`
/// deletes `output/` when it starts and writes it again at the end, so a run that fails or is stopped leaves no graph on disk; this copy is what
/// [`restore_good_graph`] puts back.
pub async fn save_good_graph(paths: &MykgSessionPaths) -> Result<()> {
    todo!()
}

/// Puts the good graph back into `output/` when `output/` has no complete graph (no `nodes.jsonl` or no `edges.jsonl`): after a run that did not succeed, or
/// at a start that finds it so. Only while no myKG process runs on the session (the caller's). Answers whether it restored one. A later `--update` deletes
/// `output/` again when it starts and writes its own.
pub async fn restore_good_graph(paths: &MykgSessionPaths) -> Result<bool> {
    todo!()
}

/// A run succeeded: its manifest is the good one now.
pub async fn commit_mykg_manifest(paths: &MykgSessionPaths) -> Result<()> {
    todo!()
}

/// Drops entries from myKG's manifest AND the daemon's committed copy (phase 2 spec, "Automatic re-linking"): myKG's next `--update` then sees them as new
/// files, evicts their shards (per-file and `pass2_raw_batches`) and extracts them again. Both, because [`guard_mykg_manifest`] puts the committed copy back
/// before every update after a run that did not succeed. Run after it and before the child is spawned; idempotent. Answers how many keys went.
pub async fn drop_manifest_entries(paths: &MykgSessionPaths, entry_ids: &[String]) -> Result<i64> {
    todo!()
}

/// Entry ids in myKG's manifest (`<id>.md` keys), or `None` when it does not read.
pub async fn read_manifest_entry_ids(intermediate_dir: &str) -> Option<IndexSet<String>> {
    todo!()
}

/// A step that failed, with myKG's error text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MykgFailedStep {
    pub step: String,
    pub error: String,
}

/// Pass 2's batches (one per entry with `batch_per_file`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MykgPass2Progress {
    pub done: i64,
    pub total: i64,
}

/// How far a run is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MykgProgress {
    /// The step running now, else the last one that is not done; `None` when nothing is known.
    pub step: Option<String>,
    pub failed: Vec<MykgFailedStep>,
    /// While Pass 2 runs.
    pub pass2: Option<MykgPass2Progress>,
}

/// Reads a session's progress files; a missing or half-written file reads as "unknown".
pub async fn read_mykg_progress(intermediate_dir: &str) -> MykgProgress {
    todo!()
}

/// myKG's log in the session root (rotated to `run.log.1` … `.3`, `logging.backup_count`).
pub const MYKG_LOG_FILE: &str = "run.log";
const MYKG_LOG_BACKUPS: i64 = 3;

/// How an interrupted schema-growth run goes on ([`grow_schema_resume`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GrowSchemaResume {
    /// Growing the schema again.
    Grow,
    /// As a plain update on the schema an attempt already grew, re-extracting the old entries whose back-fill that attempt did not finish (entry ids).
    Update { backfill: Vec<String> },
}

/// Decides how an interrupted schema-growth run goes on (myKG 0.4.10). Resuming it with `--append-with-grow-schema` again locks the GROWN schema as the base
/// (`cli.py` reads it from `intermediate/schema.ttl`, which the locked Pass 1 overwrote) and grows it once more: a new schema, so every Pass 2 prompt changes
/// and none of the earlier attempt's answers is reused.
///
/// - The schema did not grow since `since` (the last run that succeeded, else this run's start: `schema_flatten`, force-run right after the locked Pass 1,
///   completed before it): `Grow`.
/// - It did: the run goes on as an update on that schema. The back-fill (Pass 2's surgical re-extraction of OLD entries for the new types,
///   `steps/step_pass2.py` `_grow_schema_backfill`) only runs in a growing attempt, and myKG records which entries it picked nowhere but its log: the last
///   attempt's log names them ("grow_schema back-fill: re-extracting N old file(s), chunks {…}") and shows it finished when Pass 2 proper started after it
///   ("Pass 2 batched —"). Unfinished, those entries are re-extracted in full on the grown schema (`backfill`). A last attempt that was an update already had
///   them handed on.
/// - The last growing attempt grew the schema but never reached its back-fill decision (it died between the two steps, in the same second): `Grow`, the only
///   way to have a back-fill.
pub async fn grow_schema_resume(paths: &MykgSessionPaths, since: &str) -> GrowSchemaResume {
    todo!()
}

/// Entry ids whose extraction myKG gave up on (`intermediate/failed_chunks.json`, keyed by input file).
pub async fn read_failed_entry_ids(intermediate_dir: &str) -> Vec<String> {
    todo!()
}
