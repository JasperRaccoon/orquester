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
use orq_adapter_codex_3::agent_isolation::{GROK_AUTH_PATH_ENV, GROK_PROFILE_ENV};
use rt::path::{is_absolute, join, relative};
use rt::{Env, Error};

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
    let home = &ctx.profile.prepared_dir;
    let Some(account_home) = ctx.account_home.as_deref().filter(|home| !home.is_empty() && is_absolute(home)) else {
        return Err(Error::new("The Grok account's home is not known, so its sign-in cannot be used."));
    };
    let inside = relative(home, account_home);
    if inside.is_empty() || (!inside.starts_with("..") && !is_absolute(&inside)) {
        return Err(Error::new("The Grok account's home cannot be inside the prepared profile."));
    }
    let mut env = Env::from([
        ("GROK_HOME".to_owned(), home.clone()),
        (GROK_AUTH_PATH_ENV.to_owned(), join(&[account_home, "auth.json"])),
    ]);
    env.extend(GROK_PROFILE_ENV.map(|(name, value)| (name.to_owned(), value.to_owned())));
    Ok(GrokLaunchContribution { env, home_path: home.clone() })
}

#[cfg(test)]
#[path = "grok_test.rs"]
mod grok_test;
