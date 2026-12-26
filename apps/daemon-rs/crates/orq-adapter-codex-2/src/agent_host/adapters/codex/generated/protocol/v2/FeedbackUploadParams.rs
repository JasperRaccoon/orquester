//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/FeedbackUploadParams.ts
use serde::{Deserialize, Serialize};
use indexmap::IndexMap;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FeedbackUploadParams {
    pub classification: String,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub reason: Option<Option<String>>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub include_logs: Option<bool>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub extra_log_files: Option<Option<Vec<String>>>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub tags: Option<Option<IndexMap<String, String>>>,
}
