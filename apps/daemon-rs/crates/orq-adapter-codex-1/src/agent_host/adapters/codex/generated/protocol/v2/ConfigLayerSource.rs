//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ConfigLayerSource.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;
use crate::agent_host::adapters::codex::generated::protocol::AbsolutePathBuf;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all_fields = "camelCase")]
pub enum ConfigLayerSource {
    #[serde(rename = "packagedDefaults")]
    PackagedDefaults {
        /// Path to the packaged default configuration file.
        #[serde(default, deserialize_with = "crate::lenient::field")]
        file: AbsolutePathBuf,
    },
    #[serde(rename = "mdm")]
    Mdm {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        domain: String,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        key: String,
    },
    #[serde(rename = "system")]
    System {
        /// This is the path to the system config.toml file, though it is not
        /// guaranteed to exist.
        #[serde(default, deserialize_with = "crate::lenient::field")]
        file: AbsolutePathBuf,
    },
    #[serde(rename = "enterpriseManaged")]
    EnterpriseManaged {
        /// Stable identifier for the delivered layer.
        #[serde(default, deserialize_with = "crate::lenient::field")]
        id: String,
        /// Admin-facing name for the delivered layer. This is surfaced in
        /// diagnostics so users know which cloud layer needs administrator
        /// attention.
        #[serde(default, deserialize_with = "crate::lenient::field")]
        name: String,
    },
    #[serde(rename = "user")]
    User {
        /// This is the path to the user's config.toml file, though it is not
        /// guaranteed to exist.
        #[serde(default, deserialize_with = "crate::lenient::field")]
        file: AbsolutePathBuf,
        /// Name of the selected profile-v2 config layered on top of the base
        /// user config, when this layer represents one.
        #[serde(default, deserialize_with = "crate::lenient::field")]
        profile: Option<String>,
    },
    #[serde(rename = "project")]
    Project {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        dot_codex_folder: AbsolutePathBuf,
    },
    #[serde(rename = "sessionFlags")]
    SessionFlags,
    #[serde(rename = "legacyManagedConfigTomlFromFile")]
    LegacyManagedConfigTomlFromFile {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        file: AbsolutePathBuf,
    },
    #[serde(rename = "legacyManagedConfigTomlFromMdm")]
    LegacyManagedConfigTomlFromMdm,
    /// A `type` this build does not know, or a member that does not read as its own: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for ConfigLayerSource {
    fn default() -> Self {
        Self::Unrecognized(Value::Object(Default::default()))
    }
}
