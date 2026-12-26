//! Port of apps/daemon/src/session-profiles/manifest/claude.ts
//!
//! Agent Profiles, the Claude section of a prepared directory's `manifest.json` (`manifest.rs`): what Claude's adapter in the agent host
//! needs to launch a profile chat from the prepared directory (`preparers/claude.rs` writes it;
//! `agent_host/adapters/claude/profile_launch.rs` reads it).
//!
//! Paths are RELATIVE to the prepared (version) directory, plain `a/b` segments only: the adapter resolves them against
//! `HostThreadProfile.preparedDir` and refuses anything else. Every field is optional or defaulted (by the schema) so an older or emptier
//! section still reads; unknown keys are kept.
use indexmap::IndexMap;
use rt::json::{Map, Value};
use serde::{Deserialize, Serialize};
use serde_json::json;
use zod::{Schema, z};

fn hook_matcher_schema() -> Schema {
    let handler = z::object([("type", z::literal("command")), ("command", z::string()), ("timeout", z::number().optional())]).passthrough();
    z::object([("matcher", z::string().optional()), ("hooks", z::array(handler))]).passthrough()
}

zod::schema! {
    /// A relative path inside the prepared dir: `a/b`, no `..`, no `.`, no leading `/`, no backslash.
    pub static PREPARED_RELATIVE_PATH = z::string().min(1).refine(
        |value| !value.str().contains('\\') && value.str().split('/').all(|part| !matches!(part, "" | "." | "..")),
        "must be a relative path inside the prepared directory",
    );

    /// Reads a [`ClaudePreparedSection`].
    pub static CLAUDE_PREPARED_SECTION_SCHEMA = z::object([
        ("localPlugin", z::object([("path", PREPARED_RELATIVE_PATH.clone()), ("name", z::string().min(1))]).passthrough().optional()),
        (
            "plugins",
            z::array(
                z::object([("itemId", z::string().min(1)), ("name", z::string().min(1)), ("path", PREPARED_RELATIVE_PATH.clone())]).passthrough(),
            )
            .default(json!([])),
        ),
        ("mcpConfig", PREPARED_RELATIVE_PATH.optional()),
        ("mcpServerNames", z::array(z::string()).default(json!([]))),
        ("hooks", z::record_of(z::array(hook_matcher_schema())).default(json!({}))),
        ("instructionsFile", PREPARED_RELATIVE_PATH.optional()),
        ("skills", z::array(z::string()).optional()),
        ("disableWorkflows", z::boolean().default(false)),
        ("disableBuiltinTools", z::boolean().optional()),
    ])
    .passthrough();
}

/// The generated plugin (skills + commands): `{ path: "plugin", name: "dev" }`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudePreparedLocalPlugin {
    pub path: String,
    pub name: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A copy of one of the profile's Claude plugins: `path` is `plugins/<itemId>`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudePreparedPlugin {
    pub item_id: String,
    pub name: String,
    pub path: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

rt::string_enum! {
    /// A hook handler's `type`.
    pub enum ClaudePreparedHookType { Command = "command" }
}

/// `{ type: "command", command, timeout? }`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudePreparedHookHandler {
    pub r#type: ClaudePreparedHookType,
    pub command: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<f64>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// One group of an event's hooks.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudePreparedHookMatcher {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matcher: Option<String>,
    pub hooks: Vec<ClaudePreparedHookHandler>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// One `settings.hooks` value, Claude's own hook format: the groups by event.
pub type ClaudePreparedHooks = IndexMap<String, Vec<ClaudePreparedHookMatcher>>;

/// `z.infer<typeof claudePreparedSectionSchema>`. Read one with `CLAUDE_PREPARED_SECTION_SCHEMA.parse_as(value)`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudePreparedSection {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_plugin: Option<ClaudePreparedLocalPlugin>,
    pub plugins: Vec<ClaudePreparedPlugin>,
    /// `mcp-servers.json`: `{ mcpServers }` (SECRETS, 0600).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp_config: Option<String>,
    /// The names inside `mcp_config` (no values).
    pub mcp_server_names: Vec<String>,
    pub hooks: ClaudePreparedHooks,
    /// `instructions.md`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instructions_file: Option<String>,
    /// The SDK `skills` allow-list; absent = omit the option.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skills: Option<Vec<String>>,
    /// The profile turned the Workflow tool off.
    pub disable_workflows: bool,
    /// No built-in tool at all (managed profiles).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disable_builtin_tools: Option<bool>,
    /// Keys this build does not know.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}
