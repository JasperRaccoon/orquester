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
    todo!()
}
