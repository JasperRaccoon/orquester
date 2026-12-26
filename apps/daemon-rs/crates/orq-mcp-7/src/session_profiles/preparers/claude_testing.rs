//! Port of apps/daemon/src/session-profiles/preparers/claude.testing.ts
//!
//! Test fixture for Claude's preparer and launch (not a test itself): a profile source on disk (a skill with an extra file, a nested command,
//! a Claude plugin in the profile's cache with its own skill, command and `.mcp.json`, MCP servers with secret values, hooks and
//! instructions) and the [`ResolvedAgentProfile`] `resolve_for_agent` would answer for it, plus a prepare context.
use orq_root_3::session_profiles::resolve::{ResolvedAgentProfile, ResolvedAgentSettings};
use orq_session_profiles_3::session_profiles::preparer::SessionProfilePrepareContext;
use rt::Result;
use std::cell::RefCell;
use std::rc::Rc;

/// The secret values a fixture's MCP servers carry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FixtureSecrets {
    pub env: &'static str,
    pub header: &'static str,
}

pub const FIXTURE_SECRETS: FixtureSecrets = FixtureSecrets { env: "sekret-env-value-1", header: "Bearer sekret-header-value-2" };

/// The settings a fixture has when the test overrides none (TS's `settings = {}`): `ResolvedAgentSettings { …, ..FIXTURE_SETTINGS }`.
pub const FIXTURE_SETTINGS: ResolvedAgentSettings =
    ResolvedAgentSettings { hide_builtin_skills: true, claude_workflow_tool: true, claude_builtin_tools: None };

/// What [`make_claude_profile_fixture`] makes.
#[derive(Clone)]
pub struct ClaudeProfileFixture {
    pub root: String,
    /// A test may change it before it asks for a context.
    pub resolved: ResolvedAgentProfile,
    pub plugin_cache_dir: String,
    /// What the context's logger was warned of, in order.
    pub warnings: Rc<RefCell<Vec<String>>>,
}

impl ClaudeProfileFixture {
    /// A prepare context for `resolved` as it is now: the shared account key, homes under `<root>/home`, a logger that fills `warnings`.
    pub fn context(&self, staging_dir: &str, prepared_dir: &str) -> SessionProfilePrepareContext {
        todo!()
    }
}

/// Writes the fixture's files under `root`.
pub async fn make_claude_profile_fixture(root: &str, settings: ResolvedAgentSettings) -> Result<ClaudeProfileFixture> {
    todo!()
}
