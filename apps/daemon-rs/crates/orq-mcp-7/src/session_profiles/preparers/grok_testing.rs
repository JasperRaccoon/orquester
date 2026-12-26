//! Port of apps/daemon/src/session-profiles/preparers/grok.testing.ts
//!
//! Test fixture for Grok's preparer and launch (not a test itself): a fake daemon-user HOME with a Global `~/.grok` (a `config.toml` with
//! runtime settings AND item sections, shared `sessions/` and `trusted_folders.toml`) and `~/.claude/skills` holding a real, a symlinked and
//! a dangling entry; a profile source (instructions, a skill, a nested command, a Grok plugin in the profile's cache, MCP servers with secret
//! values, hooks) and the [`ResolvedAgentProfile`] `resolve_for_agent` would answer for it, plus a prepare context.
use orq_root_3::session_profiles::resolve::{ResolvedAgentProfile, ResolvedAgentSettings};
use orq_session_profiles_3::session_profiles::preparer::SessionProfilePrepareContext;
use rt::Result;
use std::cell::RefCell;
use std::rc::Rc;

pub use super::claude_testing::{FIXTURE_SETTINGS, FixtureSecrets};

pub const GROK_FIXTURE_SECRETS: FixtureSecrets = FixtureSecrets { env: "sekret-grok-env-1", header: "Bearer sekret-grok-header-2" };

pub const GROK_FIXTURE_GLOBAL_CONFIG: &str = r#"[cli]
installer = "npm"
auto_update = true

[ui]
permission_mode = "always-approve"

[marketplace]
official_marketplace_auto_installed = true

[[marketplace.sources]]
name = "xAI Official"
git = "https://github.com/xai-org/plugin-marketplace.git"

[compat.claude]
hooks = false

[plugins]
enabled = ["superpowers"]

[skills]
disabled = ["x"]

[mcp_servers.global-one]
command = "global-mcp"

[future_section]
keep = "me"
"#;

/// What [`make_grok_profile_fixture`] makes.
#[derive(Clone)]
pub struct GrokProfileFixture {
    pub root: String,
    pub home: String,
    /// `<home>/.grok`.
    pub global_home: String,
    pub appdir: String,
    /// A test may change it before it asks for a context.
    pub resolved: ResolvedAgentProfile,
    pub plugin_cache_dir: String,
    /// What the context's logger was warned of, in order.
    pub warnings: Rc<RefCell<Vec<String>>>,
}

impl GrokProfileFixture {
    /// A prepare context for `resolved` as it is now: the shared account key, the fixture's homes, a logger that fills `warnings`.
    pub fn context(&self, staging_dir: &str, prepared_dir: &str) -> SessionProfilePrepareContext {
        todo!()
    }
}

/// Writes the fixture's files under `root`. Every setting a test does not override is [`FIXTURE_SETTINGS`]'s.
pub async fn make_grok_profile_fixture(root: &str, settings: ResolvedAgentSettings) -> Result<GrokProfileFixture> {
    todo!()
}
