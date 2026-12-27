//! Port of apps/daemon/src/session-profiles/manifest/grok.ts
//!
//! Agent Profiles, the Grok section of a prepared directory's `manifest.json` (`manifest.rs`): what Grok's adapter in the agent host needs to
//! launch a profile chat from the prepared directory, which IS the chat's `GROK_HOME` (`preparers/grok.rs` writes it;
//! `agent_host/adapters/grok/profile_launch.rs` reads it).
//!
//! Paths are RELATIVE to the prepared (version) directory, plain `a/b` segments only: the adapter resolves them against
//! `HostThreadProfile.preparedDir` and refuses anything else. Every field is optional or defaulted (by the schema) so an older or emptier
//! section still reads (a launch without `config_base` fails in the adapter); unknown keys are kept.
use super::claude::PREPARED_RELATIVE_PATH;
use rt::json::{Map, Value};
use serde::{Deserialize, Serialize};
use serde_json::json;
use zod::{Schema, z};

fn plugin_ref_schema() -> Schema {
    z::object([("name", z::string().min(1)), ("path", PREPARED_RELATIVE_PATH.clone())]).passthrough()
}

zod::schema! {
    /// Reads a [`GrokPreparedSection`].
    pub static GROK_PREPARED_SECTION_SCHEMA = z::object([
        ("configBase", PREPARED_RELATIVE_PATH.optional()),
        ("hideBundledSkills", z::boolean().default(true)),
        ("plugins", z::array(plugin_ref_schema().extend([("itemId", z::string().min(1))]).passthrough()).default(json!([]))),
        ("hooksPlugin", plugin_ref_schema().optional()),
        ("mcpServerNames", z::array(z::string()).default(json!([]))),
    ])
    .passthrough();
}

/// A plugin directory handed to Grok (`--plugin-dir`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GrokPreparedPluginRef {
    pub name: String,
    pub path: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A copy of one of the profile's Grok plugins.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GrokPreparedPlugin {
    pub name: String,
    pub path: String,
    pub item_id: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `z.infer<typeof grokPreparedSectionSchema>`. Read one with `GROK_PREPARED_SECTION_SCHEMA.parse_as(value)`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GrokPreparedSection {
    /// `profile/config.base.toml`: the carried-over Global runtime config and the profile's `[mcp_servers]` (SECRETS, 0600); the adapter
    /// renders `config.toml` from it at every spawn.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config_base: Option<String>,
    /// Add `<GROK_HOME>/bundled/skills` to `[skills] ignore`.
    pub hide_bundled_skills: bool,
    pub plugins: Vec<GrokPreparedPlugin>,
    /// The profile's hooks as a generated plugin.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hooks_plugin: Option<GrokPreparedPluginRef>,
    /// The names in `config_base` (no values).
    pub mcp_server_names: Vec<String>,
    /// Keys this build does not know.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}
impl Default for GrokPreparedSection {
    /// What the schema reads from `{}`.
    fn default() -> Self {
        Self {
            config_base: None,
            hide_bundled_skills: true,
            plugins: Vec::new(),
            hooks_plugin: None,
            mcp_server_names: Vec::new(),
            extra: Map::new(),
        }
    }
}
