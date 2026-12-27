//! Port of apps/daemon/src/agent-profile/adapters/codex/hooks.ts
//!
//! Codex hooks (spec §4.6 Codex): `<CODEX_HOME>/hooks.json` and its `[hooks.state."<key>"]` entries in `config.toml`.
//!
//! `hooks.json` is `{hooks: {Event: [{matcher?, hooks: [{type, command, timeout?, statusMessage?, async?}]}]}}`. Codex parses it with
//! `deny_unknown_fields`, so a handler this module writes carries only those fields; everything already in the file is kept as it is.
//!
//! A handler's state key is POSITIONAL and embeds the `hooks.json` path as Codex opened it:
//! `<path>:<event_snake>:<groupIndex>:<handlerIndex>`. Every managed account home symlinks its `hooks.json` to the system one, so one
//! hook has one key per path it is seen from, all in the one shared `config.toml`. Its `trusted_hash` is Codex's `command_hook_hash` of
//! the handler (see [`codex_hook_hash`]); a hook runs only when its current hash equals the stored one.
//!
//! Inserting or removing a group or handler moves the positions of the ones after it, so after every such edit [`rekey_hook_state`]
//! moves each state entry to the new key of the handler its `trusted_hash` matches (falling back to where the edit itself moved that
//! position), and drops the entries whose handler is gone.
//!
//! TS tells handlers apart by object identity: here a handler is an `Rc`, compared with `Rc::ptr_eq`, and cloning a document or an
//! entry keeps it. An edited handler is a NEW `Rc`.
use indexmap::{IndexMap, IndexSet};
use orq_agent_profile_infra_2::agent_profile::infra::{hook_item_id, stable_stringify};
use orq_root_1::agent_hooks::is_managed_group;
use rt::crypto::sha256_hex;
use rt::json::{self, Map, Value};
use rt::{Error, Result};
use serde::{Serialize, Serializer};
use serde_json::json;
use std::collections::HashMap;
use std::rc::Rc;

/// A handler as `hooks.json` holds it (`type`, `command`, `timeout`, `statusMessage`, `async`); unknown fields of an existing handler
/// are kept verbatim.
pub type CodexHookHandler = Map<String, Value>;

/// `fields` with its `key` replaced by `value` where it stands, or added last.
fn with_field(fields: &Map<String, Value>, key: &str, value: Value) -> Map<String, Value> {
    let mut out = fields.clone();
    out.insert(key.to_owned(), value);
    out
}

/// One matcher group.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CodexHookGroup {
    /// Every field in the file's order, `matcher` and unknown ones verbatim. A `hooks` key here only marks its place: its value is
    /// [`Self::hooks`].
    pub fields: Map<String, Value>,
    /// The handlers; `None` when the group has no `hooks` key.
    pub hooks: Option<Vec<Rc<CodexHookHandler>>>,
}
impl CodexHookGroup {
    /// `{matcher?, hooks}`.
    pub fn new(matcher: Option<&str>, hooks: Vec<Rc<CodexHookHandler>>) -> Self {
        let fields = matcher.map(|matcher| ("matcher".to_owned(), Value::from(matcher))).into_iter().collect();
        Self { fields, hooks: Some(hooks) }
    }
    /// The matcher, when it is a string.
    pub fn matcher(&self) -> Option<&str> {
        self.fields.get("matcher")?.as_str()
    }
    /// The group as the file holds it.
    pub fn to_value(&self) -> Value {
        match &self.hooks {
            None => Value::Object(self.fields.clone()),
            Some(hooks) => {
                let hooks = hooks.iter().map(|handler| Value::Object((**handler).clone())).collect();
                Value::Object(with_field(&self.fields, "hooks", Value::Array(hooks)))
            }
        }
    }
}
impl Serialize for CodexHookGroup {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        self.to_value().serialize(s)
    }
}

/// The whole file; keys other than `hooks` are kept.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CodexHooksDocument {
    /// The groups by event name, in the file's order.
    pub hooks: IndexMap<String, Vec<CodexHookGroup>>,
    /// Every top-level field in the file's order. A `hooks` key here only marks its place: its value is [`Self::hooks`].
    pub fields: Map<String, Value>,
}
impl CodexHooksDocument {
    /// The document as the file holds it.
    pub fn to_value(&self) -> Value {
        let hooks = self.hooks.iter().map(|(event, groups)| (event.clone(), Value::Array(groups.iter().map(CodexHookGroup::to_value).collect())));
        Value::Object(with_field(&self.fields, "hooks", Value::Object(hooks.collect())))
    }
}
impl Serialize for CodexHooksDocument {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        self.to_value().serialize(s)
    }
}

/// One handler at its position.
#[derive(Clone, Debug, PartialEq)]
pub struct CodexHookEntry {
    /// The event as `hooks.json` spells it (`PreToolUse`).
    pub event: String,
    /// `pre_tool_use`: the state key's spelling.
    pub event_snake: String,
    pub group_index: usize,
    pub handler_index: usize,
    pub matcher: Option<String>,
    /// The document's own handler (`Rc::ptr_eq`).
    pub handler: Rc<CodexHookHandler>,
    /// In an Orquester-managed group (`agent-hook.sh`): locked.
    pub managed: bool,
}
impl CodexHookEntry {
    /// The entry as the position TS passes it for.
    pub fn position(&self) -> HookPosition {
        HookPosition { event_snake: self.event_snake.clone(), group_index: self.group_index, handler_index: self.handler_index }
    }
}

/// The empty document written when `hooks.json` does not exist yet.
pub fn empty_hooks_document() -> CodexHooksDocument {
    CodexHooksDocument::default()
}

fn object(value: Value) -> Option<Map<String, Value>> {
    match value {
        Value::Object(fields) => Some(fields),
        _ => None,
    }
}

/// `None` when the group's `hooks` is no list of objects. A group without `hooks` is fine.
fn parse_group(mut fields: Map<String, Value>) -> Option<CodexHookGroup> {
    let hooks = match fields.get_mut("hooks").map(Value::take) {
        None => None,
        Some(Value::Array(handlers)) => Some(handlers.into_iter().map(|handler| object(handler).map(Rc::new)).collect::<Option<Vec<_>>>()?),
        Some(_) => return None,
    };
    Some(CodexHookGroup { fields, hooks })
}

/// Parses `hooks.json` strictly enough to edit it safely: the top level must be an object, `hooks` (when present) an object of arrays
/// of objects. Fails with an `Error` naming the problem otherwise (the snapshot reports it; writes refuse).
pub fn parse_hooks_document(text: &str) -> Result<CodexHooksDocument> {
    let Value::Object(mut fields) = json::parse(text)? else {
        return Err(Error::new("hooks.json must hold a JSON object."));
    };
    let events = match fields.get_mut("hooks").map(Value::take) {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(events)) => events,
        Some(_) => return Err(Error::new("\"hooks\" must be an object of event names.")),
    };
    let mut hooks = IndexMap::new();
    for (event, groups) in events {
        let groups = match groups {
            Value::Array(groups) => groups.into_iter().map(object).collect::<Option<Vec<_>>>(),
            _ => None,
        };
        let groups = groups.ok_or_else(|| Error::new(format!("\"hooks.{event}\" must be a list of matcher groups.")))?;
        let groups = groups.into_iter().map(|fields| {
            parse_group(fields).ok_or_else(|| Error::new(format!("A \"hooks.{event}\" group's \"hooks\" must be a list of handlers.")))
        });
        let groups = groups.collect::<Result<Vec<_>>>()?;
        hooks.insert(event, groups);
    }
    Ok(CodexHooksDocument { hooks, fields })
}

/// The file's text: two-space JSON and a final newline.
pub fn serialize_hooks_document(doc: &CodexHooksDocument) -> String {
    format!("{}\n", json::stringify_pretty(doc, 2))
}

/// `PreToolUse` → `pre_tool_use`.
pub fn event_snake(event: &str) -> String {
    let words = rt::re!(r"([a-z0-9])([A-Z])", "g").replace(event, "$1_$2");
    rt::re!(r"([A-Z])([A-Z][a-z])", "g").replace(&words, "$1_$2").to_lowercase()
}

/// Every handler in document order (events in key order, then groups, then handlers).
pub fn list_hook_entries(doc: &CodexHooksDocument) -> Vec<CodexHookEntry> {
    let mut entries = Vec::new();
    for (event, groups) in &doc.hooks {
        for (group_index, group) in groups.iter().enumerate() {
            let managed = is_managed_group(&group.to_value());
            for (handler_index, handler) in group.hooks.iter().flatten().enumerate() {
                entries.push(CodexHookEntry {
                    event: event.clone(),
                    event_snake: event_snake(event),
                    group_index,
                    handler_index,
                    matcher: group.matcher().map(str::to_owned),
                    handler: handler.clone(),
                    managed,
                });
            }
        }
    }
    entries
}

// --- Identity and trust ---

/// Events whose matcher Codex drops (it reports `matcher: null` and hashes without it).
const MATCHERLESS_EVENTS: &[&str] = &["user_prompt_submit", "stop", "interrupt"];
/// Events Codex gives a 1 s default timeout and clamps to 3 s.
const SHORT_TIMEOUT_EVENTS: &[&str] = &["session_end", "interrupt"];
const DEFAULT_TIMEOUT_SEC: f64 = 600.0;
const SHORT_TIMEOUT_DEFAULT_SEC: f64 = 1.0;
const SHORT_TIMEOUT_MAX_SEC: f64 = 3.0;

/// The timeout Codex runs (and hashes) a handler with.
fn effective_timeout_sec(snake: &str, timeout: Option<&Value>) -> f64 {
    let short = SHORT_TIMEOUT_EVENTS.contains(&snake);
    let given = timeout.and_then(json::num).filter(|timeout| timeout.is_finite()).map(f64::floor);
    let value = given.unwrap_or(if short { SHORT_TIMEOUT_DEFAULT_SEC } else { DEFAULT_TIMEOUT_SEC }).max(1.0);
    if short { value.min(SHORT_TIMEOUT_MAX_SEC) } else { value }
}

/// Codex 0.155.1's `command_hook_hash` of one command handler: `sha256:` + sha256 of the canonical JSON of
/// `{event_name, hooks: [{type: "command", command, timeout, async, statusMessage?}], matcher?}` where `timeout` is the effective one
/// (default 600 s; `session_end` and `interrupt` default 1 s, clamped to 3 s; never below 1), `async` defaults to false,
/// `statusMessage` is present only when set, and the matcher is dropped for `user_prompt_submit`, `stop` and `interrupt`. Verified
/// against `hooks/list`'s `currentHash` of the installed binary; for the managed handlers it equals `agent_hooks::codex_trust_hash`.
/// `None` for a handler that is not a command (Codex skips those).
pub fn codex_hook_hash(snake: &str, handler: &CodexHookHandler, matcher: Option<&str>) -> Option<String> {
    if handler.get("type").and_then(Value::as_str) != Some("command") {
        return None;
    }
    let command = handler.get("command")?.as_str()?;
    let mut normalized = json!({
        "type": "command",
        "command": command,
        "timeout": json::number(effective_timeout_sec(snake, handler.get("timeout"))),
        "async": handler.get("async") == Some(&Value::Bool(true)),
    });
    if let Some(status_message) = handler.get("statusMessage").filter(|message| message.is_string()) {
        normalized["statusMessage"] = status_message.clone();
    }
    let mut identity = json!({ "event_name": snake, "hooks": [normalized] });
    if let Some(matcher) = matcher.filter(|_| !MATCHERLESS_EVENTS.contains(&snake)) {
        identity["matcher"] = matcher.into();
    }
    // Codex's canonical JSON: keys sorted recursively, arrays in their order.
    Some(format!("sha256:{}", sha256_hex(stable_stringify(&identity))))
}

/// The fields a hook item's id hashes (spec §4.3): matcher plus the handler as written.
pub fn hook_identity(entry: &CodexHookEntry) -> Map<String, Value> {
    let mut identity = Map::new();
    identity.insert("matcher".to_owned(), entry.matcher.as_deref().into());
    for (field, value) in entry.handler.iter() {
        identity.insert(field.clone(), value.clone());
    }
    identity
}

/// Item ids for every entry, in order. Two identical handlers in one event would share an id, so the second and later ones hash an
/// occurrence counter too (stable while the file does not change around them).
pub fn hook_entry_ids(entries: &[CodexHookEntry]) -> Vec<String> {
    let mut seen: HashMap<String, i64> = HashMap::new();
    let id_of = |entry: &CodexHookEntry| {
        let identity = hook_identity(entry);
        let base = hook_item_id(&entry.event, &identity);
        let count = seen.entry(base.clone()).or_default();
        *count += 1;
        if *count == 1 { base } else { hook_item_id(&entry.event, &with_field(&identity, "occurrence", (*count).into())) }
    };
    entries.iter().map(id_of).collect()
}

// --- State keys ---

/// A position a state key names.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct HookPosition {
    pub event_snake: String,
    pub group_index: usize,
    pub handler_index: usize,
}

/// `<hooks_path>:<event_snake>:<group>:<handler>`.
pub fn state_key(hooks_path: &str, position: &HookPosition) -> String {
    format!("{hooks_path}:{}", hook_position_id(position))
}

/// A state key taken apart ([`parse_state_key`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HookStateKey {
    pub path: String,
    pub position: HookPosition,
}

/// Splits a state key from the right (the path itself may hold `:`); `None` when it is not one.
pub fn parse_state_key(key: &str) -> Option<HookStateKey> {
    let found = rt::re!(r"^(.*):([a-z0-9_]+):(\d+):(\d+)$").exec(key)?;
    // An index past any real position names no handler, whatever its value.
    let index = |group: usize| found.str(group).parse().unwrap_or(usize::MAX);
    let position = HookPosition { event_snake: found.str(2).to_owned(), group_index: index(3), handler_index: index(4) };
    Some(HookStateKey { path: found.str(1).to_owned(), position })
}

/// `<event_snake>:<group>:<handler>` (TS `positionId`).
pub fn hook_position_id(position: &HookPosition) -> String {
    format!("{}:{}:{}", position.event_snake, position.group_index, position.handler_index)
}

/// A `[hooks.state."<key>"]` table: `enabled`, `trusted_hash`, and anything else kept.
pub type HookStateEntry = Map<String, Value>;

/// State to set at a position after the edit, for every path.
#[derive(Clone, Debug, PartialEq)]
pub struct RekeySet {
    pub position: HookPosition,
    pub entry: HookStateEntry,
}

/// [`rekey_hook_state`]'s input.
#[derive(Clone, Copy, Debug)]
pub struct RekeyInput<'a> {
    /// The handlers after the edit.
    pub after: &'a [CodexHookEntry],
    /// Where the edit itself moved each old position ([`hook_position_id`] of before → position after); an old position missing from
    /// the map was removed.
    pub moved: &'a IndexMap<String, HookPosition>,
    /// Every `hooks.state` entry now in `config.toml`, by key.
    pub state: &'a IndexMap<String, HookStateEntry>,
    /// Every path the hooks file is seen from (the system one first).
    pub paths: &'a [String],
    /// A new or edited hook's state; merged over what moved there. Empty = absent.
    pub set: &'a [RekeySet],
}

/// What `hooks.state` should become for the given paths: keys to write and keys to delete.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RekeyResult {
    /// Key → full entry to write (only keys whose entry changed).
    pub write: IndexMap<String, HookStateEntry>,
    /// Keys to delete.
    pub remove: IndexSet<String>,
}

/// A state entry looking for its handler after the edit.
struct Pending<'a> {
    path: String,
    event_snake: String,
    entry: &'a HookStateEntry,
    trusted: Option<&'a str>,
    /// Where the edit itself moved its old position.
    structural: Option<&'a HookPosition>,
}
impl Pending<'_> {
    /// Takes `position` for this entry; false when another one has it.
    fn claim(&self, desired: &mut IndexMap<String, HookStateEntry>, position: &HookPosition) -> bool {
        let key = state_key(&self.path, position);
        if desired.contains_key(&key) {
            return false;
        }
        desired.insert(key, self.entry.clone());
        true
    }
}

/// The re-keying (spec §4.6). Every state entry under one of `paths` moves to a handler after the edit, decided in three passes so an
/// entry stays with its own handler whenever it can:
///
///  1. the position the edit moved its old position to, when that handler's hash equals the entry's `trusted_hash` (or the entry has
///     none);
///  2. otherwise the first unclaimed handler of the same event whose hash equals its `trusted_hash` (repairs an entry that was already
///     mis-keyed);
///  3. otherwise the position the edit moved it to, if still unclaimed (a `modified` hook keeps its stale trust and its on/off state);
///
/// and is dropped when none applies (its handler is gone). Entries under other paths are left alone. `set` then overrides positions for
/// every path.
pub fn rekey_hook_state(input: RekeyInput<'_>) -> RekeyResult {
    let RekeyInput { after, moved, state, paths, set } = input;
    let hashes_after: HashMap<HookPosition, Option<String>> = after
        .iter()
        .map(|entry| (entry.position(), codex_hook_hash(&entry.event_snake, &entry.handler, entry.matcher.as_deref())))
        .collect();
    let hash_at = |position: &HookPosition| hashes_after.get(position).and_then(Option::as_deref);
    let mut desired: IndexMap<String, HookStateEntry> = IndexMap::new();
    let mut touched = IndexSet::new();

    // Deterministic: entries in key order.
    let mut keys: Vec<&String> = state.keys().collect();
    rt::sort::sort(&mut keys);
    let mut pending = Vec::new();
    for key in keys {
        let Some(parsed) = parse_state_key(key).filter(|parsed| paths.contains(&parsed.path)) else { continue };
        let Some(entry) = state.get(key) else { continue };
        touched.insert(key.clone());
        pending.push(Pending {
            path: parsed.path,
            entry,
            trusted: entry.get("trusted_hash").and_then(Value::as_str),
            structural: moved.get(&hook_position_id(&parsed.position)),
            event_snake: parsed.position.event_snake,
        });
    }

    pending.retain(|item| match item.structural {
        Some(to) if item.trusted.is_none() || hash_at(to) == item.trusted => !item.claim(&mut desired, to),
        _ => true,
    });
    pending.retain(|item| {
        if item.trusted.is_none() {
            return true;
        }
        let claimed = after.iter().any(|candidate| {
            let position = candidate.position();
            candidate.event_snake == item.event_snake && hash_at(&position) == item.trusted && item.claim(&mut desired, &position)
        });
        !claimed
    });
    for item in &pending {
        if let Some(to) = item.structural {
            item.claim(&mut desired, to);
        }
    }

    for RekeySet { position, entry } in set {
        for path in paths {
            let merged = desired.entry(state_key(path, position)).or_default();
            for (field, value) in entry {
                merged.insert(field.clone(), value.clone());
            }
        }
    }

    let remove = touched.into_iter().filter(|key| !desired.contains_key(key)).collect();
    let canonical = |entry: &HookStateEntry| stable_stringify(&Value::Object(entry.clone()));
    desired.retain(|key, entry| state.get(key).is_none_or(|current| canonical(current) != canonical(entry)));
    RekeyResult { write: desired, remove }
}

#[cfg(test)]
#[path = "hooks_test.rs"]
mod hooks_test;
