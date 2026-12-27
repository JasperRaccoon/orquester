//! Port of apps/daemon/src/session-profiles/manifest/codex.ts
//!
//! Agent Profiles, the Codex section of a prepared directory's `manifest.json` (`manifest.rs`): what the Codex preparer
//! (`preparers/codex.rs`) built in the prepared `CODEX_HOME`, and what Codex's adapter in the agent host needs at every thread start or
//! resume.
//!
//! Every field is optional and unknown keys are kept, so an older or newer preparer's section still reads (an older one is stale anyway: the
//! preparer `version` is in the fingerprint).
use rt::json::{Map, Value};
use serde::{Deserialize, Serialize};
use zod::z;

zod::schema! {
    /// Reads a [`CodexPreparedSection`].
    pub static CODEX_PREPARED_SECTION_SCHEMA = z::object([
        ("stateDbFile", z::string().optional()),
        ("hideBuiltinSkills", z::boolean().optional()),
        ("skills", z::array(z::string()).optional()),
        ("mcpServers", z::array(z::string()).optional()),
        ("plugins", z::array(z::string()).optional()),
        ("hooks", z::number().int().nonnegative().optional()),
        ("userSkillRoots", z::array(z::string()).optional()),
    ])
    .passthrough();
}

/// `z.infer<typeof codexPreparedSectionSchema>`. Read one with `CODEX_PREPARED_SECTION_SCHEMA.parse_as(value)`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexPreparedSection {
    /// The state DB file the home was seeded with (`CODEX_STATE_DB_FILE` at preparation).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state_db_file: Option<String>,
    /// `[skills.bundled] enabled = false` is in the home's `config.toml`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hide_builtin_skills: Option<bool>,
    /// The skill directories in `<CODEX_HOME>/skills` (profile skills and commands-as-skills).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skills: Option<Vec<String>>,
    /// The profile's `[mcp_servers.<name>]` names.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp_servers: Option<Vec<String>>,
    /// Enabled plugin ids (`<name>@<marketplace>`), copied into `<CODEX_HOME>/plugins/cache`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugins: Option<Vec<String>>,
    /// How many profile hooks `hooks.json` holds besides Orquester's managed ones.
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub hooks: Option<i64>,
    /// Directories Codex reads user skills from outside `CODEX_HOME` (`$HOME/.agents/skills`, `$HOME/.agents/plugins`): the adapter switches
    /// every skill under them off per thread (`skills.config`, spec §6.2), together with the ones under the child's own `$HOME`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_skill_roots: Option<Vec<String>>,
    /// Keys this build does not know.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}
