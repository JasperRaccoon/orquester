//! Port of apps/daemon/src/session-profiles/contributions/codex.ts
//!
//! Agent Profiles, Codex's launch contribution (spec §6.2, §7 "One seam"): what a Codex chat with a profile adds to its account's launch. The
//! prepared version dir IS the chat's `CODEX_HOME` (it links the account's `auth.json` and `sessions/`), so the contribution points
//! `CODEX_HOME` and the thread's `homePath` (its resume identity, spec §7) at it. The account's own unset list (`OPENAI_API_KEY`, …) still
//! applies.
//!
//! Never an unseeded home: the lifecycle's `ensure_ready` (run right before every contribution) already prepares a new version when the
//! current one lost its state DB (the Codex preparer's `unusable_reason`); a home found unseeded here anyway fails the launch rather than
//! starting a Codex that would rescan the whole shared history first.
use crate::session_profiles::launch::ProfileLaunchContribution;
use orq_adapter_codex_3::agent_isolation::{CODEX_STATE_DB_FILE, codex_state_db_present};
use orq_agent_host_support_1::agent_host::host_protocol::HostThreadProfile;
use rt::{Env, Error};

/// Codex's launch contributor (`../launch.rs`); `profile` is all it reads of the launch context.
pub async fn codex_profile_launch_contribution(profile: &HostThreadProfile) -> rt::Result<ProfileLaunchContribution> {
    let home = &profile.prepared_dir;
    if !codex_state_db_present(home).await {
        let message = format!("its prepared Codex home is not seeded ({CODEX_STATE_DB_FILE} is missing); the next start prepares it anew.");
        return Err(Error::new(message));
    }
    let env = Env::from([("CODEX_HOME".to_owned(), home.clone())]);
    Ok(ProfileLaunchContribution { env: Some(env), home_path: Some(home.clone()), ..Default::default() })
}

#[cfg(test)]
#[path = "codex_test.rs"]
mod codex_test;
