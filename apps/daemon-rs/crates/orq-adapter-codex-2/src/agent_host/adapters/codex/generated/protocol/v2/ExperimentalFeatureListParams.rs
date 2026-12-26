//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ExperimentalFeatureListParams.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExperimentalFeatureListParams {
    /// Opaque pagination cursor returned by a previous call.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Option<String>>,
    /// Optional page size; defaults to a reasonable server-side value.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub limit: Option<Option<i64>>,
    /// Optional loaded thread id. Pass this when showing feature state for an
    /// existing thread so enablement is computed from that thread's refreshed
    /// config, including project-local config for the thread's cwd.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<Option<String>>,
}
