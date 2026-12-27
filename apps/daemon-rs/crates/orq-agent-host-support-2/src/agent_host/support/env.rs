//! Port of apps/daemon/src/agent-host/support/env.ts
//!
//! The launch environment for provider children (spec §3.1 "Launch environment for provider children").
//!
//! Built **explicitly, never by copying the process's own**: the daemon's environment holds push and daemon secrets, and a
//! provider child has no business seeing them. Two further rules from the same section:
//! - **Ambient credentials for the same vendor that did not come from the selected account are removed rather than left to
//!   win**, so a thread can never silently bill a different identity: nothing is inherited, and an explicit denylist covers
//!   what a caller passes in through `extra_env`.
//! - **Values are passed verbatim.** Nothing shell-expands an env value, so any path the host injects must already be absolute
//!   (§4.5 Codex: `CODEX_HOME=~/.codex_work` reaches codex as the literal `~/...`).
use super::leftover_processes::AGENT_LAUNCH_ENV_VAR;
use indexmap::IndexMap;
use orq_api_5::api_pkg::PluginId;
use orq_api_agent_chat_13::api_pkg::agent_chat::AgentAdapterId;
use orq_config_3::config_pkg::{append_node_require_option, parse_plugins_config, plugin_state_of, plugins_config_path, ts_rust_preload_path};
use rt::fs::sync as fs;
use rt::{Env, Result, json};

const TS_RUST_PLUGIN_ID: PluginId = PluginId::TsRust;

/// TS `ACCOUNT_HOME_ENV_VAR[adapter]`: the env variable each adapter binds its managed account home through.
pub const fn account_home_env_var(adapter: AgentAdapterId) -> &'static str {
    match adapter {
        // `CLAUDE_CONFIG_DIR` only. `HOME` is **never** overridden for Claude: that also relocates the macOS keychain lookup, and
        // the CLI then reports "Not logged in" (§4.5 Claude).
        AgentAdapterId::Claude => "CLAUDE_CONFIG_DIR",
        AgentAdapterId::Codex => "CODEX_HOME",
        AgentAdapterId::Opencode => "OPENCODE_DATA",
        AgentAdapterId::Grok => "GROK_HOME",
        AgentAdapterId::Antigravity => "GEMINI_HOME",
        // No adapter runs for it, so no child is ever started.
        AgentAdapterId::Unknown(_) => "",
    }
}

/// TS `AMBIENT_CREDENTIAL_ENV_VARS[adapter]`: vendor credentials that must not reach a child unless they came from the selected
/// account. They are dropped from `extra_env` for the adapter that owns them; nothing is ever inherited, so this is a second
/// line of defence against a caller that builds `extra_env` from a wider source.
pub const fn ambient_credential_env_vars(adapter: AgentAdapterId) -> &'static [&'static str] {
    match adapter {
        AgentAdapterId::Claude => &["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "CLAUDE_API_KEY"],
        AgentAdapterId::Codex => &["OPENAI_API_KEY", "OPENAI_API_BASE", "CODEX_API_KEY"],
        AgentAdapterId::Opencode => &["OPENCODE_API_KEY"],
        AgentAdapterId::Grok => &["XAI_API_KEY", "GROK_API_KEY"],
        AgentAdapterId::Antigravity => &[
            "GOOGLE_OAUTH_ACCESS_TOKEN",
            "GOOGLE_API_ACCESS_TOKEN",
            "GOOGLE_CLOUD_ACCESS_TOKEN",
            "GEMINI_HOME",
            "GEMINI_API_KEY",
            "GOOGLE_API_KEY",
            "GOOGLE_APPLICATION_CREDENTIALS",
            "GOOGLE_CLOUD_PROJECT",
            "GOOGLE_CLOUD_LOCATION",
            "GOOGLE_CLOUD_QUOTA_PROJECT",
            "GOOGLE_GENAI_USE_VERTEXAI",
            "GCLOUD_PROJECT",
            "CLOUDSDK_CORE_PROJECT",
            "AGY_ACP_CCPA_PROJECT",
            "AGY_ACP_ENABLE_OAUTH",
            "AGY_ACP_FORCE_FILE_STORAGE",
        ],
        AgentAdapterId::Unknown(_) => &[],
    }
}

/// TS `PROVIDER_DEFAULT_ENV[adapter] ?? {}`: variables an adapter's CLI gets unless the launcher env (the registry entry's env,
/// the per-launcher env file) set them itself; the user's value wins.
pub const fn provider_default_env(adapter: AgentAdapterId) -> &'static [(&'static str, &'static str)] {
    match adapter {
        // Claude Code offers its task tools (TodoWrite, TaskCreate/TaskUpdate/TaskList) only on some models unless this is set;
        // the chat timeline folds them into the turn's task list. The registry entry sets it for terminal launches too.
        AgentAdapterId::Claude => &[("CLAUDE_CODE_ENABLE_TODO_TOOLS", "1")],
        _ => &[],
    }
}

/// What [`build_provider_env`] builds from. No `Debug`: `extra_env` may hold credentials.
#[derive(Clone)]
pub struct BuildProviderEnvInput {
    pub adapter: AgentAdapterId,
    /// `session_path()`: deliberately WIDER than the daemon's own PATH, which under systemd omits the per-user bin dirs
    /// (`~/.local/bin`, `~/.cargo/bin`, …) that terminal sessions get.
    pub session_path: String,
    /// `/tmp` is unavailable under `ProtectSystem=strict`; this is the appdir one.
    pub tmp_dir: String,
    /// The daemon user's HOME. Absolute.
    pub home_dir: String,
    /// The managed account's home dir, bound through [`account_home_env_var`]. Absolute, already expanded. `None` for a
    /// system-identity thread.
    pub account_home_dir: Option<String>,
    /// The registry entry's own env plus the launcher env exactly as `resolve_extra_env` produces it for a terminal launch. An
    /// entry without a value is dropped.
    pub extra_env: IndexMap<String, Option<String>>,
    /// The chat session id. Stamped so a child can name its own tab.
    pub session_id: String,
    /// This launch's marker, stamped as `AGENT_LAUNCH_ENV_VAR`: one random value per provider launch, never the injectable
    /// `uuid()`, which every process the provider starts inherits. It is how Settings → System finds what a provider CLI left
    /// running once no root reaches it, and how an adapter finds what to sweep at a session's end (`provider_leftovers`; Grok its
    /// own way).
    pub launch_id: String,
    /// The plugins' NODE_OPTIONS preload ([`provider_node_preload`]), appended to any NODE_OPTIONS in `extra_env`. `None` while
    /// no plugin needs one.
    pub node_preload_path: Option<String>,
}

/// The TypeScript engine preload (tsrs or tsc-rs) a provider child loads through NODE_OPTIONS, or `None` (plugins spec §3.3).
/// Read from disk at every spawn, as the host has no plugin state of its own: the preload must exist (Node refuses to start on a
/// missing `--require`) and plugins.json must turn the plugin on (`enabled`). Any read or parse failure means no preload.
pub fn provider_node_preload(appdir: &str) -> Option<String> {
    let enabled_preload = || -> Result<Option<String>> {
        let preload = ts_rust_preload_path(appdir);
        if !fs::stat(&preload)?.is_file() {
            return Ok(None);
        }
        let config = parse_plugins_config(&json::parse(&fs::read_file_to_string(&plugins_config_path(appdir))?)?)?;
        Ok((plugin_state_of(&config, TS_RUST_PLUGIN_ID.as_str())?.enabled == Some(true)).then_some(preload))
    };
    enabled_preload().ok().flatten()
}

/// Build the complete environment for one provider child. The result is the whole env: there is nothing to merge it into.
pub fn build_provider_env(input: BuildProviderEnvInput) -> Env {
    let BuildProviderEnvInput { adapter, session_path, tmp_dir, home_dir, account_home_dir, extra_env, session_id, launch_id, node_preload_path } =
        input;

    let mut env = Env::from([
        ("PATH".to_owned(), session_path),
        ("TMPDIR".to_owned(), tmp_dir),
        ("HOME".to_owned(), home_dir),
        ("ORQUESTER_SESSION_ID".to_owned(), session_id),
    ]);

    let antigravity = adapter == AgentAdapterId::Antigravity;
    let denied = |key: &str| {
        let names = ambient_credential_env_vars(adapter);
        if antigravity { names.contains(&key.to_uppercase().as_str()) } else { names.contains(&key) }
    };
    for (key, value) in extra_env {
        let Some(value) = value.filter(|_| !key.is_empty()) else { continue };
        if denied(&key) {
            continue;
        }
        // PATH/TMPDIR/HOME are the host's to decide; a launcher env must not move a child off the session PATH or out of the
        // writable TMPDIR.
        if matches!(key.as_str(), "PATH" | "TMPDIR" | "HOME") {
            continue;
        }
        env.insert(key, value);
    }

    for (key, value) in provider_default_env(adapter) {
        env.entry((*key).to_owned()).or_insert_with(|| (*value).to_owned());
    }

    // Appended, never replacing a NODE_OPTIONS the launcher env set.
    if let Some(preload) = node_preload_path {
        let options = append_node_require_option(env.get("NODE_OPTIONS").map(String::as_str), &preload);
        env.insert("NODE_OPTIONS".to_owned(), options);
    }

    // Last, so nothing in `extra_env` can shadow the account binding or the launch's marker.
    if let Some(home) = account_home_dir.filter(|home| !antigravity && !home.is_empty()) {
        env.insert(account_home_env_var(adapter).to_owned(), home);
    }
    env.insert(AGENT_LAUNCH_ENV_VAR.to_owned(), launch_id);

    env
}

#[cfg(test)]
#[path = "env_test.rs"]
mod env_test;
