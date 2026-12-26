//! Port of packages/config/src/knowledge-store.ts
//!
//! The Knowledge Graph plugin's persisted records: `collections.json` (`{ version: 1, collections: [...] }`, a tolerant store) and
//! `entries/<entryId>.md` (one file per entry, its YAML frontmatter validated by `KNOWLEDGE_ENTRY_FRONTMATTER_SCHEMA`). The id formats
//! and the colour palette are MIRRORED from `packages/api/src/knowledge.ts`; keep them in step.
//!
//! A field a newer build added survives this build's rewrite; a collection this build cannot read is kept VERBATIM in `rejected`; a bad
//! outer shape is an error, so the daemon moves the file aside. A bare array is read as version 1. Any change to an existing field's
//! TYPE or MEANING must bump the file `version`.
use super::auth_sessions::{first_problem, read_records, with_unread, without_keys};
use rt::json::{self, Value};
use rt::{Error, Regex, re, str16, string_enum};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::LazyLock;
use zod::{DatetimeOptions, Schema, Val, z};

type Map = json::Map<String, Value>;

/// `ke_` + 12 lowercase characters. The daemon mints base32 (`a-z2-7`); any lowercase alphanumeric is read. Also the entry's file
/// stem.
pub static KNOWLEDGE_ENTRY_ID_PATTERN: LazyLock<Regex> = LazyLock::new(|| re!(r"^ke_[a-z0-9]{12}$").clone());
/// `kc_` + 10 lowercase characters (minted as base32, read as any lowercase alphanumeric).
pub static KNOWLEDGE_COLLECTION_ID_PATTERN: LazyLock<Regex> = LazyLock::new(|| re!(r"^kc_[a-z0-9]{10}$").clone());
/// sha256 hex of an entry's normalized body.
pub static KNOWLEDGE_CONTENT_HASH_PATTERN: LazyLock<Regex> = LazyLock::new(|| re!(r"^[0-9a-f]{64}$").clone());

/// Mirrors `KNOWLEDGE_COLORS` in @orquester/api.
pub const KNOWLEDGE_COLOR_KEYS: &[&str] = &["chart-1", "chart-2", "chart-3", "chart-4", "chart-5", "chart-6"];

/// Whether a stored collection colour is one of this build's palette keys.
pub fn is_knowledge_color_key(value: &str) -> bool {
    KNOWLEDGE_COLOR_KEYS.contains(&value)
}

/// Whether `value` is an entry id.
pub fn is_knowledge_entry_id(value: &str) -> bool {
    KNOWLEDGE_ENTRY_ID_PATTERN.test(value)
}

fn timestamp() -> Schema {
    z::string().datetime_with(DatetimeOptions { offset: true, ..Default::default() })
}
/// A non-empty text, or null for anything else allowed (absent, null, "").
fn nullable_text() -> Schema {
    z::union([z::string(), z::null()]).optional().transform(|v| if v.str().is_empty() { Value::Null.into() } else { v })
}
/// The object the contract describes, or a bare session id (the spec's sketch); null: the user. `by` is any non-empty string: a value this
/// build does not know still reads.
fn saved_from() -> Schema {
    z::union([
        z::object([("by", z::string().min(1)), ("sessionId", z::string().min(1).optional())]).passthrough(),
        z::string().min(1).transform(|session_id| json!({ "by": "agent", "sessionId": session_id.str() })),
        z::null().transform(|_| json!({ "by": "user" })),
    ])
}

zod::schema! {
    /// Checks SHAPE, not the service's limits. `color` is any non-empty string: a palette key this build does not know is kept as stored;
    /// a missing or non-string colour reads as `chart-1`.
    pub static KNOWLEDGE_COLLECTION_RECORD_SCHEMA = z::object([
        ("id", z::string().regex(&KNOWLEDGE_COLLECTION_ID_PATTERN).message("not a collection id")),
        ("name", z::string().min(1)),
        ("description", z::string().default("")),
        ("color", z::string().min(1).catch("chart-1")),
        ("createdAt", timestamp()),
        ("updatedAt", timestamp()),
    ])
    .passthrough();

    /// One entry file's frontmatter. Unknown keys pass through. An unknown `linkState` (a newer build's) reads as `pending`, which at worst
    /// re-links the entry.
    pub static KNOWLEDGE_ENTRY_FRONTMATTER_SCHEMA = z::object([
        ("id", z::string().regex(&KNOWLEDGE_ENTRY_ID_PATTERN).message("not an entry id")),
        ("title", z::string()),
        ("kind", z::string().min(1).catch("note")),
        ("author", nullable_text()),
        ("handle", nullable_text()),
        ("url", nullable_text()),
        ("postedAt", nullable_text()),
        ("savedAt", timestamp()),
        ("updatedAt", timestamp().optional()),
        (
            "savedFrom",
            saved_from().optional().transform(|v| if v.is_nullish() { json!({ "by": "user" }).into() } else { v }),
        ),
        ("collections", z::array(z::string().min(1)).default(json!([]))),
        ("contentHash", z::string().regex(&KNOWLEDGE_CONTENT_HASH_PATTERN).message("not a content hash")),
        ("linkState", z::enum_(["pending", "linked", "failed"]).catch("pending").default("pending")),
    ])
    .passthrough();
}

zod::schema! {
    static KNOWLEDGE_COLLECTIONS_OUTER_SCHEMA =
        z::object([("version", z::literal(1).default(1)), ("collections", z::array(z::unknown()).default(json!([])))]);
}

/// One stored collection.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeCollectionRecordConfig {
    pub id: String,
    pub name: String,
    pub description: String,
    pub color: String,
    pub created_at: String,
    pub updated_at: String,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// A read `collections.json`. Not serialised as is: `serialize_knowledge_collections_file`.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct KnowledgeCollectionsFile {
    /// Always 1.
    pub version: i64,
    pub collections: Vec<KnowledgeCollectionRecordConfig>,
    /// The `collections` entries not in `collections`, exactly as found, in file order.
    pub rejected: Vec<Value>,
    /// Every top-level key but `version` and `collections`, exactly as found.
    pub extra: Map,
}

/// Entry-wise tolerant (a repeated id, or a name that differs only in case or outer blanks, is set aside); a bad outer shape (a `version`
/// other than 1 included) is an error.
pub fn parse_knowledge_collections_config(raw: &Value) -> rt::Result<KnowledgeCollectionsFile> {
    let source = if raw.is_array() { Cow::Owned(json!({ "version": 1, "collections": raw })) } else { Cow::Borrowed(raw) };
    let outer = KNOWLEDGE_COLLECTIONS_OUTER_SCHEMA
        .safe_parse(source.as_ref())
        .map_err(|error| Error::new(format!("Not a version-1 knowledge collections file ({})", first_problem(&error))))?;
    let mut ids = HashSet::new();
    let mut names = HashSet::new();
    let (collections, rejected) =
        read_records(outer.get("collections"), &KNOWLEDGE_COLLECTION_RECORD_SCHEMA, |collection: &KnowledgeCollectionRecordConfig| {
            let name = str16::trim(&collection.name).to_lowercase();
            let fresh = !ids.contains(&collection.id) && !names.contains(&name);
            if fresh {
                ids.insert(collection.id.clone());
                names.insert(name);
            }
            fresh
        });
    let extra = source.as_object().map(|record| without_keys(record, &["version", "collections"])).unwrap_or_default();
    Ok(KnowledgeCollectionsFile { version: 1, collections, rejected, extra })
}

/// The file as written: the collections, then the records this build could not read and the unknown keys, verbatim.
pub fn serialize_knowledge_collections_file(file: &KnowledgeCollectionsFile) -> Map {
    let mut out = Map::from_iter([("version".to_owned(), 1.into()), ("collections".to_owned(), with_unread(&file.collections, &file.rejected))]);
    out.extend(file.extra.clone());
    json::order_keys(&mut out);
    out
}

string_enum! {
    /// `KnowledgeEntryFrontmatterConfig["linkState"]`.
    #[derive(Default)]
    pub enum KnowledgeEntryLinkState {
        #[default]
        Pending = "pending",
        Linked = "linked",
        Failed = "failed",
    }
}

/// `KnowledgeEntryFrontmatterConfig["savedFrom"]`: who saved the entry (`user`, `agent`, or a newer build's value).
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeEntrySavedFrom {
    pub by: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// One entry file's frontmatter (the output of `KNOWLEDGE_ENTRY_FRONTMATTER_SCHEMA`).
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeEntryFrontmatterConfig {
    pub id: String,
    pub title: String,
    pub kind: String,
    pub author: Option<String>,
    pub handle: Option<String>,
    pub url: Option<String>,
    pub posted_at: Option<String>,
    pub saved_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    pub saved_from: KnowledgeEntrySavedFrom,
    pub collections: Vec<String>,
    pub content_hash: String,
    pub link_state: KnowledgeEntryLinkState,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// The linking-context version the entry was last linked with. Optional, and kept with the entry's other extra keys; read it with
/// `read_knowledge_link_context`.
pub const KNOWLEDGE_ENTRY_LINK_CONTEXT_KEY: &str = "linkContext";

/// The entry's linking-context version; `None` for a file without it, or with a value that is not a non-negative integer (linked before
/// neighbour context existed).
pub fn read_knowledge_link_context(extra: &Map) -> Option<i64> {
    json::int(extra.get(KNOWLEDGE_ENTRY_LINK_CONTEXT_KEY)?).filter(|version| *version >= 0)
}

/// The frontmatter keys this build understands (every other key is preserved verbatim).
pub const KNOWLEDGE_ENTRY_FRONTMATTER_KEYS: &[&str] = &[
    "id",
    "title",
    "kind",
    "author",
    "handle",
    "url",
    "postedAt",
    "savedAt",
    "updatedAt",
    "savedFrom",
    "collections",
    "contentHash",
    "linkState",
];

#[cfg(test)]
#[path = "knowledge_store_test.rs"]
mod knowledge_store_test;
