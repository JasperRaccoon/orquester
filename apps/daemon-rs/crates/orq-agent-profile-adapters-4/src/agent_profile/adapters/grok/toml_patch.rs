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
pub use ::toml_patch::{TomlTable, TomlValue};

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
    todo!()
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
    todo!()
}
