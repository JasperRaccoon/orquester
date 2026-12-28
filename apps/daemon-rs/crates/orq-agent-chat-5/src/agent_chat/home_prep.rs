//! Port of apps/daemon/src/agent-chat/home-prep.ts
//!
//! Grant Claude project trust for a chat thread, which cannot show a trust dialog. Without it Claude ignores the project's settings, hooks and
//! skills.
//!
//! The caller must confine the project path to `fsRoot` before granting trust. Write atomically through dotfile symlinks, preserve the rest of
//! the config, and force mode 0600 because the file may contain credentials. A concurrent CLI write can still race this read-modify-write.
//!
//! Grok settings belong in the adapter's per-launch overlay; managed homes may symlink the system config. Leave configured MCP servers intact so
//! chat and terminal launches have the same tools.

use orq_root_1::agent_hooks::{WriteFileAtomicOptions, write_file_atomic};
use rt::json::Value;
use rt::{Error, fs, json, str16};
use serde_json::Map;

/// Only `warn` is used.
pub use rt::console::Logger as HomePrepLogger;

/// Mark `project_dir` trusted in the `.claude.json` that the thread's home owns, and force onboarding complete. True when a write happened;
/// a failure is logged and answers false. A config that cannot be read or parsed is left untouched: a fresh one in its place would lose the
/// user's login, MCP servers and other projects.
///
/// `claude_config_file` is `<CLAUDE_CONFIG_DIR>/.claude.json` for the thread: a managed account home or the system config file, the same rule
/// `agent_accounts` already follows.
///
/// `project_dir` MUST be a path the caller has confined to `fsRoot`; this function is the writer, not the gatekeeper.
pub async fn mark_claude_project_trusted(claude_config_file: &str, project_dir: &str, logger: Option<&dyn HomePrepLogger>) -> bool {
    let warn = |line: String| {
        if let Some(logger) = logger {
            logger.warn(&line);
        }
    };
    let failed = |error: Error| warn(format!("could not mark {project_dir} trusted in {claude_config_file} {error:?}"));
    let raw = match fs::read_file_to_string(claude_config_file).await {
        Ok(raw) => raw,
        Err(error) if error.code() == Some("ENOENT") => String::new(),
        // What cannot be read must not be replaced.
        Err(error) => {
            failed(error);
            return false;
        }
    };
    let Some(config) = parse_claude_config(&raw) else {
        // The parser's own error quotes the file, which may hold credentials.
        warn(format!("could not mark {project_dir} trusted: {claude_config_file} is not a JSON object, so it was left as it is"));
        return false;
    };
    let Some(next) = apply_claude_project_trust(config, project_dir) else { return false };
    // Atomic, symlink-following, mode forced to 0600 (see the module comment).
    let written = write_file_atomic(claude_config_file, &json::stringify(&next), 0o600, false, WriteFileAtomicOptions::default()).await;
    written.map_err(failed).is_ok()
}

/// The config a file holds: an empty one for a blank file (a fresh home), `None` for anything that is no JSON object.
fn parse_claude_config(raw: &str) -> Option<Map<String, Value>> {
    if str16::trim(raw).is_empty() {
        return Some(Map::new());
    }
    json::parse(raw).ok().and_then(plain_object)
}

/// Pure half of [`mark_claude_project_trusted`]: the config to write, or `None` when nothing would change (no write churn on every turn).
fn apply_claude_project_trust(mut config: Map<String, Value>, project_dir: &str) -> Option<Map<String, Value>> {
    let mut projects = config.get("projects").cloned().and_then(plain_object).unwrap_or_default();
    let mut project = projects.get(project_dir).cloned().and_then(plain_object).unwrap_or_default();
    let is_true = |value: Option<&Value>| value == Some(&Value::Bool(true));
    let already_trusted = is_true(project.get("hasTrustDialogAccepted"))
        && is_true(project.get("hasCompletedProjectOnboarding"))
        && is_true(config.get("hasCompletedOnboarding"));
    if already_trusted {
        return None;
    }
    project.insert("hasTrustDialogAccepted".into(), true.into());
    project.insert("hasCompletedProjectOnboarding".into(), true.into());
    projects.insert(project_dir.into(), project.into());
    config.insert("projects".into(), projects.into());
    config.insert("hasCompletedOnboarding".into(), true.into());
    Some(config)
}

fn plain_object(value: Value) -> Option<Map<String, Value>> {
    match value {
        Value::Object(object) => Some(object),
        _ => None,
    }
}

#[cfg(test)]
#[path = "home_prep_test.rs"]
mod home_prep_test;
