//! Port of packages/config/src/knowledge-graph-baseline.ts
//!
//! The baseline of a copied graph: what an imported graph received from its source the last time (the import, or the last update).
//! One file in the copy's own directory (`knowledge_graph_baseline_path`), never exported. A file this build cannot read is an
//! error: the copy is then treated as one without a baseline, never rewritten from a guess.
use super::auth_sessions::first_problem;
use indexmap::IndexMap;
use rt::Error;
use rt::json::{self, Value};
use serde::{Deserialize, Serialize};
use serde_json::json;
use zod::z;

type Map = json::Map<String, Value>;

pub const KNOWLEDGE_GRAPH_BASELINE_FILE: &str = "origin.json";
pub const KNOWLEDGE_GRAPH_BASELINE_VERSION: i64 = 1;

zod::schema! {
    pub static KNOWLEDGE_GRAPH_BASELINE_SCHEMA = z::object([
        ("version", z::literal(KNOWLEDGE_GRAPH_BASELINE_VERSION)),
        ("sourceLineageId", z::string().nullable().catch(Value::Null)),
        ("exportedAt", z::string().catch("")),
        ("receivedAt", z::string()),
        ("collections", z::record_of(z::string()).catch(json!({}))),
        ("entries", z::record_of(z::string())),
    ])
    .passthrough();
}

/// A copy's `origin.json`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeGraphBaselineRecord {
    /// Always 1.
    #[serde(with = "rt::serde_ext::int")]
    pub version: i64,
    /// The source's lineage id; `None` when the file it came from had none (exported before updates).
    pub source_lineage_id: Option<String>,
    /// The `exportedAt` of the file last received (ISO), or "" when the file had none.
    pub exported_at: String,
    /// When this copy last received a file (the import or the update).
    pub received_at: String,
    /// The source's collection id → this copy's collection id, for every collection the file had.
    pub collections: IndexMap<String, String>,
    /// Entry id → its fingerprint as received (`fingerprint_knowledge_entry` in the daemon), for every entry the file had.
    pub entries: IndexMap<String, String>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// The baseline; an error when this build cannot read it.
pub fn parse_knowledge_graph_baseline(raw: &Value) -> rt::Result<KnowledgeGraphBaselineRecord> {
    KNOWLEDGE_GRAPH_BASELINE_SCHEMA
        .safe_parse_as(raw)
        .map_err(|error| Error::new(format!("Not a version-{KNOWLEDGE_GRAPH_BASELINE_VERSION} graph baseline ({})", first_problem(&error))))
}

/// The file as written, with its final newline.
pub fn serialize_knowledge_graph_baseline(record: &KnowledgeGraphBaselineRecord) -> String {
    format!("{}\n", json::stringify_pretty(record, 2))
}
