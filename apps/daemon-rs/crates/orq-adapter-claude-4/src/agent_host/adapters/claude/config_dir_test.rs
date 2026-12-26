//! Port of apps/daemon/src/agent-host/adapters/claude/config-dir.test.ts
//!
//! The one answer to "where does this Claude CLI child keep its config and transcripts": the probe's cache key, the per-cwd skills overlay and
//! the goal transcript reader all ask it (goals §6.1.4).
use super::claude_config_dir;
use rt::{Env, os, path};

fn env(pairs: &[(&str, &str)]) -> Env {
    pairs.iter().map(|(key, value)| ((*key).to_owned(), (*value).to_owned())).collect()
}

/// is the child env's CLAUDE_CONFIG_DIR — a managed account's home
#[rt::test]
async fn is_the_child_envs_claude_config_dir() {
    assert_eq!(claude_config_dir(&env(&[("CLAUDE_CONFIG_DIR", "/homes/acc-1/home"), ("HOME", "/elsewhere")])), "/homes/acc-1/home");
}

/// falls back to the host user's ~/.claude, never to a HOME the env names
#[rt::test]
async fn falls_back_to_the_host_users_dot_claude() {
    // `HOME` is the daemon user's own in every child env (`support/env.rs`), so the host's `homedir()` is the same directory, and it is what
    // the probe has always keyed its cache on.
    let expected = path::join(&[&os::homedir(), ".claude"]);
    assert_eq!(claude_config_dir(&env(&[("HOME", "/somewhere/else")])), expected);
    assert_eq!(claude_config_dir(&env(&[])), expected);
}
