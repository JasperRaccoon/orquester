//! Port of apps/daemon/src/session-profiles/preparers/codex.ts
//!
//! Agent Profiles, Codex's preparer (spec §6.0, §6.2): one prepared `CODEX_HOME` per (account, profile), built in the staging dir and published
//! as an immutable version (`../lifecycle.rs`).
//!
//! Layout of the prepared home (the version dir `ctx.prepared_dir`):
//!
//! ```text
//! auth.json      → SYMLINK to the account home's auth.json (System: the system CODEX_HOME's). Never copied; Codex's own token refresh writes
//!                  THROUGH it (verified, §6.2).
//! sessions       → SYMLINK to the account's sessions/ (which links to the shared one): history, usage scans and resume see every profile's
//!                  rollouts. Placed only after the state DB was seeded against an EMPTY real sessions/ (seed_codex_home).
//! config.toml    the Global config.toml minus its item keys (codex_runtime_config, §6.0) plus the recipe: [features] apps = false,
//!                remote_plugin = false (+ plugins = false without a Codex plugin item), [skills.bundled] enabled = false when built-ins are
//!                hidden, the profile's [mcp_servers], [plugins."<name>@<marketplace>"] enabled = true, and [hooks.state] trust for every hook
//!                keyed by THIS home's hooks.json (ctx.prepared_dir, the path Codex opens it from). 0600: MCP secrets.
//! AGENTS.md      the profile's instructions (absent when it has none).
//! skills/<name>/ the profile's skills, and its commands converted to skills (git/pr → git-pr).
//! hooks.json     the profile's Codex hooks, then Orquester's managed status hooks (the same groups account homes get).
//! plugins/cache/<marketplace>/<name>/<version|local>/  each profile Codex plugin, copied whole.
//! state_5.sqlite (…)  Codex's state DB, seeded by one `codex app-server` initialize.
//! .personality_migration, .sandbox_migration  copied from the system home when present (as account homes do), so Codex runs no one-time
//!                config migration in here.
//! ```
//!
//! Seeding runs in the staging dir: the state DB it creates records no path of its home (checked on codex-cli 0.159.0), so the rename to the
//! version dir keeps it valid, and nothing can launch on the home before its first `initialize` returned (it is not published yet). `auth.json`
//! is linked AFTER the seed, so preparation never runs Codex with the account's login.
//!
//! Per thread (not here): the adapter switches off every skill Codex reads from `$HOME/.agents/skills` (`skills.config`, re-sent at every
//! `thread/resume`), see `agent_host/adapters/codex/profile.rs`.
use crate::session_profiles::manifest::PreparedSections;
use crate::session_profiles::preparer::{SessionProfilePrepareContext, SessionProfilePrepareInputsContext, SessionProfilePreparer};
use async_trait::async_trait;
use orq_agent_profile_infra_1::agent_profile::adapters::types::AgentHomes;
use orq_api_5::api_pkg::SessionProfileAgentId;
use rt::path::join;

/// Bump when the prepared home changes for the same inputs.
const CODEX_PREPARER_VERSION: &str = "1";

/// The Global `config.toml` every prepared home carries over from (§6.0); `inputs()` names it.
fn codex_global_config_path(homes: &AgentHomes) -> String {
    join(&[&homes.codex_home, "config.toml"])
}

/// TS `codexPreparer`.
#[derive(Clone, Copy, Debug, Default)]
pub struct CodexPreparer;

#[async_trait(?Send)]
impl SessionProfilePreparer for CodexPreparer {
    fn agent(&self) -> SessionProfileAgentId {
        SessionProfileAgentId::Codex
    }
    fn per_account(&self) -> bool {
        true
    }
    fn version(&self) -> String {
        CODEX_PREPARER_VERSION.to_owned()
    }
    fn inputs(&self, ctx: &SessionProfilePrepareInputsContext) -> Vec<String> {
        vec![codex_global_config_path(&ctx.system_homes)]
    }
    async fn prepare(&self, ctx: &SessionProfilePrepareContext) -> rt::Result<PreparedSections> {
        todo!()
    }
    /// The finished staging dir is a seeded, linked home.
    async fn validate(&self, ctx: &SessionProfilePrepareContext) -> rt::Result<()> {
        todo!()
    }
    /// A home whose state DB is missing.
    async fn unusable_reason(&self, prepared_dir: &str) -> rt::Result<Option<String>> {
        todo!()
    }
}
