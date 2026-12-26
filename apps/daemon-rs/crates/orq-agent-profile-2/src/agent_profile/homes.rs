//! Port of apps/daemon/src/agent-profile/homes.ts
//!
//! The daemon user's own agent homes (agent profile spec §3: global only), resolved exactly as each CLI resolves them when the daemon user
//! runs it without a managed account: the same rules `AgentHooks::config_target` and `AgentAccountsService::system_claude_dir` & co. apply.
//! An empty variable counts as unset, as it does there (`env.X || default`).
//!
//! Paths are returned as resolved, not realpath'd: adapters resolve the realpath of the file they are about to write, at write time (§4.5).
use orq_agent_profile_infra_1::agent_profile::adapters::types::AgentHomes;
use rt::{Env, os, path};

/// The homes under `home` (`None`: `os::homedir()`) with `env`'s overrides. TS's default `env` is `process.env`: pass `&rt::process::env()`.
pub fn resolve_agent_homes(env: &Env, home: Option<&str>) -> AgentHomes {
    let home = home.map_or_else(os::homedir, str::to_owned);
    let var = |name: &str| env.get(name).filter(|value| !value.is_empty()).cloned();
    let under_home = |name: &str| path::join(&[&home, name]);
    let claude_config_dir = var("CLAUDE_CONFIG_DIR");
    AgentHomes {
        // Claude keeps `.claude.json` at HOME level unless CLAUDE_CONFIG_DIR moves it into that dir.
        claude_json: path::join(&[claude_config_dir.as_deref().unwrap_or(&home), ".claude.json"]),
        claude_dir: claude_config_dir.unwrap_or_else(|| under_home(".claude")),
        codex_home: var("CODEX_HOME").unwrap_or_else(|| under_home(".codex")),
        grok_home: var("GROK_HOME").unwrap_or_else(|| under_home(".grok")),
        // OpenCode's global dir is `$XDG_CONFIG_HOME/opencode`. `OPENCODE_CONFIG_DIR` is an ADDITIONAL dir OpenCode loads on top of it,
        // never a replacement, so it is not the global config this editor owns.
        opencode_dir: path::join(&[&var("XDG_CONFIG_HOME").unwrap_or_else(|| under_home(".config")), "opencode"]),
        agents_skills_dir: path::join(&[&home, ".agents", "skills"]),
        home,
    }
}

#[cfg(test)]
#[path = "homes_test.rs"]
mod homes_test;
