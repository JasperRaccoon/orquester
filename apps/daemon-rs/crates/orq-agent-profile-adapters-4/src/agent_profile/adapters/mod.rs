//! Port of apps/daemon/src/agent-profile/adapters/index.ts
//!
//! Builds the agent profile's adapters (spec §4.1): one [`ProfileAdapter`] per agent CLI, each constructed with its own
//! [`ProfileAdapterContext`] and the shared backups ring and stash. An agent with no adapter here reads as "not installed" in the
//! service.
pub mod grok;

use grok::{GrokProfileAdapter, GrokProfileAdapterDeps};
use indexmap::IndexMap;
use orq_agent_profile_adapters_1::agent_profile::adapters::opencode::{OpenCodeProfileAdapter, OpenCodeProfileAdapterDeps};
use orq_agent_profile_adapters_2::agent_profile::adapters::claude::{ClaudeProfileAdapter, ClaudeProfileAdapterDeps};
use orq_agent_profile_adapters_3::agent_profile::adapters::codex::{CodexProfileAdapter, CodexProfileAdapterDeps};
use orq_agent_profile_infra_1::agent_profile::adapters::types::{AgentHomes, ProfileAdapter, ProfileAdapterContext, ProfileLogger};
use orq_agent_profile_infra_2::agent_profile::infra::{ProfileBackups, ProfileBackupsOptions, ProfileStash, ProfileStashOptions};
use orq_api_5::api_pkg::AgentProfileAgentId;
use orq_config_3::config_pkg::{agent_profile_backups_dir, agent_profile_stash_dir};
use rt::LocalBoxFuture;
use rt::date::Date;
use std::rc::Rc;

/// What the daemon hands the factory; everything per agent is derived from it.
#[derive(Clone)]
pub struct AgentProfileAdapterFactoryContext {
    pub homes: AgentHomes,
    /// `<appdir>`.
    pub appdir: String,
    /// The agent CLI's binary as the registry resolves it NOW; `None` when not installed.
    pub bin: Rc<dyn Fn(AgentProfileAgentId) -> Option<String>>,
    /// The managed account homes of an agent's family; `[]` for an agent without managed accounts.
    pub account_homes: Rc<dyn Fn(AgentProfileAgentId) -> LocalBoxFuture<'static, rt::Result<Vec<String>>>>,
    pub logger: Rc<dyn ProfileLogger>,
    pub now: Rc<dyn Fn() -> Date>,
}

/// The one agent's view of the factory context, as its adapter's constructor takes it. Its `bin` is the value at this moment: an adapter
/// that runs its CLI gets [`bin_getter`] too.
fn adapter_context(ctx: &AgentProfileAdapterFactoryContext, agent: AgentProfileAgentId) -> ProfileAdapterContext {
    let account_homes = ctx.account_homes.clone();
    ProfileAdapterContext {
        homes: ctx.homes.clone(),
        appdir: ctx.appdir.clone(),
        bin: (ctx.bin)(agent),
        account_homes: Rc::new(move || account_homes(agent)),
        logger: ctx.logger.clone(),
        now: ctx.now.clone(),
    }
}

/// TS's `get bin()`: a CLI installed or moved from Settings → Agents after boot is picked up by the adapter's next CLI call.
fn bin_getter(ctx: &AgentProfileAdapterFactoryContext, agent: AgentProfileAgentId) -> Option<Rc<dyn Fn() -> Option<String>>> {
    let bin = ctx.bin.clone();
    Some(Rc::new(move || bin(agent)))
}

/// Every adapter the daemon runs, sharing one backups ring and one stash, in the order claude, codex, grok, opencode.
pub fn create_agent_profile_adapters(ctx: &AgentProfileAdapterFactoryContext) -> IndexMap<AgentProfileAgentId, Rc<dyn ProfileAdapter>> {
    use AgentProfileAgentId::{Claude, Codex, Grok, Opencode};
    let backups =
        Rc::new(ProfileBackups::new(ProfileBackupsOptions { dir: agent_profile_backups_dir(&ctx.appdir), now: Some(ctx.now.clone()) }));
    let stash = Rc::new(ProfileStash::new(ProfileStashOptions {
        dir: agent_profile_stash_dir(&ctx.appdir),
        now: Some(ctx.now.clone()),
        logger: Some(ctx.logger.clone()),
    }));
    let claude = ClaudeProfileAdapterDeps { bin: bin_getter(ctx, Claude), ..ClaudeProfileAdapterDeps::new(backups.clone(), stash.clone()) };
    let codex = CodexProfileAdapterDeps { bin: bin_getter(ctx, Codex), ..CodexProfileAdapterDeps::new(backups.clone()) };
    let grok = GrokProfileAdapterDeps { bin: bin_getter(ctx, Grok), ..GrokProfileAdapterDeps::new(backups.clone(), stash.clone()) };
    let mut adapters: IndexMap<AgentProfileAgentId, Rc<dyn ProfileAdapter>> = IndexMap::new();
    adapters.insert(Claude, Rc::new(ClaudeProfileAdapter::new(adapter_context(ctx, Claude), claude)));
    adapters.insert(Codex, CodexProfileAdapter::new(adapter_context(ctx, Codex), codex));
    adapters.insert(Grok, GrokProfileAdapter::new(adapter_context(ctx, Grok), grok));
    adapters.insert(
        Opencode,
        Rc::new(OpenCodeProfileAdapter::new(adapter_context(ctx, Opencode), OpenCodeProfileAdapterDeps { backups, stash })),
    );
    adapters
}
