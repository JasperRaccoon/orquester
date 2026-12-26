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
use rt::fs::{self, MkdirOptions, RmOptions, WriteFileOptions};
use rt::json::{self, Value};
use rt::{Result, crypto, date, path, re};
use serde_json::Map;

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

async fn exists(path: &str) -> bool {
    fs::stat(path).await.is_ok()
}

async fn copy_atomic(from: &str, to: &str) -> Result<()> {
    let tmp = format!("{to}.{}.tmp", crypto::random_uuid());
    fs::copy_file(from, &tmp, 0).await?;
    fs::rename(&tmp, to).await
}

async fn read_json(path: &str) -> Option<Value> {
    json::parse(&fs::read_file_to_string(path).await.ok()?).ok()
}

/// The JSON object a file holds; `None` for anything else in it, or no file.
async fn read_record(path: &str) -> Option<Map<String, Value>> {
    match read_json(path).await {
        Some(Value::Object(record)) => Some(record),
        _ => None,
    }
}

/// Before an `--update` / `--append-with-grow-schema` run: myKG's append ingest rewrites `file_manifest.json` (new hashes in, deleted entries out)
/// BEFORE Pass 2 evicts and re-extracts the changed entries, so a run that dies or fails after its ingest leaves a manifest that already "has" its edits:
/// the next `--update` sees nothing to do, the evicted entries drop out of the graph for good, and with no change no graph is written at all (verified on
/// the installed 0.4.10). So the manifest of the last good run is kept beside the session and put back before every update until a run succeeds
/// ([`commit_mykg_manifest`]); myKG then re-detects every change since that run, and the tasks the failed attempt answered are reused from its outbox cache.
pub async fn guard_mykg_manifest(paths: &MykgSessionPaths) -> Result<()> {
    let manifest = path::join(&[&paths.intermediate, MYKG_MANIFEST_FILE]);
    let committed = path::join(&[&paths.root, COMMITTED_MANIFEST_FILE]);
    if exists(&committed).await {
        copy_atomic(&committed, &manifest).await
    } else if exists(&manifest).await {
        copy_atomic(&manifest, &committed).await
    } else {
        Ok(())
    }
}

/// A run succeeded: `output/` is kept as the good graph ([`GOOD_GRAPH_DIR`], the files written to a fresh directory, then swapped in). myKG's `--update`
/// deletes `output/` when it starts and writes it again at the end, so a run that fails or is stopped leaves no graph on disk; this copy is what
/// [`restore_good_graph`] puts back.
pub async fn save_good_graph(paths: &MykgSessionPaths) -> Result<()> {
    let target = path::join(&[&paths.root, GOOD_GRAPH_DIR]);
    let fresh = format!("{target}.{}.tmp", crypto::random_uuid());
    let old = format!("{target}.{}.old", crypto::random_uuid());
    fs::mkdir(&fresh, MkdirOptions::RECURSIVE.mode(0o700)).await?;
    let saved = async {
        for entry in fs::readdir_types(&paths.output).await? {
            if entry.is_file() {
                fs::copy_file(&path::join(&[&paths.output, &entry.name]), &path::join(&[&fresh, &entry.name]), 0).await?;
            }
        }
        let had_one = exists(&target).await;
        if had_one {
            fs::rename(&target, &old).await?;
        }
        fs::rename(&fresh, &target).await?;
        if had_one {
            fs::rm(&old, RmOptions::RECURSIVE_FORCE).await?;
        }
        Ok(())
    };
    let saved = saved.await;
    if saved.is_err() {
        let _ = fs::rm(&fresh, RmOptions::RECURSIVE_FORCE).await;
    }
    saved
}

/// Puts the good graph back into `output/` when `output/` has no complete graph (no `nodes.jsonl` or no `edges.jsonl`): after a run that did not succeed, or
/// at a start that finds it so. Only while no myKG process runs on the session (the caller's). Answers whether it restored one. A later `--update` deletes
/// `output/` again when it starts and writes its own.
pub async fn restore_good_graph(paths: &MykgSessionPaths) -> Result<bool> {
    if exists(&paths.nodes).await && exists(&paths.edges).await {
        return Ok(false);
    }
    let source = path::join(&[&paths.root, GOOD_GRAPH_DIR]);
    if !exists(&path::join(&[&source, "nodes.jsonl"])).await || !exists(&path::join(&[&source, "edges.jsonl"])).await {
        return Ok(false);
    }
    fs::mkdir(&paths.output, MkdirOptions::RECURSIVE).await?;
    for entry in fs::readdir_types(&source).await? {
        if entry.is_file() {
            copy_atomic(&path::join(&[&source, &entry.name]), &path::join(&[&paths.output, &entry.name])).await?;
        }
    }
    Ok(true)
}

/// A run succeeded: its manifest is the good one now.
pub async fn commit_mykg_manifest(paths: &MykgSessionPaths) -> Result<()> {
    fs::rm(&path::join(&[&paths.root, COMMITTED_MANIFEST_FILE]), RmOptions::FORCE).await
}

/// Drops entries from myKG's manifest AND the daemon's committed copy (phase 2 spec, "Automatic re-linking"): myKG's next `--update` then sees them as new
/// files, evicts their shards (per-file and `pass2_raw_batches`) and extracts them again. Both, because [`guard_mykg_manifest`] puts the committed copy back
/// before every update after a run that did not succeed. Run after it and before the child is spawned; idempotent. Answers how many keys went.
pub async fn drop_manifest_entries(paths: &MykgSessionPaths, entry_ids: &[String]) -> Result<i64> {
    let files: IndexSet<String> = entry_ids.iter().map(|id| format!("{id}.md")).collect();
    let mut dropped = 0;
    for file in [path::join(&[&paths.intermediate, MYKG_MANIFEST_FILE]), path::join(&[&paths.root, COMMITTED_MANIFEST_FILE])] {
        let Some(mut manifest) = read_record(&file).await else { continue };
        let before = manifest.len();
        manifest.retain(|key, _| !files.contains(&path::basename(key)));
        let removed = before - manifest.len();
        if removed == 0 {
            continue;
        }
        let tmp = format!("{file}.{}.tmp", crypto::random_uuid());
        fs::write_file_with(&tmp, json::stringify_pretty(&manifest, 2), WriteFileOptions::new().mode(0o600)).await?;
        fs::rename(&tmp, &file).await?;
        dropped += removed as i64;
    }
    Ok(dropped)
}

/// Entry ids in myKG's manifest (`<id>.md` keys), or `None` when it does not read.
pub async fn read_manifest_entry_ids(intermediate_dir: &str) -> Option<IndexSet<String>> {
    let manifest = read_record(&path::join(&[intermediate_dir, MYKG_MANIFEST_FILE])).await?;
    Some(manifest.keys().filter_map(|key| path::basename(key).strip_suffix(".md").map(str::to_owned)).collect())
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
    let state = read_record(&path::join(&[intermediate_dir, "pipeline_state.json"])).await.unwrap_or_default();
    let mut progress = MykgProgress::default();
    if let Some(steps) = json::record(state.get("steps")) {
        let mut last_open = None;
        for (name, value) in steps {
            let status = json::get_str(value, &["status"]);
            if matches!(status, Some("running" | "waiting")) {
                progress.step = Some(name.clone());
            }
            if last_open.is_none() && !matches!(status, Some("done" | "pending")) {
                last_open = Some(name.clone());
            }
            if status == Some("failed") {
                let error = json::record(state.get("errors")).and_then(|errors| json::get_str(errors.get(name)?, &["error"]));
                progress.failed.push(MykgFailedStep { step: name.clone(), error: error.unwrap_or("failed").to_owned() });
            }
        }
        progress.step = progress.step.or(last_open);
    }
    if progress.step.as_deref() == Some("pass2") {
        let batches = read_record(&path::join(&[intermediate_dir, "pass2_progress.json"])).await.unwrap_or_default();
        let count = |key: &str| batches.get(key).and_then(Value::as_f64);
        progress.pass2 = count("total_batches").map(|total| MykgPass2Progress {
            done: (count("completed").unwrap_or(0.0) + count("failed").unwrap_or(0.0)) as i64,
            total: total as i64,
        });
    }
    progress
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
    if !schema_grown_since(&paths.intermediate, since).await {
        return GrowSchemaResume::Grow;
    }
    let done = GrowSchemaResume::Update { backfill: vec![] };
    let attempt = last_attempt_log(&paths.root).await.unwrap_or_default();
    let Some((_, lines)) = attempt.split_first().filter(|(command, _)| command.contains("--append-with-grow-schema")) else { return done };
    let Some(picked) = lines.iter().rposition(|line| line.contains("grow_schema back-fill: re-extracting")) else {
        let nothing = re!(r"grow_schema: (?:schema unchanged|no old chunks selected|back-fill targets not in manifest)");
        return if lines.iter().any(|line| nothing.test(line)) { done } else { GrowSchemaResume::Grow };
    };
    if lines[picked + 1..].iter().any(|line| line.contains("Pass 2 batched —") || line.contains("DONE pass2")) {
        return done;
    }
    let backfill: IndexSet<String> = re!(r"'([^'/\\]+)\.md': \[", "g").match_all(&lines[picked]).map(|entry| entry.str(1).to_owned()).collect();
    GrowSchemaResume::Update { backfill: backfill.into_iter().collect() }
}

/// `schema_flatten` completed at or after `since` (`pipeline_state.json`).
async fn schema_grown_since(intermediate_dir: &str, since: &str) -> bool {
    let state = read_json(&path::join(&[intermediate_dir, "pipeline_state.json"])).await.unwrap_or_default();
    let step = |key: &str| json::get_str(&state, &["steps", "schema_flatten", key]);
    let (Some("done"), Some(completed_at)) = (step("status"), step("completed_at")) else { return false };
    let (completed, start) = (date::parse(completed_at), date::parse(since));
    completed.is_finite() && start.is_finite() && completed >= start
}

const ATTEMPT_LINE: &str = "mykg.cli — Command:";

/// The last myKG process's log lines on the session, its `Command:` line first (older rotated files are read only while the newer ones hold no such
/// line); `None` when there is none.
async fn last_attempt_log(session_root: &str) -> Option<Vec<String>> {
    let mut lines: Vec<String> = vec![];
    for backup in 0..=MYKG_LOG_BACKUPS {
        let name = if backup == 0 { MYKG_LOG_FILE.to_owned() } else { format!("{MYKG_LOG_FILE}.{backup}") };
        let text = fs::read_file_to_string(&path::join(&[session_root, &name])).await.ok()?;
        lines.splice(0..0, text.split('\n').map(str::to_owned));
        if let Some(command) = lines.iter().rposition(|line| line.contains(ATTEMPT_LINE)) {
            return Some(lines.split_off(command));
        }
    }
    None
}

/// Entry ids whose extraction myKG gave up on (`intermediate/failed_chunks.json`, keyed by input file).
pub async fn read_failed_entry_ids(intermediate_dir: &str) -> Vec<String> {
    let Some(Value::Array(chunks)) = read_json(&path::join(&[intermediate_dir, "failed_chunks.json"])).await else { return vec![] };
    let files = chunks.iter().filter_map(|chunk| json::get_str(chunk, &["filename"]));
    let ids: IndexSet<&str> = files.filter_map(|file| file.rsplit('/').next()?.strip_suffix(".md")).collect();
    ids.into_iter().map(str::to_owned).collect()
}

#[cfg(test)]
#[path = "mykg_files_test.rs"]
mod mykg_files_test;
