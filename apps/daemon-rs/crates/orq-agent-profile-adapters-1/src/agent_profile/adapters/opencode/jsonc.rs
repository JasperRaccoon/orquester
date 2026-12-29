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
use ::jsonc::{
    FormattingOptions, ModificationOptions, Node, NodeType, ParseOptions, apply_edits, find_node_at_location, modify, parse, parse_tree,
    print_parse_error_code,
};
use orq_agent_profile_infra_1::agent_profile::errors::AgentProfileError;
use orq_agent_profile_infra_2::agent_profile::infra::stable_stringify;
use orq_api_5::api_pkg::AgentProfileErrorCode;
use rt::json::{self, Map, Value};
use rt::str16;
use std::borrow::Cow;

/// A path's steps: `&["mcp".into(), name.into()]`, `&["plugin".into(), 0.into()]`.
pub use ::jsonc::{JSONPath, Segment};

/// A UTF-8 byte-order mark: [`parse_jsonc_object`] reads past it; editors strip it first and put it back.
pub const BOM: &str = "\u{feff}";

/// How OpenCode reads its config files.
const PARSE_OPTIONS: ParseOptions = ParseOptions { disallow_comments: false, allow_trailing_comma: true, allow_empty_content: false };

/// OpenCode's own formatting for the text it inserts (`opencode mcp add`, `updateGlobal`).
const TAB_SIZE: usize = 2;
const FORMATTING: FormattingOptions = FormattingOptions {
    tab_size: Some(TAB_SIZE as i64),
    insert_spaces: true,
    eol: Some(Cow::Borrowed("\n")),
    insert_final_newline: false,
    keep_lines: false,
};

/// TS `Record<string, unknown>` of a config file. Remove keys with `shift_remove`: `remove` does not keep their order.
pub type JsonObject = Map<String, Value>;

/// `key in object`: what every JS object inherits counts too.
pub(super) fn has_key(object: &JsonObject, key: &str) -> bool {
    object.contains_key(key) || is_inherited_key(key)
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

/// TS `{ok: true, value} | {ok: false, error}`: the error is a message for the owner, not a thrown error.
pub type JsoncParseResult = Result<JsonObject, String>;

/// Line and column (1-based) of `offset` in `text`, for an error message.
fn position(text: &str, offset: i64) -> String {
    let before = str16::slice(text, 0, offset);
    let line = before.split('\n').count();
    let column = offset - str16::last_index_of(&before, "\n").map_or(-1, |at| at as i64);
    format!("line {line}, column {column}")
}

/// Parses a config file's text the way OpenCode reads it: JSONC with trailing commas. An empty file is `{}` (OpenCode skips it). Any syntax
/// error, or a root that is not an object, is a failure with a message naming where. Nesting too deep to parse fails with its message too.
pub fn parse_jsonc_object(input: &str) -> JsoncParseResult {
    // A leading byte-order mark is not JSON, but OpenCode reads past it.
    let text = input.strip_prefix(BOM).unwrap_or(input);
    if text.is_empty() {
        return Ok(JsonObject::new());
    }
    let mut errors = Vec::new();
    let value = parse(text, Some(&mut errors), PARSE_OPTIONS).map_err(|error| error.message().to_owned())?;
    if let Some(first) = errors.first() {
        let more = if errors.len() > 1 { format!(" (and {} more)", errors.len() - 1) } else { String::new() };
        return Err(format!("{} at {}{more}", print_parse_error_code(first.error), position(text, first.offset)));
    }
    match value {
        Some(Value::Object(object)) => Ok(object),
        _ => Err("the file is not a JSON object".to_owned()),
    }
}

/// The verifier for `write_profile_file_verified`: fails unless the text parses as a JSONC object.
pub fn assert_jsonc_object(text: &str) -> rt::Result<JsonObject> {
    parse_jsonc_object(text).map_err(rt::Error::new)
}

// Edits. Offsets below are byte offsets: a node's own are UTF-16 units and go through `start_of`/`end_of` first.

/// A text edit: replace `length` bytes at `offset` with `content`.
struct TextEdit {
    offset: usize,
    length: usize,
    content: String,
}
impl TextEdit {
    /// Replaces `from..to`.
    fn new(from: usize, to: usize, content: impl Into<String>) -> Self {
        Self { offset: from, length: to.saturating_sub(from), content: content.into() }
    }
}

fn apply(text: &str, mut edits: Vec<TextEdit>) -> String {
    edits.sort_by_key(|edit| std::cmp::Reverse(edit.offset));
    let mut out = text.to_owned();
    for edit in edits {
        out.replace_range(edit.offset..edit.offset + edit.length, &edit.content);
    }
    out
}

fn start_of(text: &str, node: &Node) -> usize {
    str16::byte_index(text, node.offset().max(0) as usize)
}
fn end_of(text: &str, node: &Node) -> usize {
    str16::byte_index(text, (node.offset() + node.length()).max(0) as usize)
}

fn tree_of(text: &str) -> rt::Result<Node> {
    let mut errors = Vec::new();
    match parse_tree(text, Some(&mut errors), PARSE_OPTIONS)? {
        Some(root) if errors.is_empty() => Ok(root),
        _ => {
            let detail = errors.first().map_or("empty", |error| print_parse_error_code(error.error));
            Err(rt::Error::new(format!("cannot edit text that does not parse ({detail})")))
        }
    }
}

fn show_path(path: &[Segment]) -> String {
    path.iter().map(Segment::to_string).collect::<Vec<_>>().join(".")
}

/// Refuses a path through an object key that is set twice: the tree edits the FIRST one while OpenCode (like `JSON.parse`) keeps the LAST, so
/// the edit would change nothing OpenCode sees.
fn assert_no_duplicate_on_path(root: &Node, path: &[Segment]) -> rt::Result<()> {
    let mut node = Some(root.clone());
    for (depth, segment) in path.iter().enumerate() {
        let Some(current) = node else { return Ok(()) };
        node = match (current.node_type(), segment) {
            (NodeType::Object, Segment::Key(key)) => {
                let named = |member: &Node| member.child(0).is_some_and(|name| name.value().and_then(Value::as_str) == Some(key));
                let members: Vec<Node> = current.children().into_iter().filter(named).collect();
                if members.len() > 1 {
                    let message = format!(
                        "\"{}\" is set {} times in the config; OpenCode uses the last one. Remove the duplicates by hand first.",
                        show_path(&path[..=depth]),
                        members.len()
                    );
                    return Err(AgentProfileError::new(409, AgentProfileErrorCode::ConfigUnreadable, message).into());
                }
                members.first().and_then(|member| member.child(1))
            }
            (NodeType::Array, Segment::Index(index)) => usize::try_from(*index).ok().and_then(|index| current.child(index)),
            _ => return Ok(()),
        };
    }
    Ok(())
}

fn line_start(text: &str, offset: usize) -> usize {
    text[..offset].rfind('\n').map_or(0, |at| at + 1)
}

fn is_blank(value: &str) -> bool {
    value.bytes().all(|byte| matches!(byte, b' ' | b'\t'))
}

fn eol_of(text: &str) -> &'static str {
    if text.contains("\r\n") { "\r\n" } else { "\n" }
}

/// Past the spaces and tabs at `offset`.
fn skip_blanks(text: &str, offset: usize) -> usize {
    offset + text[offset..].bytes().take_while(|byte| matches!(byte, b' ' | b'\t')).count()
}

/// Past the block comment at `offset`; `None` when it does not close on its line.
fn past_line_comment_block(text: &str, offset: usize) -> Option<usize> {
    let close = offset + 2 + text.get(offset + 2..)?.find("*/")?;
    (!text[offset..close].contains('\n')).then_some(close + 2)
}

/// What [`scan_after`] found.
struct After {
    comma: Option<usize>,
    rest_end: usize,
    at_line_end: bool,
}

/// What follows a value at `offset` on its line: blanks, an optional comma, then blanks and comments. `rest_end` is where that stops;
/// `at_line_end` whether it stopped at the end of the line (or of the text).
fn scan_after(text: &str, offset: usize) -> After {
    let mut p = skip_blanks(text, offset);
    // `"a": 1 /* note */,`: the comma may follow a comment on the same line.
    let mut q = p;
    while text[q..].starts_with("/*") {
        let Some(past) = past_line_comment_block(text, q) else { break };
        q = skip_blanks(text, past);
        if text[q..].starts_with(',') {
            p = q;
            break;
        }
    }
    let mut comma = None;
    if text[p..].starts_with(',') {
        comma = Some(p);
        p += 1;
    }
    loop {
        p = skip_blanks(text, p);
        if text[p..].starts_with("//") {
            p = match text[p..].find('\n') {
                None => text.len(),
                Some(at) if text[..p + at].ends_with('\r') => p + at - 1,
                Some(at) => p + at,
            };
            break;
        }
        if !text[p..].starts_with("/*") {
            break;
        }
        let Some(past) = past_line_comment_block(text, p) else { break };
        p = past;
    }
    let rest = &text[p..];
    After { comma, rest_end: p, at_line_end: rest.is_empty() || rest.starts_with('\n') || rest.starts_with("\r\n") }
}

/// The offset of the next character after `offset` that is neither whitespace nor inside a comment.
fn next_significant(text: &str, offset: usize) -> usize {
    let mut p = offset;
    loop {
        p = text.len() - str16::trim_start(&text[p..]).len();
        if text[p..].starts_with("//") {
            p = text[p..].find('\n').map_or(text.len(), |at| p + at);
        } else if text[p..].starts_with("/*") {
            p = text[p + 2..].find("*/").map_or(text.len(), |at| p + 2 + at + 2);
        } else {
            return p;
        }
    }
}

/// Where `from..to` ends without its trailing whitespace.
fn content_end(text: &str, from: usize, to: usize) -> usize {
    from + str16::trim_end(&text[from..to]).len()
}

/// Past the line break at `offset` (`\n` or `\r\n`); `offset` itself at the end of the text.
fn past_line_break(text: &str, offset: usize) -> usize {
    let rest = &text[offset..];
    offset + if rest.starts_with("\r\n") { 2 } else { usize::from(rest.starts_with('\n')) }
}

/// Removes the object member or array element `target` with its comma. A member alone on its line(s) takes those whole lines (a comment on the
/// same line included); comments on other lines and every other member stay exactly as they are.
fn remove_node(text: &str, target: &Node) -> String {
    let siblings = target.parent().map(|parent| parent.children()).unwrap_or_default();
    let index = siblings.iter().position(|sibling| sibling == target);
    let offset = start_of(text, target);
    let end = end_of(text, target);
    let start = line_start(text, offset);
    let after = scan_after(text, end);
    let own_line = is_blank(&text[start..offset]) && after.at_line_end;
    let whole_lines = || TextEdit::new(start, past_line_break(text, after.rest_end), "");
    let next = next_significant(text, end);
    let previous = index.and_then(|index| index.checked_sub(1)).and_then(|index| siblings.get(index));
    let edits = if after.comma.is_none() && text[next..].starts_with(',') {
        // Leading-comma layout (`"a": 1` then `, "b": 2`): the separator after it goes too.
        let member = if own_line { whole_lines() } else { TextEdit::new(offset, end, "") };
        vec![member, TextEdit::new(next, skip_blanks(text, next + 1), "")]
    } else if let Some(comma) = after.comma {
        vec![if own_line { whole_lines() } else { TextEdit::new(offset, skip_blanks(text, comma + 1), "") }]
    } else if let Some(previous) = previous {
        // The last member without a trailing comma: the one before gives up its comma.
        let previous_end = end_of(text, previous);
        match scan_after(text, previous_end).comma {
            Some(comma) if own_line => vec![whole_lines(), TextEdit::new(comma, comma + 1, "")],
            comma => {
                let comma = comma.unwrap_or_else(|| next_significant(text, previous_end));
                // Comments between the two stay; with none after the comma, one edit takes it along.
                let mut from = content_end(text, comma + 1, offset);
                let mut edits = Vec::new();
                if from == comma + 1 {
                    from = content_end(text, previous_end, comma);
                } else {
                    edits.push(TextEdit::new(comma, comma + 1, ""));
                }
                if from > previous_end && !after.at_line_end {
                    // What follows on the target's line must not end up in a line comment.
                    from = text[from..offset].find('\n').map_or(from, |at| from + at + 1);
                }
                edits.push(TextEdit::new(from, end, ""));
                edits
            }
        }
    } else if own_line {
        vec![whole_lines()]
    } else {
        vec![TextEdit::new(offset, end, "")]
    };
    apply(text, edits)
}

fn render(value: &Value, indent: &str, eol: &str) -> String {
    json::stringify_pretty(value, TAB_SIZE).replace('\n', &format!("{eol}{indent}"))
}

/// Adds a member (`key` set) to an object node, or an element to an array node before `index` (default: at the end), in the layout around it:
/// on a line of its own after the last member's line (whose same-line comment stays with it), or inline. Nothing else in the text moves.
fn insert_node(
    text: &str,
    path: &[Segment],
    container: &Node,
    key: Option<&str>,
    value: &Value,
    index: Option<usize>,
    raw: Option<&str>,
) -> rt::Result<String> {
    let children = container.children();
    let eol = eol_of(text);
    // `raw`: the value's own text from before (a turned-off entry put back), used as it was.
    let value_text = match raw {
        Some(raw) if same_value(raw, value)? => Some(raw),
        _ => None,
    };
    let member = |indent: &str, pretty: bool| {
        let mut out = key.map_or(String::new(), |key| format!("{}: ", json::quote(key)));
        match value_text {
            Some(text) => out.push_str(text),
            None if pretty => out.push_str(&render(value, indent, eol)),
            None => out.push_str(&json::stringify(value)),
        }
        out
    };
    let Some(last) = children.last() else {
        // `{}` / `[]`: jsonc-parser's own insert reformats only this empty container.
        let at = [path, &[key.map_or(Segment::Index(0), Segment::from)]].concat();
        let options = ModificationOptions { formatting_options: Some(FORMATTING), is_array_insertion: key.is_none(), ..Default::default() };
        return apply_edits(text, &modify(text, &at, Some(value), &options)?);
    };
    if let Some(next) = index.and_then(|index| children.get(index)) {
        let offset = start_of(text, next);
        let start = line_start(text, offset);
        let indent = &text[start..offset];
        let edit = if is_blank(indent) {
            TextEdit::new(start, start, format!("{indent}{},{eol}", member(indent, true)))
        } else {
            TextEdit::new(offset, offset, format!("{}, ", member("", false)))
        };
        return Ok(apply(text, vec![edit]));
    }
    let offset = start_of(text, last);
    let last_end = end_of(text, last);
    let indent = &text[line_start(text, offset)..offset];
    let after = scan_after(text, last_end);
    let edits = match after.comma {
        comma if is_blank(indent) && after.at_line_end => {
            let mut content = format!("{eol}{indent}{}", member(indent, true));
            if comma.is_some() {
                content.push(',');
            }
            let mut edits = vec![TextEdit::new(after.rest_end, after.rest_end, content)];
            if comma.is_none() {
                edits.push(TextEdit::new(last_end, last_end, ","));
            }
            edits
        }
        Some(comma) => vec![TextEdit::new(comma + 1, comma + 1, format!(" {},", member("", false)))],
        None => vec![TextEdit::new(last_end, last_end, format!(", {}", member("", false)))],
    };
    Ok(apply(text, edits))
}

/// Sets (or, with `None`, removes) the value at `path`, creating missing parent objects. Only the edited region changes: an existing value is
/// replaced in place, a new member goes after the last one in the same layout, a removed member takes only its own line(s). A path through a
/// key that is set twice is refused (409 `CONFIG_UNREADABLE`).
pub fn set_jsonc(text: &str, path: &[Segment], value: Option<&Value>) -> rt::Result<String> {
    let root = tree_of(text)?;
    assert_no_duplicate_on_path(&root, path)?;
    let node = find_node_at_location(&root, path);
    let replace = |value: &Value| {
        let options = ModificationOptions { formatting_options: Some(FORMATTING), ..Default::default() };
        apply_edits(text, &modify(text, path, Some(value), &options)?)
    };
    let Some(value) = value else {
        return Ok(match node {
            Some(node) if !path.is_empty() => {
                let property = node.parent().filter(|parent| parent.node_type() == NodeType::Property);
                remove_node(text, &property.unwrap_or(node))
            }
            _ => text.to_owned(),
        });
    };
    if node.is_some() {
        return replace(value);
    }
    // The deepest ancestor that exists gets the missing part as one new member.
    for depth in (0..path.len()).rev() {
        let (parent_path, missing) = path.split_at(depth);
        let Some(parent) = find_node_at_location(&root, parent_path) else { continue };
        let Some((Segment::Key(key), rest)) = missing.split_first() else { break };
        if parent.node_type() != NodeType::Object || rest.iter().any(|segment| segment.as_key().is_none()) {
            break;
        }
        let nested = rest
            .iter()
            .rev()
            .filter_map(Segment::as_key)
            .fold(value.clone(), |nested, segment| Value::Object([(segment.to_owned(), nested)].into_iter().collect()));
        return insert_node(text, parent_path, &parent, Some(key), &nested, None, None);
    }
    replace(value)
}

/// Inserts `value` into the array at `path` before `index` (`index` = length appends); creates the array if missing. `raw` is the value's
/// former text, reused when it still reads as `value`.
pub fn insert_jsonc_array_item(text: &str, path: &[Segment], index: usize, value: &Value, raw: Option<&str>) -> rt::Result<String> {
    let root = tree_of(text)?;
    assert_no_duplicate_on_path(&root, path)?;
    match find_node_at_location(&root, path) {
        None => set_jsonc(text, path, Some(&Value::Array(vec![value.clone()]))),
        Some(array) if array.node_type() == NodeType::Array => insert_node(text, path, &array, None, value, Some(index), raw),
        Some(_) => Err(rt::Error::new(format!("{} is not a list", show_path(path)))),
    }
}

/// Adds `key` to the object at `path` before its `index`-th member (past the end appends); creates the object when missing. `raw` is the
/// value's former text, reused when it still reads as `value`. The key must not exist yet.
pub fn insert_jsonc_member(text: &str, path: &[Segment], key: &str, index: usize, value: &Value, raw: Option<&str>) -> rt::Result<String> {
    let root = tree_of(text)?;
    assert_no_duplicate_on_path(&root, path)?;
    match find_node_at_location(&root, path) {
        None => set_jsonc(text, &child_path(path, key), Some(value)),
        Some(object) if object.node_type() == NodeType::Object => insert_node(text, path, &object, Some(key), value, Some(index), raw),
        Some(_) => Err(rt::Error::new(format!("{} is not an object", show_path(path)))),
    }
}

/// The text of the value at `path` as it is written; `None` when there is none.
pub fn jsonc_value_text(text: &str, path: &[Segment]) -> rt::Result<Option<String>> {
    let node = find_node_at_location(&tree_of(text)?, path);
    Ok(node.map(|node| text[start_of(text, &node)..end_of(text, &node)].to_owned()))
}

/// `[...path, key]`.
fn child_path(path: &[Segment], key: &str) -> JSONPath {
    [path, &[key.into()]].concat()
}

fn same_value(raw: &str, value: &Value) -> rt::Result<bool> {
    let mut errors = Vec::new();
    let parsed = parse(raw, Some(&mut errors), PARSE_OPTIONS)?;
    Ok(errors.is_empty() && parsed.is_some_and(|parsed| deep_equal(&parsed, value)))
}

fn deep_equal(a: &Value, b: &Value) -> bool {
    stable_stringify(a) == stable_stringify(b)
}

/// Rewrites the object at `path` from `before` to `after` with the fewest edits: keys whose value did not change are not touched (their
/// comments survive), removed keys are deleted, changed keys are replaced, and nested objects on both sides are diffed the same way. New keys
/// are appended. Without a `before` object the whole value is set.
pub fn replace_jsonc_object(text: &str, path: &[Segment], before: Option<&JsonObject>, after: &JsonObject) -> rt::Result<String> {
    let Some(before) = before else {
        return set_jsonc(text, path, Some(&Value::Object(after.clone())));
    };
    let mut next = text.to_owned();
    for key in before.keys() {
        if !has_key(after, key) {
            next = set_jsonc(&next, &child_path(path, key), None)?;
        }
    }
    for (key, value) in after {
        let old = before.get(key);
        // `undefined` and `null` read the same to `stableStringify`: a new key that is `null` is not written.
        if deep_equal(old.unwrap_or(&Value::Null), value) {
            continue;
        }
        let at = child_path(path, key);
        next = match (old, value) {
            (Some(Value::Object(old)), Value::Object(value)) => replace_jsonc_object(&next, &at, Some(old), value)?,
            _ => set_jsonc(&next, &at, Some(value))?,
        };
    }
    Ok(next)
}

#[cfg(test)]
#[path = "jsonc_test.rs"]
mod jsonc_test;
