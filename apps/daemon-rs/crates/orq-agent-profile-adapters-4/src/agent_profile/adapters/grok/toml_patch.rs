//! Port of apps/daemon/src/agent-profile/adapters/grok/toml-patch.ts
//!
//! Grok's `config.toml`: comment-preserving edits (spec §4.1 `toml-patch.ts`).
//!
//! Grok's own CLI rewrites the whole file when it writes (`grok mcp disable`, `grok plugin disable`, … drop every comment and turn inline
//! tables into sub-tables: observed with 1.0.34), so the adapter makes its own edits here:
//!
//! - a value that already exists is changed, and a key or table is deleted, through the `toml-patch` library's `patch()`: it keeps
//!   comments, whitespace, indentation and the array layout (verified on a copy of this host's `~/.grok/config.toml`: the indented
//!   `[[marketplace.sources]]`, the multi-line `[plugins] enabled` array and `[compat.claude]` survive);
//! - a NEW key or table is inserted by a targeted text edit, because the library places additions badly in two cases seen on that copy: a
//!   new key of an existing table lands after the comment lines that introduce the NEXT table, and a new `[mcp_servers.<name>]` becomes a
//!   root dotted key (`mcp_servers.x = {…}`) above `[cli]`. A new key goes right after the last key of its table (same indentation); a new
//!   table is appended at the end.
//!
//! Every edit is checked: the text it produces must parse to exactly the object the edit describes. A targeted insert that does not (a
//! parent defined inline or by dotted keys) falls back to the library; a library result that does not fails, and nothing is written.
//!
//! Inside `grok` this module hides the library crate of the same name: write `::toml_patch` for the library.
use ::toml_patch::{IntegersAsBigInt, NodeType, ParseOptions, parse_document, parse_with, patch, stringify};
pub use ::toml_patch::{TomlTable, TomlValue};
use orq_agent_profile_infra_2::agent_profile::infra::{hashable_toml, stable_stringify};
use rt::json::{self, Value};
use rt::str16;

/// One change to a document.
#[derive(Clone, Debug, PartialEq)]
pub enum TomlEdit {
    Set { path: Vec<String>, value: TomlValue },
    Delete { path: Vec<String> },
}
impl TomlEdit {
    /// `{ op: "set", path, value }`.
    pub fn set<S: AsRef<str>>(path: &[S], value: impl Into<TomlValue>) -> Self {
        Self::Set { path: owned(path), value: value.into() }
    }
    /// `{ op: "delete", path }`.
    pub fn delete<S: AsRef<str>>(path: &[S]) -> Self {
        Self::Delete { path: owned(path) }
    }
    /// `edit.path`.
    pub fn path(&self) -> &[String] {
        match self {
            Self::Set { path, .. } | Self::Delete { path } => path,
        }
    }
}

fn owned<S: AsRef<str>>(path: &[S]) -> Vec<String> {
    path.iter().map(|segment| segment.as_ref().to_owned()).collect()
}

/// The document's value, dates kept. Fails with an `Error` naming the problem when the text is not valid TOML. No bigints: an integer
/// beyond the safe range is a rounded number.
pub fn parse_toml(text: &str) -> rt::Result<TomlTable> {
    let mut parsed = parse_with(text, ParseOptions { integers_as_big_int: IntegersAsBigInt::Never, ..Default::default() })?;
    drop_proto(&mut parsed);
    Ok(parsed)
}

/// TS copies the library's null-prototype tables into ordinary objects, where setting `__proto__` makes no key.
fn drop_proto(table: &mut TomlTable) {
    fn visit(value: &mut TomlValue) {
        match value {
            TomlValue::Array(entries) => entries.iter_mut().for_each(visit),
            TomlValue::Table(table) => drop_proto(table),
            _ => {}
        }
    }
    table.remove("__proto__");
    table.iter_mut().for_each(|(_, entry)| visit(entry));
}

/// Whether `value` is a table: no array, date or scalar.
pub fn is_table(value: &TomlValue) -> bool {
    value.is_table()
}

/// The value at `path` (`doc` itself is not one: an empty path answers `None`), or `None` when any segment is missing or not a table.
pub fn get_toml_path<'a, S: AsRef<str>>(doc: &'a TomlTable, path: &[S]) -> Option<&'a TomlValue> {
    doc.get_path(path)
}

/// Applies `edits` in order to `text` and answers the new text. Setting a key creates missing parent tables; deleting a missing key is a
/// no-op; deleting a table removes its sub-tables and comments it owns. Fails when an edit cannot be expressed (a parent path that is not
/// a table) or when the result does not parse to the expected object.
pub fn edit_toml(text: &str, edits: &[TomlEdit]) -> rt::Result<String> {
    let mut current = text.to_owned();
    for edit in edits {
        let parsed = parse_toml(&current)?;
        let mut expected = parsed.clone();
        apply_edit(&mut expected, edit)?;
        let want = stable(&expected);
        if want == stable(&parsed) {
            continue;
        }
        let mut next = None;
        if let TomlEdit::Set { path, value } = edit
            && get_toml_path(&parsed, path).is_none()
        {
            next = insert_targeted(&current, path, value)?.filter(|inserted| matches(inserted, &want));
        }
        current = match next {
            Some(next) => next,
            None => {
                let mut patched = patch(&current, &expected)?;
                // Deleting the first root key (one this module put above the first table) leaves the blank line that separated them at the
                // very top.
                let opens_blank = rt::re!(r"^\r?\n");
                if opens_blank.test(&patched) && !opens_blank.test(&current) {
                    patched = rt::re!(r"^(?:\r?\n)+").replace(&patched, "");
                }
                if !matches(&patched, &want) {
                    return Err(rt::Error::new(format!("Editing {} did not produce the expected document.", edit.path().join("."))));
                }
                patched
            }
        };
    }
    Ok(current)
}

/// The table's text for comparing two documents.
fn stable(table: &TomlTable) -> String {
    stable_stringify(&Value::Object(table.iter().map(|(key, value)| (key.clone(), hashable_toml(value))).collect()))
}

fn matches(text: &str, want: &str) -> bool {
    parse_toml(text).is_ok_and(|parsed| stable(&parsed) == want)
}

fn apply_edit(doc: &mut TomlTable, edit: &TomlEdit) -> rt::Result<()> {
    let path = edit.path();
    let Some((key, parent_path)) = path.split_last() else {
        return Err(rt::Error::new("An edit needs a key."));
    };
    let mut parent = doc;
    for segment in parent_path {
        if !parent.contains_key(segment) {
            if matches!(edit, TomlEdit::Delete { .. }) {
                return Ok(());
            }
            parent.insert(segment, TomlTable::new());
        }
        parent = parent
            .get_mut(segment)
            .and_then(TomlValue::as_table_mut)
            .ok_or_else(|| rt::Error::new(format!("{}: {segment} is not a table.", path.join("."))))?;
    }
    match edit {
        TomlEdit::Delete { .. } => drop(parent.remove(key)),
        TomlEdit::Set { value, .. } => drop(parent.insert(key, value.clone())),
    }
    Ok(())
}

// Targeted inserts

/// A key segment as TOML writes it: bare when it can be, else a basic string.
fn render_toml_key(segment: &str) -> String {
    if rt::re!(r"^[A-Za-z0-9_-]+$").test(segment) { segment.to_owned() } else { json::quote(segment) }
}

/// `[a.b."c d"]`.
fn render_header(path: &[String]) -> String {
    format!("[{}]", path.iter().map(|segment| render_toml_key(segment)).collect::<Vec<_>>().join("."))
}

/// A value as the right-hand side of `key = …`, on one line (tables inline).
fn render_toml_value(value: &TomlValue) -> rt::Result<String> {
    let holder = TomlTable::from_iter([("t", TomlTable::from_iter([("v", value.clone())]))]);
    let text = stringify(&holder)?;
    let line = split_lines(&text).into_iter().find_map(|line| line.strip_prefix("v = "));
    line.map(str::to_owned).ok_or_else(|| rt::Error::new("The value cannot be written as TOML."))
}

fn render_line(key: &str, value: &TomlValue) -> rt::Result<String> {
    Ok(format!("{} = {}", render_toml_key(key), render_toml_value(value)?))
}

fn split_lines(text: &str) -> Vec<&str> {
    rt::re!(r"\r?\n").split(text)
}

/// The text with `path = value` inserted where a person would put it, or `None` when there is no obvious place (the caller then uses the
/// library).
fn insert_targeted(text: &str, path: &[String], value: &TomlValue) -> rt::Result<Option<String>> {
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let Some((key, parent_path)) = path.split_last() else { return Ok(None) };
    if let TomlValue::Table(table) = value {
        let mut block = vec![render_header(path)];
        for (key, entry) in table {
            block.push(render_line(key, entry)?);
        }
        return Ok(Some(append_block(text, &block, newline)));
    }
    let line = render_line(key, value)?;
    let lines = split_lines(text);
    let document = parse_document(text)?;
    let blocks = document.cst();
    if parent_path.is_empty() {
        return Ok(Some(match blocks.iter().rfind(|block| block.node_type() == NodeType::KeyValue) {
            Some(last) => {
                let loc = last.loc();
                insert_after_line(&lines, loc.end.line, format!("{}{line}", indent_of(&lines, loc.start.line)), newline)
            }
            None if text.is_empty() => format!("{line}{newline}"),
            None => format!("{line}{newline}{newline}{text}"),
        }));
    }
    let is_parent = |path: &[String]| path == parent_path;
    let table = blocks.iter().find(|block| block.node_type() == NodeType::Table && block.key_path().is_some_and(|path| is_parent(&path)));
    if let Some(table) = table {
        let anchor = table.items().into_iter().rfind(|item| item.node_type() == NodeType::KeyValue);
        let (indent_line, anchor_line) = match anchor {
            Some(anchor) => (anchor.loc().start.line, anchor.loc().end.line),
            None => (table.loc().start.line, table.loc().start.line),
        };
        return Ok(Some(insert_after_line(&lines, anchor_line, format!("{}{line}", indent_of(&lines, indent_line)), newline)));
    }
    if get_toml_path(&parse_toml(text)?, parent_path).is_none() {
        return Ok(Some(append_block(text, &[render_header(parent_path), line], newline)));
    }
    Ok(None)
}

/// Leading whitespace of the 1-based line `line_number`.
fn indent_of<'a>(lines: &[&'a str], line_number: i64) -> &'a str {
    let line = usize::try_from(line_number - 1).ok().and_then(|index| lines.get(index)).copied().unwrap_or("");
    &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
}

fn insert_after_line(lines: &[&str], line_number: i64, line: String, newline: &str) -> String {
    let mut next = lines.to_vec();
    next.insert(usize::try_from(line_number).unwrap_or(0).min(lines.len()), &line);
    next.join(newline)
}

/// `block` appended after one blank line (the text's final newline kept or added).
fn append_block(text: &str, block: &[String], newline: &str) -> String {
    let body = format!("{}{newline}", block.join(newline));
    if str16::trim(text).is_empty() {
        return body;
    }
    let trimmed = rt::re!(r"(?:\r?\n)+$").replace(text, "");
    format!("{trimmed}{newline}{newline}{body}")
}

#[cfg(test)]
#[path = "toml_patch_test.rs"]
mod toml_patch_test;
