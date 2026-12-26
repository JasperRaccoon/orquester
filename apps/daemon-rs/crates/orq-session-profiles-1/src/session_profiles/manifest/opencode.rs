//! Port of apps/daemon/src/session-profiles/manifest/opencode.ts
//!
//! Agent Profiles, the OpenCode section of a prepared directory's `manifest.json` (`manifest.rs`): what OpenCode's launch contribution
//! (`preparers/opencode.rs`, `opencode_launch_contribution`) needs to start a profile chat's keyed `opencode serve` from the prepared
//! directory.
//!
//! Paths are RELATIVE to the prepared (version) directory, plain `a/b` segments only, except `real_config_home` (absolute: the daemon user's
//! real `~/.config`, as resolved at preparation). Unknown keys are kept so a newer preparer's section still reads.
use super::claude::PREPARED_RELATIVE_PATH;
use rt::json::{Map, Value};
use serde::{Deserialize, Serialize};
use serde_json::json;
use zod::{Schema, z};

/// The pool key of a prepared version: the profile and the version dir's (never reused) name. The launch contribution sets it; the agent
/// host's adapter refuses a profile start without it.
pub fn opencode_profile_pool_key(profile_id: &str, prepared_dir: &str) -> String {
    format!("profile:{profile_id}:{}", rt::path::basename(prepared_dir))
}

fn absolute_path() -> Schema {
    z::string().min(1).refine(|value| value.str().starts_with('/'), "must be an absolute path")
}

fn names() -> Schema {
    z::array(z::string()).default(json!([]))
}

zod::schema! {
    /// Reads an [`OpenCodePreparedSection`].
    pub static OPENCODE_PREPARED_SECTION_SCHEMA = z::object([
        ("configDir", PREPARED_RELATIVE_PATH.clone()),
        ("xdgConfigHome", PREPARED_RELATIVE_PATH.clone()),
        ("realConfigHome", absolute_path()),
        ("skills", names()),
        ("commands", names()),
        ("mcpServerNames", names()),
        (
            "plugins",
            z::array(z::object([("itemId", z::string().min(1)), ("name", z::string()), ("files", z::array(z::string()))]).passthrough())
                .default(json!([])),
        ),
        ("hiddenSkills", names()),
        ("userHome", absolute_path().optional()),
        (
            "testHome",
            z::object([("dir", PREPARED_RELATIVE_PATH.clone()), ("verified", z::boolean()), ("reason", z::string().optional())])
                .passthrough()
                .optional(),
        ),
    ])
    .passthrough();
}

/// One of the profile's OpenCode plugins and the files copied into `plugin/` (`["notify.js"]`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenCodePreparedPlugin {
    pub item_id: String,
    pub name: String,
    pub files: Vec<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `OPENCODE_TEST_HOME`: an empty dir, and whether the CLI was probed to honour it (else `reason`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenCodePreparedTestHome {
    pub dir: String,
    pub verified: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `z.infer<typeof opencodePreparedSectionSchema>`. Read one with `OPENCODE_PREPARED_SECTION_SCHEMA.parse_as(value)`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenCodePreparedSection {
    /// `OPENCODE_CONFIG_DIR`: `opencode.json` (SECRETS, 0600), `AGENTS.md`, `skills/`, `commands/`, `plugin/`. OpenCode writes its own
    /// `package.json`, `node_modules` and `.gitignore` in here.
    pub config_dir: String,
    /// `XDG_CONFIG_HOME`: the shadow of the real `~/.config` without `opencode`.
    pub xdg_config_home: String,
    pub real_config_home: String,
    pub skills: Vec<String>,
    pub commands: Vec<String>,
    /// Names only (no values).
    pub mcp_server_names: Vec<String>,
    pub plugins: Vec<OpenCodePreparedPlugin>,
    /// Denied by `permission.skill`.
    pub hidden_skills: Vec<String>,
    /// The daemon user's HOME at preparation: the launch re-checks its `.opencode` (absent in older sections).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_home: Option<String>,
    /// Absent in older sections.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub test_home: Option<OpenCodePreparedTestHome>,
    /// Keys this build does not know.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}
