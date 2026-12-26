//! Port of apps/daemon/src/workflows/agent/preview.ts
//!
//! Automated workflows, the editor's "Who would run now?" (spec §5.2, `POST /api/workflows/account-preview`).
//!
//! The very selection the agent block makes: `pick_candidate` over the same live readers (the in-memory usage snapshot, the managed accounts
//! and the shared cooldowns) with the same catalogue check (`AgentCatalog::check`, `create.rs`), so the preview and the next run cannot
//! disagree: an agent that is not a chat agent here, or a model its provider does not list, is passed over (`why: "catalog"`) exactly as the
//! run passes over it. Before the daemon's own client is attached, or when the catalogue cannot be read, the preview is the account selection
//! alone (`select_account`), which the run then narrows.
use orq_api_5::api_pkg::AccountSelectionDecision;
use orq_chat_client_1::chat_client::DaemonApi;
use orq_config_3::config_pkg::workflows::AgentChainEntry;
use orq_workflows_1::workflows::contracts::{AccountsReader, Clock, CooldownStore, UsageReader};
use rt::{LocalBoxFuture, Result};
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
    todo!()
}
