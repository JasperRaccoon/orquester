//! Port of apps/daemon/src/agent-profile/adapters/grok/hooks.ts
//!
//! Grok's hook files: `~/.grok/hooks/*.json`, each `{"hooks": {<Event>: [{matcher?, hooks: [{type: "command", command, timeout?}]}]}}`
//! (the user guide's chapter 10). One profile item per handler; a handler's identity is its file, event, matcher and the whole handler
//! object.
//!
//! These are pure functions over the parsed JSON: the adapter reads and writes the files. Every edit answers a fresh object and keeps
//! keys it does not know (other top-level keys, other group and handler fields).
use orq_agent_profile_infra_2::agent_profile::infra::hook_item_id;
use rt::json::{Map, Value};

/// TS `Record<string, unknown>`.
pub type JsonObject = Map<String, Value>;

/// One handler where it lives.
#[derive(Clone, Debug, PartialEq)]
pub struct HookLocation {
    /// The file's base name (`profile.json`); `config.toml` for a `[[hooks.<Event>]]` handler.
    pub file: String,
    pub event: String,
    /// `None` = matches everything; never empty when it comes from [`normalize_matcher`].
    pub matcher: Option<String>,
    pub handler: JsonObject,
}

/// Whether `value` is an object.
pub fn is_json_object(value: &Value) -> bool {
    value.is_object()
}

/// The matcher when it is a non-empty string: `""` and absent are the same matcher to Grok.
pub fn normalize_matcher(matcher: Option<&Value>) -> Option<&str> {
    matcher?.as_str().filter(|matcher| !matcher.is_empty())
}

/// The handler's item id.
pub fn hook_id(location: &HookLocation) -> String {
    let mut hook = JsonObject::new();
    hook.insert("matcher".to_owned(), location.matcher.clone().map_or(Value::Null, Value::String));
    hook.insert("file".to_owned(), Value::String(location.file.clone()));
    hook.insert("handler".to_owned(), Value::Object(location.handler.clone()));
    hook_item_id(&location.event, &hook)
}

/// Parses a hook file; fails with an `Error` when it is not JSON or not an object with an object `hooks`.
pub fn parse_hook_file(text: &str) -> rt::Result<JsonObject> {
    todo!()
}

/// Every handler of a parsed hook file's `hooks` (or of a config.toml `hooks` table, through `hashable_toml`), in file order. Groups and
/// handlers that are not objects are skipped.
pub fn list_handlers(file: &str, hooks: Option<&Value>) -> Vec<HookLocation> {
    todo!()
}

/// The file without the handler at `location` (its first match). A group left with no handlers is dropped, and so is an event left with
/// no groups; the `hooks` object itself stays (`{"hooks": {}}`). Answers `None` when the handler is not in the file.
pub fn remove_handler(data: &JsonObject, location: &HookLocation) -> Option<JsonObject> {
    todo!()
}

/// The file with the handler added: into the first group of that event with the same matcher, else a new group at the end. `data` may be
/// `{}` (a new file). An identical handler already in that group is not added twice.
pub fn insert_handler(data: &JsonObject, location: &HookLocation) -> JsonObject {
    todo!()
}

/// The file with the handler at `from` replaced by `to`: in place when the event and matcher stay, else removed and inserted. `None` when
/// `from` is not in the file.
pub fn replace_handler(data: &JsonObject, from: &HookLocation, to: &HookLocation) -> Option<JsonObject> {
    todo!()
}

/// The file's text: two-space JSON and a final newline.
pub fn serialize_hook_file(data: &JsonObject) -> String {
    todo!()
}
