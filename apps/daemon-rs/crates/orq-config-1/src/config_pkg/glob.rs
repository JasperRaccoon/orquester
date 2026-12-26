//! Port of packages/config/src/glob.ts
//!
//! A linear-time glob matcher for the file browser's search include/exclude fields. No regex is ever built from user
//! input (ReDoS): a bounded two-pointer match with explicit caps.
//!
//! Supported: `*` (any run except `/`), `?` (one char except `/`), `**` (whole segments only), one level of `{a,b}`.
//! No `[]` classes.
use rt::ErrorClass;
use serde_json::{Map, Value};
use std::borrow::Cow;

/// Thrown when a glob field or term is malformed or exceeds a safety cap.
#[derive(Clone, Debug, PartialEq)]
pub struct GlobError {
    pub message: String,
    /// The offending term, or the raw field for field-level errors.
    pub pattern: String,
}
impl GlobError {
    /// `new GlobError(message, pattern)`.
    pub fn new(message: impl Into<String>, pattern: impl Into<String>) -> Self {
        Self { message: message.into(), pattern: pattern.into() }
    }
}
impl ErrorClass for GlobError {
    fn name(&self) -> Cow<'static, str> {
        "GlobError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn props(&self) -> Map<String, Value> {
        Map::from_iter([("pattern".to_string(), Value::from(self.pattern.as_str()))])
    }
}

/// One `/`-separated part of a compiled pattern. Opaque: only this module reads it.
#[derive(Clone, Debug, PartialEq)]
pub struct GlobSegment {
    doublestar: bool,
    /// Code points of the segment, for the wildcard two-pointer. Empty for `**`.
    chars: Vec<char>,
    /// The segment itself when it has no `*` or `?`: compared directly.
    literal: Option<String>,
}

crate::string_enum! {
    /// Which of the two search fields a text came from.
    pub enum GlobField {
        Include = "include",
        Exclude = "exclude",
    }
}

/// One compiled term.
#[derive(Clone, Debug, PartialEq)]
pub struct CompiledPattern {
    /// The normalized pattern string this compiled from (diagnostics, ripgrep's `-g`).
    pub source: String,
    /// The term had a leading `/`, which `source` drops: a consumer that hands `source` to another engine must put it
    /// back, or the glob would match the basename at any depth.
    pub anchored: bool,
    pub segments: Vec<GlobSegment>,
    /// The RAW field this pattern was parsed from, whatever bucket it landed in (`!term` in an include field lands in
    /// `exclude` and keeps `Include`).
    pub field: Option<GlobField>,
}

/// A parsed include/exclude field. A file passes iff (`include` is empty OR it matches at least one include) AND it
/// matches no exclude. These are buckets, not fields: parsing one field can fill both.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CompiledGlobList {
    pub include: Vec<CompiledPattern>,
    pub exclude: Vec<CompiledPattern>,
}

const MAX_FIELD_CHARS: usize = 1024;
const MAX_TERM_CHARS: usize = 256;
const MAX_TERMS: usize = 64;
const MAX_EXPANDED: usize = 128;

/// Parses a raw comma-separated field; a `GlobError` on malformed input or a passed cap. In an include field a leading
/// `!` moves the term to the exclude bucket; in an exclude field it is stripped.
pub fn parse_glob_list(raw: &str, kind: GlobField) -> rt::Result<CompiledGlobList> {
    todo!()
}

/// Merges several parsed lists into one, in order.
pub fn merge_glob_lists(lists: impl IntoIterator<Item = CompiledGlobList>) -> CompiledGlobList {
    todo!()
}

/// Whether a relative path (forward slashes, no leading `/`) passes a parsed list.
pub fn matches_glob_list(list: &CompiledGlobList, rel_path: &str) -> bool {
    todo!()
}
