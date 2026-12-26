//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ActivePermissionProfile.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ActivePermissionProfile {
    /// Identifier from `default_permissions` or the implicit built-in default,
    /// such as `:workspace` or a user-defined `[permissions.<id>]` profile.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub id: String,
    /// Parent profile identifier from the selected permissions profile's
    /// `extends` setting, when present.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub extends: Option<String>,
}
