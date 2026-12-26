//! Port of apps/daemon/src/knowledge/store/entry-file.ts
use orq_api_5::api_pkg::KnowledgeEntryMeta;
use rt::Result;
use serde_json::{Map, Value};

/// `entries/<entryId>.md`: `---`, the YAML frontmatter, `---`, then the verbatim body. The frontmatter is a flat mapping (spec "Storage");
/// unknown keys are returned in `extra` and written back after the known ones.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ParsedEntryFile {
    pub meta: KnowledgeEntryMeta,
    /// What this build cannot carry in `meta`, verbatim: the frontmatter keys it does not know and, under `savedFrom`, the `savedFrom`
    /// mapping as found when it holds keys this build does not know or a `by` it does not know (a newer build's). Both are written back on
    /// every rewrite.
    pub extra: Map<String, Value>,
    pub body: String,
}

/// The file's text.
pub fn serialize_entry_file(meta: &KnowledgeEntryMeta, extra: &Map<String, Value>, body: &str) -> String {
    todo!()
}

/// Strict: the file must open with a frontmatter block that is one YAML mapping the schema accepts, and whose `id` is `expected_id` (the
/// file stem). Fails with a short reason otherwise.
pub fn parse_entry_file(text: &str, expected_id: &str) -> Result<ParsedEntryFile> {
    todo!()
}

/// The myKG input copy: a plain header line, the title, the verbatim body. No collections, no frontmatter. Reads `meta`'s `author`, `handle`,
/// `kind`, `posted_at` and `title`.
pub fn render_mykg_input(meta: &KnowledgeEntryMeta, body: &str) -> String {
    todo!()
}
