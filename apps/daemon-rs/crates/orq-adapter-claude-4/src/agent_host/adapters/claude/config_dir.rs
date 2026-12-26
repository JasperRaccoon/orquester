//! Port of apps/daemon/src/agent-host/adapters/claude/config-dir.ts
//!
//! Claude adapter: where a CLI child keeps its config, sessions and transcripts (spec §4.5 Claude).
//!
//! One answer for every reader: the probe's cache key and the per-cwd skills overlay (`index.rs`), and the goal transcript reader
//! (`goal_transcript.rs`, goals §6.1.4). Two spellings of it drifted once (one fell back to the env's `HOME`, the other to the host's), and
//! a reader that disagrees with the CLI about this directory reads nothing at all.
use rt::{Env, os, path};

/// The child env's `CLAUDE_CONFIG_DIR` (a managed account's home is bound through it, `support/env.rs`), else the host user's `~/.claude`:
/// the child's `HOME` is always the daemon user's own, so that is the same directory the CLI falls back to.
pub fn claude_config_dir(env: &Env) -> String {
    env.get("CLAUDE_CONFIG_DIR").cloned().unwrap_or_else(|| path::join(&[&os::homedir(), ".claude"]))
}

/// The account's `.claude.json` (user/local MCP servers, per-project state): inside `CLAUDE_CONFIG_DIR` when one is bound, else
/// `~/.claude.json` beside the host user's `~/.claude`.
pub fn claude_json_path(env: &Env) -> String {
    match env.get("CLAUDE_CONFIG_DIR") {
        Some(config_dir) => path::join(&[config_dir, ".claude.json"]),
        None => path::join(&[&os::homedir(), ".claude.json"]),
    }
}

#[cfg(test)]
#[path = "config_dir_test.rs"]
mod config_dir_test;
