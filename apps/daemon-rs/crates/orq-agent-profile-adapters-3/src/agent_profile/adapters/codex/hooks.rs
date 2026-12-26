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
use rt::Result;
use rt::json::{Map, Value};
use serde::{Serialize, Serializer};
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

/// Parses `hooks.json` strictly enough to edit it safely: the top level must be an object, `hooks` (when present) an object of arrays
/// of objects. Fails with an `Error` naming the problem otherwise (the snapshot reports it; writes refuse).
pub fn parse_hooks_document(text: &str) -> Result<CodexHooksDocument> {
    todo!()
}

/// The file's text: two-space JSON and a final newline.
pub fn serialize_hooks_document(doc: &CodexHooksDocument) -> String {
    todo!()
}

/// `PreToolUse` → `pre_tool_use`.
pub fn event_snake(event: &str) -> String {
    todo!()
}

/// Every handler in document order (events in key order, then groups, then handlers).
pub fn list_hook_entries(doc: &CodexHooksDocument) -> Vec<CodexHookEntry> {
    todo!()
}

// --- Identity and trust ---

/// Events whose matcher Codex drops (it reports `matcher: null` and hashes without it).
const MATCHERLESS_EVENTS: &[&str] = &["user_prompt_submit", "stop", "interrupt"];
/// Events Codex gives a 1 s default timeout and clamps to 3 s.
const SHORT_TIMEOUT_EVENTS: &[&str] = &["session_end", "interrupt"];
const DEFAULT_TIMEOUT_SEC: f64 = 600.0;
const SHORT_TIMEOUT_DEFAULT_SEC: f64 = 1.0;
const SHORT_TIMEOUT_MAX_SEC: f64 = 3.0;

/// Codex 0.155.1's `command_hook_hash` of one command handler: `sha256:` + sha256 of the canonical JSON of
/// `{event_name, hooks: [{type: "command", command, timeout, async, statusMessage?}], matcher?}` where `timeout` is the effective one
/// (default 600 s; `session_end` and `interrupt` default 1 s, clamped to 3 s; never below 1), `async` defaults to false,
/// `statusMessage` is present only when set, and the matcher is dropped for `user_prompt_submit`, `stop` and `interrupt`. Verified
/// against `hooks/list`'s `currentHash` of the installed binary; for the managed handlers it equals `agent_hooks::codex_trust_hash`.
/// `None` for a handler that is not a command (Codex skips those).
pub fn codex_hook_hash(snake: &str, handler: &CodexHookHandler, matcher: Option<&str>) -> Option<String> {
    todo!()
}

/// The fields a hook item's id hashes (spec §4.3): matcher plus the handler as written.
pub fn hook_identity(entry: &CodexHookEntry) -> Map<String, Value> {
    todo!()
}

/// Item ids for every entry, in order. Two identical handlers in one event would share an id, so the second and later ones hash an
/// occurrence counter too (stable while the file does not change around them).
pub fn hook_entry_ids(entries: &[CodexHookEntry]) -> Vec<String> {
    todo!()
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
    todo!()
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
    todo!()
}
