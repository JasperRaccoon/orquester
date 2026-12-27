//! Port of apps/daemon/src/agent-profile/adapters/grok/hooks.ts
//!
//! Grok's hook files: `~/.grok/hooks/*.json`, each `{"hooks": {<Event>: [{matcher?, hooks: [{type: "command", command, timeout?}]}]}}`
//! (the user guide's chapter 10). One profile item per handler; a handler's identity is its file, event, matcher and the whole handler
//! object.
//!
//! These are pure functions over the parsed JSON: the adapter reads and writes the files. Every edit answers a fresh object and keeps
//! keys it does not know (other top-level keys, other group and handler fields).
use orq_agent_profile_infra_2::agent_profile::infra::{hook_item_id, stable_stringify};
use rt::json::{self, Map, Value};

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

/// Parses a hook file; fails with an `Error` when it is not JSON (a `SyntaxError`) or not an object with an object `hooks`.
pub fn parse_hook_file(text: &str) -> rt::Result<JsonObject> {
    let Value::Object(parsed) = json::parse(text)? else {
        return Err(rt::Error::new("A hook file must hold a JSON object."));
    };
    if parsed.get("hooks").is_some_and(|hooks| !hooks.is_object()) {
        return Err(rt::Error::new("\"hooks\" must be an object of events."));
    }
    Ok(parsed)
}

/// Every handler of a parsed hook file's `hooks` (or of a config.toml `hooks` table, through `hashable_toml`), in file order. Groups and
/// handlers that are not objects are skipped.
pub fn list_handlers(file: &str, hooks: Option<&Value>) -> Vec<HookLocation> {
    let mut out = Vec::new();
    for (event, groups) in json::record(hooks).into_iter().flatten() {
        for group in groups.as_array().into_iter().flatten() {
            let matcher = normalize_matcher(group.get("matcher"));
            for handler in group.get("hooks").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_object) {
                out.push(HookLocation {
                    file: file.to_owned(),
                    event: event.clone(),
                    matcher: matcher.map(str::to_owned),
                    handler: handler.clone(),
                });
            }
        }
    }
    out
}

/// The handlers of a group with this matcher; `None` for any other group.
fn handlers_with<'a>(group: &'a mut Value, matcher: Option<&str>) -> Option<&'a mut Vec<Value>> {
    if normalize_matcher(group.get("matcher")) != matcher {
        return None;
    }
    group.get_mut("hooks")?.as_array_mut()
}

fn position_of(handlers: &[Value], handler: &JsonObject) -> Option<usize> {
    let text = stable_stringify(&Value::Object(handler.clone()));
    handlers.iter().position(|candidate| stable_stringify(candidate) == text)
}

/// The file without the handler at `location` (its first match). A group left with no handlers is dropped, and so is an event left with
/// no groups; the `hooks` object itself stays (`{"hooks": {}}`). Answers `None` when the handler is not in the file.
pub fn remove_handler(data: &JsonObject, location: &HookLocation) -> Option<JsonObject> {
    let mut next = data.clone();
    let hooks = next.get_mut("hooks")?.as_object_mut()?;
    let groups = hooks.get_mut(&location.event)?.as_array_mut()?;
    let (at, left) = groups.iter_mut().enumerate().find_map(|(at, group)| {
        let handlers = handlers_with(group, location.matcher.as_deref())?;
        handlers.remove(position_of(handlers, &location.handler)?);
        Some((at, handlers.len()))
    })?;
    if left == 0 {
        groups.remove(at);
    }
    if groups.is_empty() {
        hooks.shift_remove(&location.event);
    }
    Some(next)
}

/// The file with the handler added: into the first group of that event with the same matcher, else a new group at the end. `data` may be
/// `{}` (a new file). An identical handler already in that group is not added twice.
pub fn insert_handler(data: &JsonObject, location: &HookLocation) -> JsonObject {
    let mut next = data.clone();
    if !next.get("hooks").is_some_and(Value::is_object) {
        next.insert("hooks".to_owned(), Value::Object(JsonObject::new()));
        json::order_keys(&mut next);
    }
    let Some(hooks) = next.get_mut("hooks").and_then(Value::as_object_mut) else { return next };
    if !hooks.get(&location.event).is_some_and(Value::is_array) {
        hooks.insert(location.event.clone(), Value::Array(Vec::new()));
        json::order_keys(hooks);
    }
    let Some(groups) = hooks.get_mut(&location.event).and_then(Value::as_array_mut) else { return next };
    let handler = || Value::Object(location.handler.clone());
    if let Some(handlers) = groups.iter_mut().find_map(|group| handlers_with(group, location.matcher.as_deref())) {
        if position_of(handlers, &location.handler).is_none() {
            handlers.push(handler());
        }
        return next;
    }
    let mut group = JsonObject::new();
    if let Some(matcher) = &location.matcher {
        group.insert("matcher".to_owned(), matcher.as_str().into());
    }
    group.insert("hooks".to_owned(), Value::Array(vec![handler()]));
    groups.push(Value::Object(group));
    next
}

/// The file with the handler at `from` replaced by `to`: in place when the event and matcher stay, else removed and inserted. `None` when
/// `from` is not in the file.
pub fn replace_handler(data: &JsonObject, from: &HookLocation, to: &HookLocation) -> Option<JsonObject> {
    if from.event != to.event || from.matcher != to.matcher {
        return Some(insert_handler(&remove_handler(data, from)?, to));
    }
    let mut next = data.clone();
    let groups = next.get_mut("hooks")?.as_object_mut()?.get_mut(&from.event)?.as_array_mut()?;
    let slot = groups.iter_mut().find_map(|group| {
        let handlers = handlers_with(group, from.matcher.as_deref())?;
        let index = position_of(handlers, &from.handler)?;
        handlers.get_mut(index)
    })?;
    *slot = Value::Object(to.handler.clone());
    Some(next)
}

/// The file's text: two-space JSON and a final newline.
pub fn serialize_hook_file(data: &JsonObject) -> String {
    format!("{}\n", json::stringify_pretty(data, 2))
}
