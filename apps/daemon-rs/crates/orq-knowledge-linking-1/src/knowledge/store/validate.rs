//! Port of apps/daemon/src/knowledge/store/validate.ts
//!
//! The limits of an entry's and a collection's fields. Every refusal is a `KnowledgeError`; `where_` names the item in its message. Lengths are
//! in UTF-16 units.
use rt::Result;

pub const KNOWLEDGE_KIND_MAX: usize = 40;
pub const KNOWLEDGE_AUTHOR_MAX: usize = 120;
pub const KNOWLEDGE_HANDLE_MAX: usize = 64;
pub const KNOWLEDGE_URL_MAX: usize = 2_048;
/// A derived title (no title given) is the body's first line, cut to this.
const DERIVED_TITLE_MAX: usize = 80;

/// The body as stored: verbatim except a BOM and trailing whitespace; refuses empty and oversized.
pub fn check_body(body: &str, where_: &str) -> Result<String> {
    todo!()
}

/// The title on one line; refuses empty and too long.
pub fn check_title(title: &str, where_: &str) -> Result<String> {
    todo!()
}

/// A title from the body's first meaningful line (Markdown markers dropped).
pub fn derive_title(body: &str) -> String {
    todo!()
}

/// The kind on one line; "note" when absent or empty.
pub fn check_kind(kind: Option<&str>, where_: &str) -> Result<String> {
    todo!()
}

/// The author on one line; `None` when absent, null or empty.
pub fn check_author(author: Option<&str>, where_: &str) -> Result<Option<String>> {
    todo!()
}

/// Without the "@"; no whitespace.
pub fn check_handle(handle: Option<&str>, where_: &str) -> Result<Option<String>> {
    todo!()
}

/// An http(s) URL as given, trimmed.
pub fn check_url(url: Option<&str>, where_: &str) -> Result<Option<String>> {
    todo!()
}

/// An ISO date (`2026-10-11`) or date-time.
pub fn check_posted_at(posted_at: Option<&str>, where_: &str) -> Result<Option<String>> {
    todo!()
}

/// The collection's name on one line; refuses empty, too long and the reserved names.
pub fn check_collection_name(name: &str) -> Result<String> {
    todo!()
}

/// The description on one line; "" when absent.
pub fn check_collection_description(description: Option<&str>) -> Result<String> {
    todo!()
}
