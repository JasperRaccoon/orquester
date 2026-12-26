//! Port of apps/daemon/src/agent-profile/adapters/claude/settings.ts
//!
//! Claude's user `settings.json` (`<claude_dir>/settings.json`): the keys the Claude profile adapter owns a part of, and the hook
//! list inside it.
//!
//! The file is shared by every managed account home through a symlink; infra writes land on the real file. It also carries Orquester's
//! own status hook groups (`agent_hooks` writes them): a group is managed when any of its handlers runs `agent-hook.sh`. Those groups
//! are listed locked and never changed. Every key this module does not touch is written back as parsed, 2-space indented like Claude
//! and `agent_hooks` write it.
//!
//! Keys touched (and only field-wise):
//! - `deniedMcpServers`: `{serverName}` entries (MCP "off");
//! - `skillOverrides.<name>`: `"off"` (skill "off"; "on" deletes the key, or writes back the `name-only` / `user-invocable-only`
//!   value "off" replaced);
//! - `enabledPlugins.<id>`: `true | false` (plugin toggle; "on" writes back a version-constraint list "off" replaced);
//! - `hooks.<Event>[group].hooks[handler]`: user hooks.
use orq_agent_profile_infra_2::agent_profile::infra::ProfileWriteOptions;
use rt::json::{Map, Value};
use serde::{Deserialize, Serialize};

/// The parsed file, unknown keys and key order included.
pub type SettingsDoc = Map<String, Value>;

/// Whether `value` is a plain object: not null, not an array. `rt::json::record` hands the object out.
pub fn is_record(value: &Value) -> bool {
    value.is_object()
}

/// `JSON.parse`, failing with a message that never quotes the file: V8's `SyntaxError` can echo a slice of it, and settings.json and
/// `~/.claude.json` hold secrets (`env`, MCP env and headers), so only the position may reach a `file_errors` entry or an error.
pub fn parse_json_text(text: &str) -> rt::Result<Value> {
    todo!()
}

/// Parses settings text; fails naming the problem (never quoting the file) when it is not a JSON object.
pub fn parse_settings(text: &str) -> rt::Result<SettingsDoc> {
    todo!()
}

/// Re-reads `path`, applies `mutate` to the parsed document and writes it back when it changed. An error from `mutate` is passed on and
/// nothing is written. A file that does not parse is refused with 409 `CONFIG_UNREADABLE`, never overwritten. A missing file starts as
/// `{}` and is created 0600 whatever `options.default_mode` says (settings can hold secrets in `env`).
pub async fn patch_settings<T>(
    path: &str,
    mutate: impl FnOnce(&mut SettingsDoc) -> rt::Result<T>,
    options: &ProfileWriteOptions,
) -> rt::Result<T> {
    todo!()
}

// deniedMcpServers

/// Whether a `{serverName: name}` deny entry exists. Other entry shapes (`serverCommand`, `serverUrl`) are not ours.
pub fn is_mcp_denied(doc: Option<&SettingsDoc>, name: &str) -> bool {
    todo!()
}

/// Adds `{serverName: name}` unless present; every other entry is kept as it is.
pub fn deny_mcp(doc: &mut SettingsDoc, name: &str) {
    todo!()
}

/// Removes only the `{serverName: name}` entries; an emptied array stays (it may have been there before).
pub fn allow_mcp(doc: &mut SettingsDoc, name: &str) {
    todo!()
}

// skillOverrides

/// `on` (default), `name-only`, `user-invocable-only` or `off`: Claude's four values.
pub fn skill_override<'a>(doc: Option<&'a SettingsDoc>, name: &str) -> Option<&'a str> {
    todo!()
}

/// Off writes `"off"`; on deletes the key (not `"on"`), and an emptied map, or, given `restore` (a `name-only` /
/// `user-invocable-only` value the off replaced), writes that back.
pub fn set_skill_override(doc: &mut SettingsDoc, name: &str, enabled: bool, restore: Option<&str>) {
    todo!()
}

// enabledPlugins

/// Claude 2.1.280's own rule: an explicit `enabledPlugins[id]` wins, on when `true` or an array (a version pin list), off otherwise;
/// with no entry the plugin's manifest `defaultEnabled` decides, and it defaults to ON.
pub fn is_plugin_enabled(doc: Option<&SettingsDoc>, id: &str, default_enabled: Option<&Value>) -> bool {
    todo!()
}

/// `value` is `false`, `true`, or a version-constraint list, a `Vec<Value>` (which Claude reads as on).
pub fn set_plugin_enabled(doc: &mut SettingsDoc, id: &str, value: impl Into<Value>) {
    todo!()
}

// Hooks

/// One handler of `hooks.<event>[i].hooks[j]`, where it sits and whether Orquester owns its group.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsHook {
    pub id: String,
    pub event: String,
    /// `None` for no (or an empty) matcher.
    pub matcher: Option<String>,
    pub handler: Map<String, Value>,
    pub managed: bool,
}

/// A stashed hook's fragment (spec §4.4): everything needed to put it back.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookFragment {
    pub event: String,
    /// Written as `null` when there is none.
    pub matcher: Option<String>,
    pub handler: Map<String, Value>,
}

/// The matcher when it is non-empty text.
pub fn normalize_matcher(matcher: Option<&Value>) -> Option<String> {
    matcher.and_then(Value::as_str).filter(|text| !text.is_empty()).map(str::to_owned)
}

/// The id of a hook: the event plus its matcher and whole handler object.
pub fn claude_hook_id(event: &str, matcher: Option<&str>, handler: &Map<String, Value>) -> String {
    todo!()
}

/// Every handler in `doc.hooks`, in file order. Malformed groups and handlers are skipped.
pub fn list_settings_hooks(doc: Option<&SettingsDoc>) -> Vec<SettingsHook> {
    todo!()
}

/// Removes the first handler whose id is `id` from a NON-managed group: an emptied group is dropped, then an emptied event array, then
/// an emptied `hooks` object. Answers whether one was removed.
pub fn remove_settings_hook(doc: &mut SettingsDoc, id: &str) -> bool {
    todo!()
}

/// Puts a handler into the first non-managed group of `event` with the same matcher, else into a new group placed before Orquester's
/// managed group (so the managed group stays last, where `agent_hooks` keeps it).
pub fn insert_settings_hook(doc: &mut SettingsDoc, fragment: &HookFragment) {
    todo!()
}

/// Replaces, in place, the first non-managed handler with id `id` whose group keeps the same event and matcher.
pub fn replace_settings_hook(doc: &mut SettingsDoc, id: &str, handler: Map<String, Value>) -> bool {
    todo!()
}
