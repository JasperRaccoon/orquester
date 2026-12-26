//! Port of apps/daemon/src/session-profiles/preparers/claude.ts
//!
//! Agent Profiles, Claude's preparer (spec §6.1). Claude keeps the account's `CLAUDE_CONFIG_DIR`; a profile chat differs only in its SDK launch
//! options, so the prepared directory holds just the files those options point at (`manifest/claude.rs` has the section):
//!
//! ```text
//! plugin/                 one generated local plugin with the profile's skills and commands, named after the profile
//! plugins/<itemId>/       a COPY of each enabled Claude plugin's cache dir (the profile's cache changes on edit; a published version must not)
//! plugin-data/<itemId>/   ${CLAUDE_PLUGIN_DATA} of that plugin's lifted MCP servers
//! mcp-servers.json        { mcpServers }: the profile's servers + each copied plugin's own (strictMcpConfig drops plugin MCP, so they are
//!                         lifted here as plugin:<plugin>:<server>, ${CLAUDE_PLUGIN_ROOT} resolved against ctx.prepared_dir). SECRETS: 0600.
//! instructions.md         the profile's instructions (appended to the system prompt)
//! ```
//!
//! The section also carries the profile's hooks in Claude's `settings.hooks` format, the `skills` allow-list (generated plugin ids + each copied
//! plugin's skills and commands + `workflow-authoring` while the Workflow tool is on; absent when built-in skills are shown) and
//! `disableWorkflows`. The project's own skills, the account's runtime settings and the `enabledPlugins` overrides depend on the launch (cwd,
//! account) and are added by the adapter (`agent_host/adapters/claude/profile_launch.rs`).
//!
//! Shared by every account (`per_account: false`) and reads no Global file (`inputs`: none).
use crate::session_profiles::manifest::PreparedSections;
use crate::session_profiles::preparer::{SessionProfilePrepareContext, SessionProfilePreparer};
use async_trait::async_trait;
use orq_api_5::api_pkg::SessionProfileAgentId;

/// Bump when the prepared output changes for the same inputs.
const CLAUDE_PREPARER_VERSION: &str = "2";

/// The bundled skill the Workflow tool points at; omitting it makes Claude inline the guide (spec §6.1).
pub const CLAUDE_WORKFLOW_AUTHORING_SKILL: &str = "workflow-authoring";

/// TS `claudePreparer`.
#[derive(Clone, Copy, Debug, Default)]
pub struct ClaudePreparer;

#[async_trait(?Send)]
impl SessionProfilePreparer for ClaudePreparer {
    fn agent(&self) -> SessionProfileAgentId {
        SessionProfileAgentId::Claude
    }
    fn per_account(&self) -> bool {
        false
    }
    fn version(&self) -> String {
        CLAUDE_PREPARER_VERSION.to_owned()
    }
    async fn prepare(&self, ctx: &SessionProfilePrepareContext) -> rt::Result<PreparedSections> {
        todo!()
    }
}
