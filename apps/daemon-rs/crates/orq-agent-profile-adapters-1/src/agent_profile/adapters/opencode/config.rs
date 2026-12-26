//! Port of apps/daemon/src/agent-profile/adapters/opencode/config.ts
//!
//! OpenCode's global config as OpenCode 1.18 loads it (`Config.getGlobal`): `config.json`, then `opencode.json`, then `opencode.jsonc` from
//! `~/.config/opencode`, each decoded on its own (a `permission` string becomes `{"*": <action>}`) and deep-merged in that order: objects merge
//! key by key, anything else (arrays included) is replaced by the later file.
//!
//! OpenCode itself writes to the first of `opencode.jsonc`, `opencode.json`, `config.json` that exists (else creates `opencode.jsonc`), which is
//! always the LAST file loaded: an edit there wins over the others. This module picks the same file.
use super::jsonc::JsonObject;
use orq_api_5::api_pkg::ProfileFileError;

rt::string_enum! {
    /// One of [`CONFIG_FILE_NAMES`].
    pub enum ConfigFileName { ConfigJson = "config.json", OpencodeJson = "opencode.json", OpencodeJsonc = "opencode.jsonc" }
}

/// The global config files in OpenCode's load order.
pub const CONFIG_FILE_NAMES: &[ConfigFileName] = &[ConfigFileName::ConfigJson, ConfigFileName::OpencodeJson, ConfigFileName::OpencodeJsonc];

/// The file OpenCode writes to: the first of these that exists.
const WRITE_PREFERENCE: &[ConfigFileName] = &[ConfigFileName::OpencodeJsonc, ConfigFileName::OpencodeJson, ConfigFileName::ConfigJson];

/// What OpenCode writes into a config file it creates.
const NEW_CONFIG_TEXT: &str = "{\n  \"$schema\": \"https://opencode.ai/config.json\"\n}";

/// One config file that exists.
#[derive(Clone, Debug, PartialEq)]
pub struct ConfigFile {
    pub name: ConfigFileName,
    pub path: String,
    /// Without its byte-order mark; empty when the file could not be read.
    pub text: String,
    /// `None` when the file does not parse.
    pub value: Option<JsonObject>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ConfigState {
    /// The files that exist, in load order.
    pub files: Vec<ConfigFile>,
    /// The file every edit goes to (it may not exist yet).
    pub target_path: String,
    pub target_name: ConfigFileName,
    /// The target's current text (without a byte-order mark), or the text a new file starts from.
    pub target_text: String,
    /// The target starts with a byte-order mark: a write puts it back in front of `target_text`.
    pub target_bom: bool,
    /// The target's parsed value (`{}` for a new file); `None` when it does not parse.
    pub target_value: Option<JsonObject>,
    /// The config OpenCode ends up with; files that do not parse are left out.
    pub merged: JsonObject,
    pub file_errors: Vec<ProfileFileError>,
    /// Some file did not parse: what OpenCode loads cannot be known (it falls back to defaults).
    pub broken: bool,
}

/// Merges already-parsed file values in load order (each decoded first).
pub fn merge_config_values<'a>(values: impl IntoIterator<Item = &'a JsonObject>) -> JsonObject {
    todo!()
}

/// Reads the config files of `dir` (`~/.config/opencode`) now. Never fails: a file that cannot be read or parsed lands in `file_errors`.
pub async fn read_config_state(dir: &str) -> ConfigState {
    todo!()
}

/// The merged config if the target's text were `target_text` (the other files as they are).
pub fn merged_with_target(state: &ConfigState, target_text: &str) -> rt::Result<JsonObject> {
    todo!()
}

/// The global `permission` rules as OpenCode reads them: the legacy `tools` map folded in front.
pub fn permission_config(merged: &JsonObject) -> JsonObject {
    todo!()
}

/// The agents whose own `permission` rules (`agent.<name>.permission`, applied after the global ones) decide the skill differently from the
/// global config.
pub fn agents_overriding_skill(merged: &JsonObject, name: &str) -> Vec<String> {
    todo!()
}

/// Whether OpenCode offers the skill `name` (anything but `deny`).
pub fn skill_allowed(merged: &JsonObject, name: &str) -> bool {
    todo!()
}
