//! Port of apps/daemon/src/agent-host/boxes/box-env.ts
//!
//! Agent host: the environment of a CLI launched in a box (spec 2026-10-19 §8.5, §10, §7).
//!
//! Built FROM the host launch env (`build_provider_env` + the daemon's launch env, so the account binding, the launch marker and the
//! launcher's own variables stay exactly what a host launch gets) and then made box-shaped:
//!
//! - host-only variables are dropped: `PATH`, `TMPDIR`, `HOME` and `NODE_OPTIONS` (the host's plugin preload, or any `--require` of a host
//!   file, makes every Node process in the box fail to start);
//! - every remaining value that is an absolute host path is mapped (identity on POSIX boxes, `C:\orq\…` on Windows);
//! - ambient vendor credentials are stripped as on the host, and for a box EVERY vendor's, since the box receives only the brokered token
//!   the adapter adds itself;
//! - the box's own login PATH, with the tooling plugins' `path_prepend` first, their `env`, and their `node_require` files as
//!   `NODE_OPTIONS` (§10), all in the box's path syntax;
//! - Claude Code's auto-updater off: its plugin updates would come back from every box as changes to approve (config sync), and it has no
//!   plugin-only switch, so the box's CLI keeps the version it was installed with.
use indexmap::IndexSet;
use orq_agent_host_orchestration_1::agent_host::boxes::launch_info::{box_path_syntax, map_host_value};
use orq_agent_host_support_1::agent_host::host_protocol::HostThreadBox;
use orq_agent_host_support_2::agent_host::support::env::account_home_env_var;
use orq_api_5::api_pkg::BoxOs;
use orq_api_agent_chat_13::api_pkg::agent_chat::AgentAdapterId;
use rt::{Env, json};

/// Never forwarded into a box: the host's own, or meaningless there.
const HOST_ONLY_VARS: &[&str] = &["PATH", "Path", "TMPDIR", "TEMP", "TMP", "HOME", "USERPROFILE", "NODE_OPTIONS"];

/// Every vendor's ambient credentials. A box gets only the token the adapter asked the broker for, in the variable the adapter sets after
/// this.
pub const BOX_STRIPPED_CREDENTIAL_VARS: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "CLAUDE_API_KEY",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_REFRESH_TOKEN",
    "OPENAI_API_KEY",
    "OPENAI_API_BASE",
    "CODEX_API_KEY",
    "XAI_API_KEY",
    "GROK_API_KEY",
    "OPENCODE_API_KEY",
    "GITHUB_TOKEN",
    "GH_TOKEN",
];

/// [`build_box_provider_env`]'s answer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BoxEnvResult {
    /// Merged over `orq-agent`'s own environment by the exec.
    pub env: Env,
    /// Removed from `orq-agent`'s environment first (so nothing it inherited leaks into the CLI).
    pub unset: Vec<String>,
}

/// What [`build_box_provider_env`] builds from.
#[derive(Clone, Copy, Debug)]
pub struct BuildBoxProviderEnvInput<'a> {
    /// What `AdapterContext::build_env` produced for this launch (host-shaped).
    pub host_env: &'a Env,
    pub adapter: AgentAdapterId,
    pub box_: &'a HostThreadBox,
    /// The box's login PATH (`box_tools.rs`), before the tooling prepend.
    pub box_path: &'a str,
}

/// The box-shaped environment of one CLI launch.
pub fn build_box_provider_env(input: BuildBoxProviderEnvInput<'_>) -> BoxEnvResult {
    let BuildBoxProviderEnvInput { host_env, adapter, box_, box_path } = input;
    let windows = box_.sys.os == BoxOs::Win32;
    let delimiter = box_path_syntax(box_.sys.os).delimiter;
    let stripped = |key: &str| HOST_ONLY_VARS.contains(&key) || BOX_STRIPPED_CREDENTIAL_VARS.contains(&key);
    let kept = host_env.iter().filter(|(key, _)| !stripped(key));
    let mut env: Env = kept.map(|(key, value)| (key.clone(), map_host_value(&box_.paths, value))).collect();
    // The account home is a path by contract; map it even when the generic rule would not.
    let home_var = account_home_env_var(adapter);
    if let Some(account_home) = host_env.get(home_var).filter(|home| home.starts_with('/')) {
        env.insert(home_var.to_owned(), map_host_value(&box_.paths, account_home));
    }
    // Tooling (§10): already in the box's own syntax.
    for (key, value) in box_.tooling.env.iter().filter(|(key, _)| !stripped(key)) {
        env.insert(key.clone(), value.clone());
    }
    // The host's Claude updates the shared plugins; config sync brings them to the box.
    if adapter == AgentAdapterId::Claude {
        env.insert("DISABLE_AUTOUPDATER".to_owned(), "1".to_owned());
    }
    let entries = box_.tooling.path_prepend.iter().map(String::as_str).chain(box_path.split(delimiter));
    let path: IndexSet<&str> = entries.filter(|entry| !entry.is_empty()).collect();
    let path = path.into_iter().collect::<Vec<_>>().join(delimiter);
    env.insert(if windows { "Path" } else { "PATH" }.to_owned(), path);
    if !windows {
        env.insert("HOME".to_owned(), box_.sys.home.clone());
    }
    let mut unset: Vec<String> = BOX_STRIPPED_CREDENTIAL_VARS.iter().map(|name| (*name).to_owned()).collect();
    if box_.tooling.node_require.is_empty() {
        unset.push("NODE_OPTIONS".to_owned());
    } else {
        let requires: Vec<String> = box_.tooling.node_require.iter().map(|file| format!("--require {}", json::quote(file))).collect();
        env.insert("NODE_OPTIONS".to_owned(), requires.join(" "));
    }
    unset.retain(|name| !env.contains_key(name));
    BoxEnvResult { env, unset }
}
