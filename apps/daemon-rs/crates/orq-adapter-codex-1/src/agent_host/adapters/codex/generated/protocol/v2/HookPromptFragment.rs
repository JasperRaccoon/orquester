//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/HookPromptFragment.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HookPromptFragment {
    pub text: String,
    pub hook_run_id: String,
}
