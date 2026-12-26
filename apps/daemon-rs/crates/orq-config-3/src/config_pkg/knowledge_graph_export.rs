//! Port of packages/config/src/knowledge-graph-export.ts
//!
//! The marker (`orquester-export.json`) of a graph file: one graph, complete, as a `.zip` another Orquester imports as a new graph.
//!
//! **Any change to the meaning of the file's contents must bump `KNOWLEDGE_GRAPH_EXPORT_VERSION`:** an import refuses a file of a
//! higher version instead of guessing at it.
use super::knowledge_graphs::KNOWLEDGE_GRAPH_LINEAGE_ID_PATTERN;
use super::sessions::or_absent;
use rt::json::{self, Value};
use serde::{Deserialize, Serialize};
use serde_json::json;
use zod::{Schema, z};

type Map = json::Map<String, Value>;

pub const KNOWLEDGE_GRAPH_EXPORT_FORMAT: &str = "orquester-knowledge-graph";
pub const KNOWLEDGE_GRAPH_EXPORT_VERSION: i64 = 1;
/// The marker's name at the top of the zip (the Agent Profile export's, with another `format`).
pub const KNOWLEDGE_GRAPH_EXPORT_MARKER_FILE: &str = "orquester-export.json";

fn count() -> Schema {
    z::number().int().nonnegative().catch(0)
}

zod::schema! {
    pub static KNOWLEDGE_GRAPH_EXPORT_MARKER_SCHEMA = z::object([
        ("format", z::literal(KNOWLEDGE_GRAPH_EXPORT_FORMAT)),
        ("version", z::literal(KNOWLEDGE_GRAPH_EXPORT_VERSION)),
        ("exportedAt", z::string().catch("")),
        (
            "graph",
            z::object([
                ("name", z::string()),
                ("description", z::string().catch("")),
                ("subject", z::string().catch("")),
                ("prompts", z::string().catch("")),
                ("lineageId", or_absent(z::string().regex(&KNOWLEDGE_GRAPH_LINEAGE_ID_PATTERN))),
                ("sourceLineageId", or_absent(z::string().regex(&KNOWLEDGE_GRAPH_LINEAGE_ID_PATTERN))),
            ])
            .passthrough(),
        ),
        (
            "counts",
            z::object([("entries", count()), ("collections", count()), ("concepts", count())])
                .passthrough()
                .catch(json!({ "entries": 0, "collections": 0, "concepts": 0 })),
        ),
        (
            "mykg",
            z::object([("version", z::string().nullable().catch(Value::Null)), ("session", z::string().nullable().catch(Value::Null))])
                .passthrough()
                .catch(json!({ "version": null, "session": null })),
        ),
    ])
    .passthrough();
}

/// `KnowledgeGraphExportMarker["graph"]`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeGraphExportGraph {
    pub name: String,
    pub description: String,
    pub subject: String,
    /// A graph record's `prompts`, as the graph was linked where it came from.
    pub prompts: String,
    /// The exporting graph's lineage id: a copy of it is updated by its files. Absent from files exported before updates.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lineage_id: Option<String>,
    /// When the exporting graph is itself a copy: the lineage id of its source. A copy's file is never taken for an update of a copy
    /// matched by its documents alone. Absent: an original, or before updates.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_lineage_id: Option<String>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// `KnowledgeGraphExportMarker["counts"]`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeGraphExportCounts {
    #[serde(with = "rt::serde_ext::int")]
    pub entries: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub collections: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub concepts: i64,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// `KnowledgeGraphExportMarker["mykg"]`; both `None`: never linked.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeGraphExportMykg {
    /// The myKG that wrote the concept graph, when known.
    pub version: Option<String>,
    /// The session the concept graph is in.
    pub session: Option<String>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// `orquester-export.json`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeGraphExportMarker {
    /// Always `KNOWLEDGE_GRAPH_EXPORT_FORMAT`.
    pub format: String,
    /// Always `KNOWLEDGE_GRAPH_EXPORT_VERSION`.
    #[serde(with = "rt::serde_ext::int")]
    pub version: i64,
    pub exported_at: String,
    pub graph: KnowledgeGraphExportGraph,
    /// What the file holds, for the import's notice; never trusted over the files themselves.
    pub counts: KnowledgeGraphExportCounts,
    pub mykg: KnowledgeGraphExportMykg,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// What `read_knowledge_graph_export_marker` gives.
#[derive(Clone, Debug, PartialEq)]
pub enum KnowledgeGraphExportMarkerRead {
    Marker { marker: KnowledgeGraphExportMarker },
    /// A graph file of a later format version: a newer Orquester wrote it.
    Newer { version: i64 },
    /// Not a graph file's marker (another export's, or no marker at all).
    Foreign,
}

/// Reads a marker's JSON.
pub fn read_knowledge_graph_export_marker(raw: &Value) -> KnowledgeGraphExportMarkerRead {
    if json::get_str(raw, &["format"]) != Some(KNOWLEDGE_GRAPH_EXPORT_FORMAT) {
        return KnowledgeGraphExportMarkerRead::Foreign;
    }
    if let Some(version) = json::get_int(raw, &["version"]).filter(|version| *version > KNOWLEDGE_GRAPH_EXPORT_VERSION) {
        return KnowledgeGraphExportMarkerRead::Newer { version };
    }
    match KNOWLEDGE_GRAPH_EXPORT_MARKER_SCHEMA.safe_parse_as(raw) {
        Ok(marker) => KnowledgeGraphExportMarkerRead::Marker { marker },
        Err(_) => KnowledgeGraphExportMarkerRead::Foreign,
    }
}
