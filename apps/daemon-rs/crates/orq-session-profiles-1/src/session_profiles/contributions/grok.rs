//! Port of apps/daemon/src/session-profiles/contributions/grok.ts
//!
//! Agent Profiles, Grok's launch contribution (spec §6.3): what a Grok profile chat adds to its account's launch environment.
//!
//! - `GROK_HOME` = the prepared (version) directory, and so the thread's `homePath`, the resume identity's home (spec §7; `sessions/` in it
//!   is shared with Global, so a resume works anywhere).
//! - `GROK_AUTH_PATH` = the ACCOUNT's `auth.json` (the System identity: the Global home's). Grok reads only that file and refreshes it in
//!   place under `<dir>/auth.json.lock`, exactly as a Global chat on the account does; the profile home holds no credential.
//! - The compat switches of `GROK_PROFILE_ENV` (Claude/Cursor rules, agents, MCP servers and hooks off; Cursor skills off; Claude skills ON
//!   so the repo's `.claude/skills` loads).
//!
//! The rest of the recipe (`config.toml`, `--no-leader`, `--plugin-dir`) is the adapter's, at every spawn
//! (`agent_host/adapters/grok/profile_launch.rs`). Pure: no I/O.
use rt::Env;

/// `profile` of a [`GrokLaunchContributionContext`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GrokLaunchContributionProfile {
    pub prepared_dir: String,
}

/// The part of the launch context (`launch.rs` `ProfileLaunchContext`) Grok reads; registered in `profile_launch_contributors`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GrokLaunchContributionContext {
    pub profile: GrokLaunchContributionProfile,
    /// The account's Grok home (System: the Global `~/.grok`); `None` when unknown.
    pub account_home: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GrokLaunchContribution {
    pub env: Env,
    pub home_path: String,
}

/// The environment and home of a Grok profile chat. An error when the account's home is unknown, relative, or inside the prepared profile.
pub fn grok_profile_launch_contribution(ctx: &GrokLaunchContributionContext) -> rt::Result<GrokLaunchContribution> {
    todo!()
}
