//! Port of apps/daemon/src/agent-host/adapters/grok/profile-launch.ts
//!
//! Grok adapter: what a profile thread launches with (Agent Profiles spec §6.0, §6.3).
//!
//! A Grok profile chat runs with `GROK_HOME` = its prepared (version) directory and `GROK_AUTH_PATH` = the account's `auth.json`; both arrive
//! in the launch env from the daemon's contribution (`session_profiles/contributions/grok.rs`). [`prepare_grok_profile_spawn`] does the rest
//! before EVERY spawn of `grok agent stdio`:
//! - reads the prepared section (`load_profile_manifest::<GrokPreparedSection>`; a missing or mismatched one FAILS the start, never a Global
//!   launch);
//! - computes `[skills] ignore` afresh (`grok_skill_ignore_list`: Grok follows symlinked entries, so one linked in since the last spawn must be
//!   listed);
//! - runs `grok inspect --json` under the profile home (cwd = the home, so no project layer joins in and the project's own plugins stay as in
//!   Global) and denies every discovered plugin by exact name (`[plugins] disabled`) except the profile's own. An inspect that fails FAILS the
//!   start: a chat never launches with an unknown plugin set. boxes: a box thread's inspect runs in its box (`inspect` =
//!   `box_grok_plugin_names`, `box_launch.rs`), whose Grok loads the box's plugins;
//! - renders `config.toml` from the prepared base (`render_grok_profile_config_toml`) and replaces the home's file atomically (temp + rename;
//!   0600, it carries the profile's MCP secrets). Grok rewrites that file itself, hence at every spawn;
//! - answers the argv the `agent` subcommand gets (`--no-leader`, one `--plugin-dir` per profile plugin and the generated hooks plugin) and the
//!   env the child must carry (`GROK_HOME` = the home, `GROK_PROFILE_ENV`).
//!
//! SHARED HOME, NOT PER-THREAD. Every chat of a profile version uses the one home; the rendered `config.toml` does not depend on the thread, the
//! project or the account, so concurrent spawns write the same content. Renders in this host are serialized per home; the file is swapped by
//! rename, so a starting CLI reads the old or the new file, never a torn one.
use orq_adapter_codex_3::agent_isolation::grok::{GrokDiscoveredPluginNamesOptions, GrokPluginNamesResult};
use orq_agent_host_support_1::agent_host::host_protocol::HostThreadProfile;
use rt::{Env, LocalBoxFuture, Result};
use std::rc::Rc;

/// What a profile spawn adds to the Global launch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GrokProfileSpawn {
    /// Laid over the child's env.
    pub env: Env,
    /// Options of the `agent` subcommand: inserted right after `agent` ([`with_agent_options`]).
    pub agent_args: Vec<String>,
}

/// `grok_discovered_plugin_names`' contract: a failure is an error text, never a panic or an `Err` of another kind.
pub type GrokPluginInspect = Rc<dyn Fn(GrokDiscoveredPluginNamesOptions) -> LocalBoxFuture<'static, GrokPluginNamesResult>>;

/// [`prepare_grok_profile_spawn`]'s input.
#[derive(Clone)]
pub struct GrokProfileSpawnInput {
    pub profile: Option<HostThreadProfile>,
    /// The child's env as `build_env` made it (`HOME`, `GROK_AUTH_PATH` from the launch env).
    pub env: Env,
    /// The resolved `grok` binary (a box thread's: the box's).
    pub command: String,
    /// `grok inspect --json` elsewhere than this machine: a box thread's runs in its box; tests pass a stand-in. Default:
    /// `grok_discovered_plugin_names`.
    pub inspect: Option<GrokPluginInspect>,
}

/// The profile launch for a start, or `None` for a Global thread. Fails with a
/// [`ProfileLaunchError`](orq_adapters_1::agent_host::adapters::profile_manifest::ProfileLaunchError) (the start fails with its message) when
/// the home cannot be launched from.
pub async fn prepare_grok_profile_spawn(input: GrokProfileSpawnInput) -> Result<Option<GrokProfileSpawn>> {
    todo!()
}

/// `args` (a `grok_spawn_args` answer) with `agent_args` right after the `agent` subcommand.
pub fn with_agent_options(args: &[&str], agent_args: &[String]) -> Vec<String> {
    todo!()
}
