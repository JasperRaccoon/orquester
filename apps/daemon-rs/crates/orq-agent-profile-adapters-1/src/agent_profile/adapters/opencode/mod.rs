//! Port of apps/daemon/src/agent-profile/adapters/opencode/index.ts
//!
//! OpenCode 1.18's global profile (spec §3, §4.6): everything under `~/.config/opencode` plus the skills it inherits from `~/.claude/skills` and
//! `~/.agents/skills`.
//!
//! | Kind | Where | Off |
//! |---|---|---|
//! | instructions | `AGENTS.md` | - |
//! | mcp | `mcp.<name>` in the config | `enabled: false` |
//! | skill | `{skills,skill}/<name>/SKILL.md` (+ inherited) | `permission.skill.<name> = "deny"` |
//! | command | `{commands,command}/**/*.md`, `command.<name>` in the config | stash |
//! | plugin | `plugin[]` in the config, `{plugin,plugins}/*.{js,ts}` | stash |
//!
//! Config edits go through `jsonc.rs` into the file OpenCode itself writes (`config.rs`), comments kept. `plugin/orquester-status.js` is
//! Orquester's own and locked. `opencode serve` caches its config for good, so every mutation notes that servers restart when idle (the service
//! asks the agent host to recycle them, spec §4.8).
pub mod config;
pub mod jsonc;
pub mod mcp;
pub mod scan;
pub mod validate;

use async_trait::async_trait;
use orq_agent_profile_infra_1::agent_profile::adapters::types::{
    AdapterFuture, AdapterMutationResult, AdapterSnapshot, KeepBothRequest, KeepBothTaken, PortableItem, ProfileAdapter, ProfileAdapterContext,
};
use orq_agent_profile_infra_2::agent_profile::infra::{ProfileBackups, ProfileStash, SecretDigester};
use orq_api_5::api_pkg::{AgentProfileAgentId, ProfileConflictPolicy, ProfileInstructionsResponse, ProfileItemDetail, ProfileItemDraft};
use std::rc::Rc;

const AGENT: AgentProfileAgentId = AgentProfileAgentId::Opencode;
const LABEL: &str = "OpenCode";

/// Told after every mutation that changes what OpenCode loads.
const OPENCODE_RECYCLE_NOTE: &str = "OpenCode servers restart when idle to pick this up.";

/// Orquester's own status plugin (`agent-hooks` rewrites it): listed, never touched.
const ORQUESTER_PLUGIN_REL: &str = "plugin/orquester-status.js";

const SKILL_DESCRIPTION_MAX: usize = 1024;

/// What every adapter shares: one backups ring and one stash.
#[derive(Clone)]
pub struct OpenCodeProfileAdapterDeps {
    pub backups: Rc<ProfileBackups>,
    pub stash: Rc<ProfileStash>,
}

/// OpenCode's [`ProfileAdapter`], used as `Rc<dyn ProfileAdapter>`. It keeps nothing between calls: every one re-reads the disk.
pub struct OpenCodeProfileAdapter {
    /// Keyed digests of MCP secret values for revisions (never the values themselves).
    secrets: SecretDigester,
    ctx: ProfileAdapterContext,
    backups: Rc<ProfileBackups>,
    stash: Rc<ProfileStash>,
}
impl OpenCodeProfileAdapter {
    pub fn new(ctx: ProfileAdapterContext, deps: OpenCodeProfileAdapterDeps) -> Self {
        Self { secrets: SecretDigester::new(), ctx, backups: deps.backups, stash: deps.stash }
    }
}
#[async_trait(?Send)]
impl ProfileAdapter for OpenCodeProfileAdapter {
    fn agent(&self) -> AgentProfileAgentId {
        AGENT
    }

    async fn snapshot(&self) -> rt::Result<AdapterSnapshot> {
        todo!()
    }

    async fn read_item(&self, id: &str) -> rt::Result<ProfileItemDetail> {
        todo!()
    }

    async fn create(&self, draft: ProfileItemDraft, on_conflict: ProfileConflictPolicy) -> rt::Result<AdapterMutationResult> {
        todo!()
    }

    async fn update(&self, id: &str, revision: &str, draft: ProfileItemDraft) -> rt::Result<AdapterMutationResult> {
        todo!()
    }

    async fn set_enabled(&self, id: &str, revision: &str, enabled: bool) -> rt::Result<AdapterMutationResult> {
        todo!()
    }

    async fn remove(&self, id: &str, revision: &str) -> rt::Result<AdapterMutationResult> {
        todo!()
    }

    async fn read_instructions(&self) -> rt::Result<ProfileInstructionsResponse> {
        todo!()
    }

    async fn write_instructions(&self, text: &str, revision: &str) -> rt::Result<AdapterMutationResult> {
        todo!()
    }

    fn keep_both_names<'a>(
        &'a self,
        requests: &'a [KeepBothRequest],
        also_taken: Option<&'a KeepBothTaken>,
    ) -> Option<AdapterFuture<'a, Vec<String>>> {
        Some(Box::pin(async move { todo!() }))
    }

    async fn export_item(&self, id: &str) -> rt::Result<PortableItem> {
        todo!()
    }

    async fn import_item(&self, item: PortableItem, on_conflict: ProfileConflictPolicy) -> rt::Result<AdapterMutationResult> {
        todo!()
    }

    fn watch_paths(&self) -> Vec<String> {
        todo!()
    }
}
