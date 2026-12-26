//! Port of apps/daemon/src/agent-host/adapters/claude/stopped-subagents.ts
//!
//! Claude adapter: the `stoppedByUser` mark a per-task Stop leaves on a subagent (spec
//! `2026-11-14-per-task-stop-and-live-account-switch-design.md` §2).
//!
//! The SDK's `stop_task` control (`ClaudeSession::stop_task`) always stops with source "user", and the CLI then records `stoppedByUser: true`
//! on the task, and on every subagent the stop cascades to, both in its in-memory task registry and in `<CLAUDE_CONFIG_DIR>/projects/<cwd
//! slug>/<session id>/subagents/agent-<id>.meta.json`. While either says so, the main agent's `SendMessage` to that agent is refused ("was
//! stopped and won't be resumed"), and no Orquester surface stops a subagent "for good". So before every CLI start that resumes a session (the
//! process is down then, so the CLI cannot race the edit) that one key is removed from each meta file of the session; the in-memory copy dies
//! with the process (the host restarts the CLI at the next idle send after such a stop, `wants_session_restart`).
//!
//! Only the `stoppedByUser` key goes: every other field and the key order are kept, and the file is rewritten atomically (a temp file renamed
//! over it) with its mode. A file that cannot be read, is not a regular file, or does not hold a JSON object is left untouched and reported. A
//! session with no transcript, or no `subagents` directory, has nothing to clear.
use orq_adapter_claude_4::agent_host::adapters::claude::goal_transcript::{LocateClaudeTranscriptInput, locate_claude_transcript};
use rt::fs::{self, RmOptions};
use rt::{Error, Result, json, path, str16};
use serde_json::Value;

const STOPPED_BY_USER_KEY: &str = "stoppedByUser";
/// The key as it appears in the file: a file without these bytes is never parsed.
const STOPPED_BY_USER_NEEDLE: &str = "\"stoppedByUser\"";
/// A meta file is a few hundred bytes; anything far larger is not one.
const MAX_META_FILE_BYTES: i64 = 256 * 1024;

/// What could not be checked or rewritten, left as it was.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubagentMarkerProblem {
    pub path: String,
    pub reason: String,
}

/// What [`clear_subagent_stop_markers`] did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SubagentMarkerClear {
    /// The meta files the mark was removed from (file names).
    pub cleared: Vec<String>,
    pub problems: Vec<SubagentMarkerProblem>,
}

/// Remove `stoppedByUser` from every subagent meta file of `input.session_id`. Never fails.
pub async fn clear_subagent_stop_markers(input: &LocateClaudeTranscriptInput) -> SubagentMarkerClear {
    let mut result = SubagentMarkerClear::default();
    let Some(transcript) = locate_claude_transcript(input).await else { return result };
    let dir = path::join(&[&path::dirname(&transcript), &path::basename_ext(&transcript, ".jsonl"), "subagents"]);
    let mut names = match fs::readdir(&dir).await {
        Ok(names) => names,
        Err(error) => {
            if !matches!(error.code(), Some("ENOENT" | "ENOTDIR")) {
                result.problems.push(SubagentMarkerProblem { path: dir, reason: error.message().to_owned() });
            }
            return result;
        }
    };
    // A subagent's meta file, directly in `subagents/` (a workflow's agents sit deeper).
    names.retain(|name| rt::re!(r"^agent-[\w-]+\.meta\.json$").test(name));
    names.sort_by(|a, b| str16::compare(a, b));
    for name in names {
        let path = path::join(&[&dir, &name]);
        match clear_one(&path).await {
            Ok(true) => result.cleared.push(name),
            Ok(false) => {}
            Err(error) => result.problems.push(SubagentMarkerProblem { path, reason: error.message().to_owned() }),
        }
    }
    result
}

/// True when the mark was removed; fails (leaving the file as it was) when it cannot be.
async fn clear_one(path: &str) -> Result<bool> {
    let stat = fs::lstat(path).await?;
    if !stat.is_file() {
        return Err(Error::new("not a regular file"));
    }
    if stat.size > MAX_META_FILE_BYTES {
        return Err(Error::new(format!("larger than {MAX_META_FILE_BYTES} bytes")));
    }
    let text = fs::read_file_to_string(path).await?;
    if !text.contains(STOPPED_BY_USER_NEEDLE) {
        return Ok(false);
    }
    let doc = json::parse(&text).map_err(|error| Error::new(format!("not valid JSON ({})", error.message())))?;
    let Value::Object(mut doc) = doc else { return Err(Error::new("not a JSON object")) };
    if json::delete(&mut doc, STOPPED_BY_USER_KEY).is_none() {
        return Ok(false);
    }
    let mode = stat.mode & 0o7777;
    let name = format!(".{}.{}.{}.tmp", path::basename(path), rt::process::pid(), rt::crypto::random_uuid());
    let tmp = path::join(&[&path::dirname(path), &name]);
    if let Err(error) = replace_file(path, &tmp, &json::stringify(&doc), mode).await {
        let _ = fs::rm(&tmp, RmOptions::FORCE).await;
        return Err(error);
    }
    Ok(true)
}

/// Write `text` to `tmp` and rename it over `path`.
async fn replace_file(path: &str, tmp: &str, text: &str, mode: i64) -> Result<()> {
    let handle = fs::open_with_mode(tmp, "wx", mode).await?;
    let written = async {
        handle.write_file(text).await?;
        handle.sync().await
    }
    .await;
    // A failed close wins over a failed write, as in a `finally`.
    handle.close().await?;
    written?;
    // `open`'s mode passes through the umask; the file keeps exactly the one it had.
    fs::chmod(tmp, mode).await?;
    fs::rename(tmp, path).await
}

#[cfg(test)]
#[path = "stopped_subagents_test.rs"]
mod stopped_subagents_test;
