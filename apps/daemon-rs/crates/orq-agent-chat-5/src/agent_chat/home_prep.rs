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
use rt::{fs, json};
use serde_json::Map;

/// Only `warn` is used.
pub use rt::console::Logger as HomePrepLogger;

/// Mark `project_dir` trusted in the `.claude.json` that the thread's home owns, and force onboarding complete. True when a write happened;
/// a failure is logged and answers false.
///
/// `claude_config_file` is `<CLAUDE_CONFIG_DIR>/.claude.json` for the thread: a managed account home or the system config file, the same rule
/// `agent_accounts` already follows.
///
/// `project_dir` MUST be a path the caller has confined to `fsRoot`; this function is the writer, not the gatekeeper.
pub async fn mark_claude_project_trusted(claude_config_file: &str, project_dir: &str, logger: Option<&dyn HomePrepLogger>) -> bool {
    // Absent, unreadable or no object: a fresh home. The minimal shape is written; `seed_claude_config` merges onto it next time.
    let read = fs::read_file_to_string(claude_config_file).await.and_then(|raw| json::parse(&raw));
    let config = read.ok().and_then(plain_object).unwrap_or_default();
    let Some(next) = apply_claude_project_trust(config, project_dir) else { return false };
    // Atomic, symlink-following, mode forced to 0600 (see the module comment).
    match write_file_atomic(claude_config_file, &json::stringify(&next), 0o600, false, WriteFileAtomicOptions::default()).await {
        Ok(()) => true,
        Err(error) => {
            if let Some(logger) = logger {
                logger.warn(&format!("could not mark {project_dir} trusted in {claude_config_file} {error:?}"));
            }
            false
        }
    }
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
