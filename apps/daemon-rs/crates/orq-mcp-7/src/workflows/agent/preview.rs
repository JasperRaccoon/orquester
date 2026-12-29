//! Port of apps/daemon/src/workflows/agent/preview.ts
//!
//! Automated workflows, the editor's "Who would run now?" (`POST /api/workflows/account-preview`).
//!
//! The very selection the agent block makes: `pick_candidate` over the same live readers (the in-memory usage snapshot, the managed accounts
//! and the shared cooldowns) with the same catalogue check (`AgentCatalog::check`, `create.rs`), so the preview and the next run cannot
//! disagree: an agent that is not a chat agent here, or a model its provider does not list, is passed over (`why: "catalog"`) exactly as the
//! run passes over it. Before the daemon's own client is attached, or when the catalogue cannot be read, the preview is the account selection
//! alone (`select_account`), which the run then narrows.
use super::create::AgentCatalog;
use orq_api_5::api_pkg::AccountSelectionDecision;
use orq_chat_client_1::chat_client::DaemonApi;
use orq_config_3::config_pkg::workflows::{AGENT_CHAIN_ENTRY_SCHEMA, AgentChainEntry};
use orq_workflows_1::workflows::contracts::{AccountsReader, Clock, CooldownStore, UsageReader};
use orq_workflows_agent_1::workflows::agent::failover::{FailoverDeps, empty_memory, pick_candidate};
use orq_workflows_agent_1::workflows::agent::select::{SelectAccountInput, select_account};
use rt::{LocalBoxFuture, Result, json};
use std::cell::RefCell;
use std::rc::Rc;

/// The live readers the preview decides by. Only `clock.now()` is used.
#[derive(Clone)]
pub struct AccountPreviewDeps {
    pub usage: Rc<dyn UsageReader>,
    pub accounts: Rc<dyn AccountsReader>,
    pub cooldowns: Rc<dyn CooldownStore>,
    pub clock: Rc<dyn Clock>,
    /// The daemon's own client, once attached: the catalogue check reads through it.
    pub api: Option<Rc<dyn Fn() -> Option<Rc<dyn DaemonApi>>>>,
}

/// `(chain, project_path)` → who would run now.
pub type AccountPreview = Rc<dyn Fn(Vec<AgentChainEntry>, Option<&str>) -> LocalBoxFuture<'static, Result<AccountSelectionDecision>>>;

/// The preview over `deps`. A chain entry gets the definition schema's defaults first; the project path is not used.
pub fn create_account_preview(deps: AccountPreviewDeps) -> AccountPreview {
    Rc::new(move |chain, _project_path| {
        let deps = deps.clone();
        Box::pin(async move {
            // A preview body did not go through the definition's parse: fill the schema's defaults.
            let parsed: Vec<AgentChainEntry> = chain
                .into_iter()
                .map(|entry| AGENT_CHAIN_ENTRY_SCHEMA.safe_parse_as::<AgentChainEntry>(&json::to_value(&entry)).unwrap_or(entry))
                .collect();
            let Some(api) = deps.api.as_ref().and_then(|api| api()) else {
                return Ok(selection_only(&deps, &parsed));
            };
            let catalog = AgentCatalog::new(api);
            if catalog.list().await.is_err() {
                // No catalogue to check against: the selection alone.
                return Ok(selection_only(&deps, &parsed));
            }
            let AccountPreviewDeps { usage, accounts, cooldowns, clock, .. } = deps;
            let deps = FailoverDeps { usage, accounts, cooldowns, clock };
            let memory = RefCell::new(empty_memory());
            let pick = pick_candidate(&deps, &parsed, &memory, 0, async |candidate| catalog.check(candidate).await).await?;
            Ok(pick.decision().clone())
        })
    })
}

fn selection_only(deps: &AccountPreviewDeps, chain: &[AgentChainEntry]) -> AccountSelectionDecision {
    select_account(SelectAccountInput {
        chain,
        usage: &deps.usage.snapshot(),
        accounts: &deps.accounts.list(),
        cooldowns: &deps.cooldowns.list(),
        now: deps.clock.now(),
        exclude: None,
        unusable: None,
        only_chain_index: None,
    })
}
