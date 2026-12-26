//! Port of apps/daemon/src/agent-profile/adapters/opencode/jsonc.ts
//!
//! OpenCode's config files are JSONC (comments, trailing commas). They are parsed with `jsonc-parser` (the library OpenCode itself uses) and
//! edited so that only the edited region changes: comments, formatting and unknown keys elsewhere survive byte for byte.
//!
//! `modify` is used as it is to replace an existing value in place. Adding and removing members is done here on its syntax tree instead,
//! because `modify` (3.3) reformats the neighbouring lines, drops the comment above a removed first member, moves a same-line comment onto an
//! appended member, and leaves `{ , }` behind when it removes the only member before a trailing comma.
//!
//! Tree offsets and lengths are UTF-16 units (see the `jsonc` crate); so is every offset here.
use rt::json::{Map, Value};

/// A path's steps: `&["mcp".into(), name.into()]`, `&["plugin".into(), 0.into()]`.
pub use ::jsonc::{JSONPath, Segment};

/// A UTF-8 byte-order mark: [`parse_jsonc_object`] reads past it; editors strip it first and put it back.
pub const BOM: &str = "\u{feff}";

/// TS `Record<string, unknown>` of a config file. Remove keys with `shift_remove`: `remove` does not keep their order.
pub type JsonObject = Map<String, Value>;

/// Whether the value is an object (not an array, not `null`); `value.as_object()` is the narrowing form.
pub fn is_json_object(value: &Value) -> bool {
    value.is_object()
}

/// TS `{ok: true, value} | {ok: false, error}`: the error is a message for the owner, not a thrown error.
pub type JsoncParseResult = Result<JsonObject, String>;

/// Parses a config file's text the way OpenCode reads it: JSONC with trailing commas. An empty file is `{}` (OpenCode skips it). Any syntax
/// error, or a root that is not an object, is a failure with a message naming where. Nesting too deep to parse fails with its message too.
pub fn parse_jsonc_object(input: &str) -> JsoncParseResult {
    todo!()
}

/// The verifier for `write_profile_file_verified`: fails unless the text parses as a JSONC object.
pub fn assert_jsonc_object(text: &str) -> rt::Result<JsonObject> {
    todo!()
}

/// Sets (or, with `None`, removes) the value at `path`, creating missing parent objects. Only the edited region changes: an existing value is
/// replaced in place, a new member goes after the last one in the same layout, a removed member takes only its own line(s). A path through a
/// key that is set twice is refused (409 `CONFIG_UNREADABLE`).
pub fn set_jsonc(text: &str, path: &[Segment], value: Option<&Value>) -> rt::Result<String> {
    todo!()
}

/// Inserts `value` into the array at `path` before `index` (`index` = length appends); creates the array if missing. `raw` is the value's
/// former text, reused when it still reads as `value`.
pub fn insert_jsonc_array_item(text: &str, path: &[Segment], index: usize, value: &Value, raw: Option<&str>) -> rt::Result<String> {
    todo!()
}

/// Adds `key` to the object at `path` before its `index`-th member (past the end appends); creates the object when missing. `raw` is the
/// value's former text, reused when it still reads as `value`. The key must not exist yet.
pub fn insert_jsonc_member(text: &str, path: &[Segment], key: &str, index: usize, value: &Value, raw: Option<&str>) -> rt::Result<String> {
    todo!()
}

/// The text of the value at `path` as it is written; `None` when there is none.
pub fn jsonc_value_text(text: &str, path: &[Segment]) -> rt::Result<Option<String>> {
    todo!()
}

/// Rewrites the object at `path` from `before` to `after` with the fewest edits: keys whose value did not change are not touched (their
/// comments survive), removed keys are deleted, changed keys are replaced, and nested objects on both sides are diffed the same way. New keys
/// are appended. Without a `before` object the whole value is set.
pub fn replace_jsonc_object(text: &str, path: &[Segment], before: Option<&JsonObject>, after: &JsonObject) -> rt::Result<String> {
    todo!()
}
