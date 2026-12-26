//! Port of apps/daemon/src/session-profiles/preparers/grok.ts
//!
//! Agent Profiles, Grok's preparer (spec §6.3). A Grok profile chat runs with `GROK_HOME` = the prepared (version) directory and
//! `GROK_AUTH_PATH` = its account's `auth.json` (the launch contribution, `contributions/grok.rs`), so the directory is a complete Grok home
//! holding only the profile's kit (`manifest/grok.rs` has the section):
//!
//! ```text
//! AGENTS.md                      the profile's instructions (Grok's user-level instruction file)
//! skills/<name>/                 the profile's skills
//! commands/<name>.md             the profile's commands (git/pr → commands/git/pr.md)
//! hooks/orquester.json           Orquester's own status hooks, as AgentHooks installs them in a Global home
//! profile/config.base.toml       the Global config.toml's runtime settings (grok_runtime_config, §6.0) + the profile's [mcp_servers].
//!                                SECRETS: 0600. The adapter renders config.toml from it at every spawn with the recipe and the per-spawn
//!                                exclusion lists (agent_host/adapters/grok/profile_launch.rs).
//! profile/plugins/<itemId>/<name>/   a COPY of each enabled Grok plugin (--plugin-dir)
//! profile/hooks-plugin/<name>/   the profile's hooks as a generated plugin (--plugin-dir; Grok has no other per-process hook source that fires)
//! config.toml                    a first render (exclusion lists as of now, no plugin deny list yet) so the home is never without the recipe;
//!                                Grok rewrites it, the adapter regenerates it before every spawn
//! sessions -> <~/.grok>/sessions, trusted_folders.toml -> <~/.grok>/trusted_folders.toml
//!                                shared with Global and every account, so history, resume and folder trust match (linked only when the Global
//!                                one exists)
//! ```
//!
//! No `auth.json` here: the credential stays in the account home (`GROK_AUTH_PATH`). Copied plugins live under `profile/`, not `plugins/`, so
//! Grok's own user-plugin scan never sees them twice.
//!
//! Shared by every account (`per_account: false`: the account only changes `GROK_AUTH_PATH`); reads the Global `config.toml` (`inputs`).
use crate::session_profiles::manifest::PreparedSections;
use crate::session_profiles::preparer::{SessionProfilePrepareContext, SessionProfilePrepareInputsContext, SessionProfilePreparer};
use async_trait::async_trait;
use orq_api_5::api_pkg::SessionProfileAgentId;
use rt::path::join;

/// Bump when the prepared output changes for the same inputs.
const GROK_PREPARER_VERSION: &str = "1";

/// TS `grokPreparer`.
#[derive(Clone, Copy, Debug, Default)]
pub struct GrokPreparer;

#[async_trait(?Send)]
impl SessionProfilePreparer for GrokPreparer {
    fn agent(&self) -> SessionProfileAgentId {
        SessionProfileAgentId::Grok
    }
    fn per_account(&self) -> bool {
        false
    }
    fn version(&self) -> String {
        GROK_PREPARER_VERSION.to_owned()
    }
    fn inputs(&self, ctx: &SessionProfilePrepareInputsContext) -> Vec<String> {
        vec![join(&[&ctx.system_homes.grok_home, "config.toml"])]
    }
    async fn prepare(&self, ctx: &SessionProfilePrepareContext) -> rt::Result<PreparedSections> {
        todo!()
    }
}
