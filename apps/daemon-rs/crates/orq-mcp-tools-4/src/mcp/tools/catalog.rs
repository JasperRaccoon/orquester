//! Port of apps/daemon/src/mcp/tools/catalog.ts
//!
//! Catalog family module `catalog` (Discovery: list_projects, list_agents, list_conversations) (unified MCP design
//! 2026-10-15 §4 rows 1–3, §4.1, §5.5).
use orq_api_5::api_pkg::{AccountSummary, WorkspaceGitAccount, WorkspaceSummary};
use orq_contracts_1::mcp::daemon_api_contract::DaemonApi;
use orq_mcp_3::mcp::agents::{AgentView, ListedAgentView};
use orq_mcp_catalog_1::mcp::catalog::contract::AnyOrquesterTool;
use rt::Result;
use serde_json::{Map, Value};
use std::rc::Rc;

/// The workspace's git identity as a list may show it (§5.5): label, login, provider, never a key, key path or token. The daemon row's
/// own `git_account` wins when it carries one; else `git_account_id` is joined with `/api/accounts`. `None`: no binding, or an
/// account that no longer exists.
pub fn workspace_git_account(ws: &WorkspaceSummary, accounts: &[AccountSummary]) -> Option<WorkspaceGitAccount> {
    todo!()
}

/// [`agent_catalog`]'s arguments: what the listing is narrowed to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentCatalogArgs {
    pub agent: Option<String>,
    pub model: Option<String>,
    pub query: Option<String>,
    pub include_legacy_models: bool,
}

/// How a caller sees one agent: the object listed for it (its `models` shaped as [`AgentView`]'s, so that the listing still fits).
pub type AgentViewFn<'a> = &'a dyn Fn(&AgentView) -> Map<String, Value>;

/// list_agents' listing (also the legacy session tools' `agent_catalog`): every agent, one agent, or one agent's model with its full
/// options, the models narrowed by `query`, within `budget` bytes of `{agents}` JSON (`fit_agent_views`), each agent shaped by `view`
/// (the chat caller's; `None`: as it is). A `model` without an `agent` is the caller's to refuse first.
pub async fn agent_catalog(
    api: &dyn DaemonApi,
    args: &AgentCatalogArgs,
    budget: i64,
    view: Option<AgentViewFn<'_>>,
) -> Result<Vec<ListedAgentView>> {
    todo!()
}

fn list_projects() -> AnyOrquesterTool {
    todo!()
}

fn list_agents_tool() -> AnyOrquesterTool {
    todo!()
}

fn list_conversations() -> AnyOrquesterTool {
    todo!()
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([list_projects(), list_agents_tool(), list_conversations()]);
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn catalog_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}
