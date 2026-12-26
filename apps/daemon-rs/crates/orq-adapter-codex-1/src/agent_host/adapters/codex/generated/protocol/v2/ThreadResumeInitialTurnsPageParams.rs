//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadResumeInitialTurnsPageParams.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::{SortDirection, TurnItemsView};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadResumeInitialTurnsPageParams {
    /// Optional turn page size.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub limit: Option<Option<i64>>,
    /// Optional turn pagination direction; defaults to descending.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub sort_direction: Option<Option<SortDirection>>,
    /// How much item detail to include for each returned turn; defaults to summary.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub items_view: Option<Option<TurnItemsView>>,
}
