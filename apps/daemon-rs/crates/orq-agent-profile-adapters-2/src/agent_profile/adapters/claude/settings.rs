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
use orq_agent_profile_infra_1::agent_profile::errors::profile_errors;
use orq_agent_profile_infra_2::agent_profile::infra::{ProfileWriteOptions, hook_item_id, read_text_if_exists, write_profile_file_verified};
use orq_root_1::agent_hooks::is_managed_group;
use rt::json::{self, Map, Value};
use serde::{Deserialize, Serialize};

/// The parsed file, unknown keys and key order included.
pub type SettingsDoc = Map<String, Value>;

/// Whether `value` is a plain object: not null, not an array. `rt::json::record` hands the object out.
pub fn is_record(value: &Value) -> bool {
    value.is_object()
}

/// `key in record`: what every JS object inherits counts too.
pub(super) fn has_key(record: &Map<String, Value>, key: &str) -> bool {
    record.contains_key(key) || is_inherited_key(key)
}
/// A name `Object.prototype` has.
pub(super) fn is_inherited_key(key: &str) -> bool {
    matches!(
        key,
        "constructor"
            | "__defineGetter__"
            | "__defineSetter__"
            | "hasOwnProperty"
            | "__lookupGetter__"
            | "__lookupSetter__"
            | "isPrototypeOf"
            | "propertyIsEnumerable"
            | "toString"
            | "valueOf"
            | "__proto__"
            | "toLocaleString"
    )
}

/// A JSON parser's complaint without the text it quotes; see [`parse_json_text`].
fn safe_json_error(error: &rt::Error) -> String {
    let message = error.message();
    if error.name() != "SyntaxError" {
        return message.to_owned();
    }
    if let Some(at) = rt::re!(r"line (\d+) column (\d+)").exec(message) {
        return format!("not valid JSON (line {}, column {})", at.str(1), at.str(2));
    }
    match rt::re!(r"position (\d+)").exec(message) {
        Some(position) => format!("not valid JSON (at character {})", position.str(1)),
        None => "not valid JSON".to_owned(),
    }
}

/// `JSON.parse`, failing with a message that never quotes the file: V8's `SyntaxError` can echo a slice of it, and settings.json and
/// `~/.claude.json` hold secrets (`env`, MCP env and headers), so only the position may reach a `file_errors` entry or an error.
pub fn parse_json_text(text: &str) -> rt::Result<Value> {
    rt::json::parse(text).map_err(|error| rt::Error::new(safe_json_error(&error)))
}

/// Parses settings text; fails naming the problem (never quoting the file) when it is not a JSON object.
pub fn parse_settings(text: &str) -> rt::Result<SettingsDoc> {
    match parse_json_text(text)? {
        Value::Object(doc) => Ok(doc),
        _ => Err(rt::Error::new("the top level is not a JSON object")),
    }
}

/// Re-reads `path`, applies `mutate` to the parsed document and writes it back when it changed. An error from `mutate` is passed on and
/// nothing is written. A file that does not parse is refused with 409 `CONFIG_UNREADABLE`, never overwritten. A missing file starts as
/// `{}` and is created 0600 whatever `options.default_mode` says (settings can hold secrets in `env`).
pub async fn patch_settings<T>(
    path: &str,
    mutate: impl FnOnce(&mut SettingsDoc) -> rt::Result<T>,
    options: &ProfileWriteOptions,
) -> rt::Result<T> {
    let text = read_text_if_exists(path).await?;
    let parsed = text.as_deref().map_or_else(|| Ok(SettingsDoc::new()), parse_settings);
    let mut doc = parsed.map_err(|error| profile_errors::unreadable(path, error.message()))?;
    let before = json::stringify(&doc);
    let result = mutate(&mut doc)?;
    if json::stringify(&doc) == before {
        return Ok(result);
    }
    let trailing_newline = if text.is_none_or(|text| text.ends_with('\n')) { "\n" } else { "" };
    let options = options.clone().with_default_mode(0o600).verified(|written| parse_settings(written).map(drop));
    write_profile_file_verified(path, format!("{}{trailing_newline}", json::stringify_pretty(&doc, 2)), &options).await?;
    Ok(result)
}

// deniedMcpServers

/// `entry` is `{serverName: name}`.
fn names_server(entry: &Value, name: &str) -> bool {
    json::get_str(entry, &["serverName"]) == Some(name)
}

/// Whether a `{serverName: name}` deny entry exists. Other entry shapes (`serverCommand`, `serverUrl`) are not ours.
pub fn is_mcp_denied(doc: Option<&SettingsDoc>, name: &str) -> bool {
    doc.and_then(|doc| doc.get("deniedMcpServers")).and_then(Value::as_array).is_some_and(|denied| denied.iter().any(|entry| names_server(entry, name)))
}

/// Adds `{serverName: name}` unless present; every other entry is kept as it is.
pub fn deny_mcp(doc: &mut SettingsDoc, name: &str) {
    if is_mcp_denied(Some(doc), name) {
        return;
    }
    let entry = serde_json::json!({ "serverName": name });
    match doc.get_mut("deniedMcpServers") {
        Some(Value::Array(denied)) => denied.push(entry),
        _ => {
            doc.insert("deniedMcpServers".to_owned(), Value::Array(vec![entry]));
        }
    }
}

/// Removes only the `{serverName: name}` entries; an emptied array stays (it may have been there before).
pub fn allow_mcp(doc: &mut SettingsDoc, name: &str) {
    if let Some(Value::Array(denied)) = doc.get_mut("deniedMcpServers") {
        denied.retain(|entry| !names_server(entry, name));
    }
}

// skillOverrides

/// `on` (default), `name-only`, `user-invocable-only` or `off`: Claude's four values.
pub fn skill_override<'a>(doc: Option<&'a SettingsDoc>, name: &str) -> Option<&'a str> {
    json::record(doc?.get("skillOverrides"))?.get(name)?.as_str()
}

/// Off writes `"off"`; on deletes the key (not `"on"`), and an emptied map, or, given `restore` (a `name-only` /
/// `user-invocable-only` value the off replaced), writes that back.
pub fn set_skill_override(doc: &mut SettingsDoc, name: &str, enabled: bool, restore: Option<&str>) {
    let mut overrides = json::record(doc.get("skillOverrides")).cloned().unwrap_or_default();
    match (enabled, restore) {
        (true, Some(restore)) => {
            overrides.insert(name.to_owned(), restore.into());
        }
        (true, None) => {
            if !has_key(&overrides, name) {
                return;
            }
            overrides.shift_remove(name);
        }
        (false, _) => {
            overrides.insert(name.to_owned(), "off".into());
        }
    }
    if overrides.is_empty() {
        doc.shift_remove("skillOverrides");
    } else {
        json::order_keys(&mut overrides);
        doc.insert("skillOverrides".to_owned(), overrides.into());
    }
}

// enabledPlugins

/// Claude 2.1.280's own rule: an explicit `enabledPlugins[id]` wins, on when `true` or an array (a version pin list), off otherwise;
/// with no entry the plugin's manifest `defaultEnabled` decides, and it defaults to ON.
pub fn is_plugin_enabled(doc: Option<&SettingsDoc>, id: &str, default_enabled: Option<&Value>) -> bool {
    match json::record(doc.and_then(|doc| doc.get("enabledPlugins"))).and_then(|enabled| enabled.get(id)) {
        Some(value) => *value == Value::Bool(true) || value.is_array(),
        None => default_enabled != Some(&Value::Bool(false)),
    }
}

/// `value` is `false`, `true`, or a version-constraint list, a `Vec<Value>` (which Claude reads as on).
pub fn set_plugin_enabled(doc: &mut SettingsDoc, id: &str, value: impl Into<Value>) {
    let mut map = json::record(doc.get("enabledPlugins")).cloned().unwrap_or_default();
    map.insert(id.to_owned(), value.into());
    json::order_keys(&mut map);
    doc.insert("enabledPlugins".to_owned(), map.into());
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
    let mut hook = handler.clone();
    hook.insert("matcher".to_owned(), matcher.into());
    hook_item_id(event, &hook)
}

/// The `hooks` list of a well-formed group.
fn handlers_of(group: &Value) -> Option<&Vec<Value>> {
    group.as_object()?.get("hooks")?.as_array()
}

/// Where a handler sits: `hooks.<event>[group].hooks[handler]`.
struct HookPlace {
    event: String,
    group: usize,
    handler: usize,
}

/// The first handler with id `id` of a non-managed group.
fn find_user_hook(hooks: &Map<String, Value>, id: &str) -> Option<HookPlace> {
    for (event, groups) in hooks {
        for (g, group) in groups.as_array().into_iter().flatten().enumerate() {
            let Some(handlers) = handlers_of(group).filter(|_| !is_managed_group(group)) else { continue };
            let matcher = normalize_matcher(group.get("matcher"));
            let is_it = |handler: &Value| handler.as_object().is_some_and(|handler| claude_hook_id(event, matcher.as_deref(), handler) == id);
            if let Some(handler) = handlers.iter().position(is_it) {
                return Some(HookPlace { event: event.clone(), group: g, handler });
            }
        }
    }
    None
}

/// Every handler in `doc.hooks`, in file order. Malformed groups and handlers are skipped.
pub fn list_settings_hooks(doc: Option<&SettingsDoc>) -> Vec<SettingsHook> {
    let mut out = Vec::new();
    for (event, groups) in json::record(doc.and_then(|doc| doc.get("hooks"))).into_iter().flatten() {
        for group in groups.as_array().into_iter().flatten() {
            let Some(handlers) = handlers_of(group) else { continue };
            let matcher = normalize_matcher(group.get("matcher"));
            let managed = is_managed_group(group);
            for handler in handlers.iter().filter_map(Value::as_object) {
                out.push(SettingsHook {
                    id: claude_hook_id(event, matcher.as_deref(), handler),
                    event: event.clone(),
                    matcher: matcher.clone(),
                    handler: handler.clone(),
                    managed,
                });
            }
        }
    }
    out
}

/// Removes the first handler whose id is `id` from a NON-managed group: an emptied group is dropped, then an emptied event array, then
/// an emptied `hooks` object. Answers whether one was removed.
pub fn remove_settings_hook(doc: &mut SettingsDoc, id: &str) -> bool {
    let Some(Value::Object(hooks)) = doc.get_mut("hooks") else { return false };
    let Some(HookPlace { event, group: g, handler: index }) = find_user_hook(hooks, id) else { return false };
    let Some(Value::Array(groups)) = hooks.get_mut(&event) else { return false };
    let Some(Value::Array(handlers)) = groups.get_mut(g).and_then(|group| group.get_mut("hooks")) else { return false };
    handlers.remove(index);
    if handlers.is_empty() {
        groups.remove(g);
    }
    if groups.is_empty() {
        hooks.shift_remove(&event);
    }
    if hooks.is_empty() {
        doc.shift_remove("hooks");
    }
    true
}

/// Puts a handler into the first non-managed group of `event` with the same matcher, else into a new group placed before Orquester's
/// managed group (so the managed group stays last, where `agent_hooks` keeps it).
pub fn insert_settings_hook(doc: &mut SettingsDoc, fragment: &HookFragment) {
    let mut hooks = json::record(doc.get("hooks")).cloned().unwrap_or_default();
    let mut groups = hooks.get(&fragment.event).and_then(Value::as_array).cloned().unwrap_or_default();
    let handler = Value::Object(fragment.handler.clone());
    let joins = |group: &Value| {
        handlers_of(group).is_some() && !is_managed_group(group) && normalize_matcher(group.get("matcher")) == fragment.matcher
    };
    let joined = groups.iter().position(joins).and_then(|index| groups[index].get_mut("hooks")?.as_array_mut());
    if let Some(handlers) = joined {
        handlers.push(handler);
    } else {
        let mut group = Map::new();
        if let Some(matcher) = &fragment.matcher {
            group.insert("matcher".to_owned(), matcher.clone().into());
        }
        group.insert("hooks".to_owned(), Value::Array(vec![handler]));
        let managed_at = groups.iter().position(is_managed_group).unwrap_or(groups.len());
        groups.insert(managed_at, group.into());
    }
    hooks.insert(fragment.event.clone(), groups.into());
    json::order_keys(&mut hooks);
    doc.insert("hooks".to_owned(), hooks.into());
}

/// Replaces, in place, the first non-managed handler with id `id` whose group keeps the same event and matcher.
pub fn replace_settings_hook(doc: &mut SettingsDoc, id: &str, handler: Map<String, Value>) -> bool {
    let Some(Value::Object(hooks)) = doc.get_mut("hooks") else { return false };
    let Some(HookPlace { event, group, handler: index }) = find_user_hook(hooks, id) else { return false };
    let slot = hooks.get_mut(&event).and_then(|groups| groups.get_mut(group)?.get_mut("hooks")?.get_mut(index));
    let Some(slot) = slot else { return false };
    *slot = handler.into();
    true
}
