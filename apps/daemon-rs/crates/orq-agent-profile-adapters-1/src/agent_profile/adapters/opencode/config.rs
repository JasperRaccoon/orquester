//! Port of apps/daemon/src/agent-profile/adapters/opencode/config.ts
//!
//! OpenCode's global config as OpenCode 1.18 loads it (`Config.getGlobal`): `config.json`, then `opencode.json`, then `opencode.jsonc` from
//! `~/.config/opencode`, each decoded on its own (a `permission` string becomes `{"*": <action>}`) and deep-merged in that order: objects merge
//! key by key, anything else (arrays included) is replaced by the later file.
//!
//! OpenCode itself writes to the first of `opencode.jsonc`, `opencode.json`, `config.json` that exists (else creates `opencode.jsonc`), which is
//! always the LAST file loaded: an edit there wins over the others. This module picks the same file.
use super::jsonc::{BOM, JsonObject, parse_jsonc_object};
use orq_agent_profile_infra_2::agent_profile::infra::read_text_if_exists;
use orq_api_5::api_pkg::ProfileFileError;
use rt::json::{self, Value};
use rt::{Regex, path};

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

/// OpenCode's per-file decode of the parts this adapter reads: a `permission` action string is `{"*": action}`, and an MCP entry's newer
/// `disabled` flag is lowered to `enabled: !disabled`.
fn decode_config_file(value: &JsonObject) -> JsonObject {
    let mut out = value.clone();
    if let Some(permission @ Value::String(_)) = out.get_mut("permission") {
        *permission = Value::Object([("*".to_owned(), permission.take())].into_iter().collect());
    }
    if let Some(Value::Object(mcp)) = out.get_mut("mcp") {
        for entry in mcp.values_mut().filter_map(Value::as_object_mut) {
            if let Some(disabled) = entry.get("disabled").and_then(Value::as_bool) {
                entry.shift_remove("disabled");
                entry.insert("enabled".to_owned(), (!disabled).into());
            }
        }
    }
    out
}

/// remeda's `mergeDeep`, as OpenCode merges its config files: objects key by key, anything else replaced.
fn merge_deep(target: &mut JsonObject, source: &JsonObject) {
    for (key, value) in source {
        match (target.get_mut(key), value) {
            (Some(Value::Object(existing)), Value::Object(value)) => merge_deep(existing, value),
            _ => {
                target.insert(key.clone(), value.clone());
            }
        }
    }
    json::order_keys(target);
}

/// Merges already-parsed file values in load order (each decoded first).
pub fn merge_config_values<'a>(values: impl IntoIterator<Item = &'a JsonObject>) -> JsonObject {
    let mut merged = JsonObject::new();
    for value in values {
        merge_deep(&mut merged, &decode_config_file(value));
    }
    merged
}

/// Reads the config files of `dir` (`~/.config/opencode`) now. Never fails: a file that cannot be read or parsed lands in `file_errors`.
pub async fn read_config_state(dir: &str) -> ConfigState {
    let mut files: Vec<ConfigFile> = Vec::new();
    let mut file_errors = Vec::new();
    let mut boms = Vec::new();
    for &name in CONFIG_FILE_NAMES {
        let path = path::join(&[dir, name.as_str()]);
        let mut text = match read_text_if_exists(&path).await {
            Ok(Some(text)) => text,
            Ok(None) => continue,
            Err(error) => {
                let message = error.message().to_owned();
                file_errors.push(ProfileFileError { path: path.clone(), message: message.clone() });
                files.push(ConfigFile { name, path, text: String::new(), value: None, error: Some(message) });
                continue;
            }
        };
        if let Some(rest) = text.strip_prefix(BOM) {
            // Edited without it; `target_bom` puts it back on write.
            text = rest.to_owned();
            boms.push(name);
        }
        let (value, error) = match parse_jsonc_object(&text) {
            Ok(value) => (Some(value), None),
            Err(message) => {
                file_errors.push(ProfileFileError { path: path.clone(), message: message.clone() });
                (None, Some(message))
            }
        };
        files.push(ConfigFile { name, path, text, value, error });
    }
    let find = |name: ConfigFileName| files.iter().find(|file| file.name == name);
    let target_name = WRITE_PREFERENCE.iter().copied().find(|name| find(*name).is_some()).unwrap_or(ConfigFileName::OpencodeJsonc);
    let target = find(target_name);
    ConfigState {
        target_path: path::join(&[dir, target_name.as_str()]),
        target_name,
        target_text: target.map(|file| file.text.as_str()).filter(|text| !text.is_empty()).unwrap_or(NEW_CONFIG_TEXT).to_owned(),
        target_bom: boms.contains(&target_name),
        target_value: target.map_or_else(|| Some(JsonObject::new()), |file| file.value.clone()),
        merged: merge_config_values(files.iter().filter_map(|file| file.value.as_ref())),
        file_errors,
        broken: files.iter().any(|file| file.value.is_none()),
        files,
    }
}

/// The merged config if the target's text were `target_text` (the other files as they are).
pub fn merged_with_target(state: &ConfigState, target_text: &str) -> rt::Result<JsonObject> {
    let parsed = parse_jsonc_object(target_text).map_err(rt::Error::new)?;
    let others = state.files.iter().filter(|file| file.path != state.target_path).filter_map(|file| file.value.as_ref());
    // The target is always the last file loaded.
    Ok(merge_config_values(others.chain([&parsed])))
}

// Permissions (OpenCode's `Permission.fromConfig` / `evaluate` / `Wildcard.match`)

struct PermissionRule<'a> {
    permission: &'a str,
    pattern: &'a str,
    action: &'a str,
}

/// OpenCode's wildcard: `*` any run, `?` one character, a trailing ` *` also matches nothing.
fn wildcard_match(value: &str, pattern: &str) -> bool {
    let subject = value.replace('\\', "/");
    let mut source = rt::re!(r"[.+^${}()|[\]\\]", "g").replace(&pattern.replace('\\', "/"), r"\$&").replace('*', ".*").replace('?', ".");
    if let Some(head) = source.strip_suffix(" .*") {
        source = format!("{head}( .*)?");
    }
    Regex::new(&format!("^{source}$"), "s").is_ok_and(|pattern| pattern.test(&subject))
}

fn rules_from_config(permission: &JsonObject) -> Vec<PermissionRule<'_>> {
    let mut rules = Vec::new();
    for (key, value) in permission {
        match value {
            Value::String(action) => rules.push(PermissionRule { permission: key, pattern: "*", action }),
            Value::Object(patterns) => rules.extend(
                patterns.iter().filter_map(|(pattern, action)| Some(PermissionRule { permission: key, pattern, action: action.as_str()? })),
            ),
            _ => {}
        }
    }
    rules
}

/// The legacy `tools: {name: bool}` map OpenCode folds in front of `permission`.
fn tools_permission(tools: &JsonObject) -> JsonObject {
    let mut out = JsonObject::new();
    for (name, on) in tools {
        let action = if json::truthy(on) { "allow" } else { "deny" };
        let name = if matches!(name.as_str(), "write" | "edit" | "patch") { "edit" } else { name };
        out.insert(name.to_owned(), action.into());
    }
    out
}

/// The global `permission` rules as OpenCode reads them: the legacy `tools` map folded in front.
pub fn permission_config(merged: &JsonObject) -> JsonObject {
    let config = merged.get("permission").and_then(Value::as_object);
    let mut out = merged.get("tools").and_then(Value::as_object).map(tools_permission).unwrap_or_default();
    if let Some(config) = config {
        merge_deep(&mut out, config);
    }
    out
}

/// The agents whose own `permission` rules (`agent.<name>.permission`, applied after the global ones) decide the skill differently from the
/// global config.
pub fn agents_overriding_skill(merged: &JsonObject, name: &str) -> Vec<String> {
    let Some(agents) = merged.get("agent").and_then(Value::as_object) else { return Vec::new() };
    let global = skill_allowed(merged, name);
    let overrides = |value: &Value| match value.as_object().and_then(|agent| agent.get("permission")) {
        Some(Value::Object(own)) => (evaluate_permission(merged, "skill", name, own) != "deny") != global,
        Some(Value::String(action)) => {
            let own = [("*".to_owned(), action.as_str().into())].into_iter().collect();
            (evaluate_permission(merged, "skill", name, &own) != "deny") != global
        }
        _ => false,
    };
    agents.iter().filter(|(_, value)| overrides(value)).map(|(agent, _)| agent.clone()).collect()
}

/// What the global config decides for `permission` on `pattern`, the build agent's view: OpenCode's defaults (`"*": "allow"`) then the config's
/// rules, the last matching rule winning. `extra` (an agent's own rules) goes after them; empty, agent-specific overrides are not included.
fn evaluate_permission(merged: &JsonObject, permission: &str, pattern: &str, extra: &JsonObject) -> String {
    let config = permission_config(merged);
    let mut rules = vec![PermissionRule { permission: "*", pattern: "*", action: "allow" }];
    rules.extend(rules_from_config(&config));
    rules.extend(rules_from_config(extra));
    let decided = rules.iter().rev().find(|rule| wildcard_match(permission, rule.permission) && wildcard_match(pattern, rule.pattern));
    decided.map_or("ask", |rule| rule.action).to_owned()
}

/// Whether OpenCode offers the skill `name` (anything but `deny`).
pub fn skill_allowed(merged: &JsonObject, name: &str) -> bool {
    evaluate_permission(merged, "skill", name, &JsonObject::new()) != "deny"
}
