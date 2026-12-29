//! Port of packages/config/src/knowledge-graphs.ts
//!
//! The Knowledge Graph plugin's graphs: several independent knowledge bases side by side. Each graph's directory holds its own
//! record, `graph.json` (`knowledge_graph_record_path`), so there is no central list to lose. `orq-api-4`'s `knowledge.rs`
//! re-exports the id format and the root graph's id.
//!
//! A field a newer build added survives this build's rewrite. A record this build cannot read is an error: the daemon moves the file
//! aside and brings the graph back private (it fails closed) rather than writing over it. Any change to an existing field's TYPE or
//! MEANING must bump the record `version`.
use orq_config_1::config_pkg::records::first_problem;
use super::sessions::or_absent;
use rt::json::{self, Value};
use rt::{Error, Regex, re};
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;
use zod::{DatetimeOptions, Schema, z};

type Map = json::Map<String, Value>;

/// `kg_` + 10 lowercase characters (minted as base32, read as any lowercase alphanumeric). Also the graph's directory name.
pub static KNOWLEDGE_GRAPH_ID_PATTERN: LazyLock<Regex> = LazyLock::new(|| re!(r"^kg_[a-z0-9]{10}$").clone());

/// The root graph: the knowledge base from before graphs existed, whose files are the plugin directory itself. A fixed id, so it
/// never changes even when its record is lost. Never minted: base32 has no `0`.
pub const KNOWLEDGE_ROOT_GRAPH_ID: &str = "kg_root000000";

/// A graph's lineage id (`kl_` + 16 lowercase characters): see the record's `lineage_id`.
pub static KNOWLEDGE_GRAPH_LINEAGE_ID_PATTERN: LazyLock<Regex> = LazyLock::new(|| re!(r"^kl_[a-z0-9]{16}$").clone());

/// `prompts` of a graph record: the prompts written for the first knowledge base (the root graph's).
pub const KNOWLEDGE_GRAPH_ORIGINAL_PROMPTS: &str = "original";
/// `prompts` of a graph record: the subject-neutral prompts, with the graph's subject.
pub const KNOWLEDGE_GRAPH_NEUTRAL_PROMPTS: &str = "neutral";

/// Whether `value` is a graph id.
pub fn is_knowledge_graph_id(value: &str) -> bool {
    KNOWLEDGE_GRAPH_ID_PATTERN.test(value)
}

fn timestamp() -> Schema {
    z::string().datetime_with(DatetimeOptions { offset: true, ..Default::default() })
}

zod::schema! {
    /// Checks SHAPE, not the service's limits. `globalChats` that is not a boolean reads as false: a graph is never opened to chats
    /// without a profile by a value this build cannot read.
    pub static KNOWLEDGE_GRAPH_RECORD_SCHEMA = z::object([
        ("version", z::literal(1).default(1)),
        ("id", z::string().regex(&KNOWLEDGE_GRAPH_ID_PATTERN).message("not a graph id")),
        ("name", z::string().min(1)),
        ("description", z::string().catch("").default("")),
        ("globalChats", z::boolean().catch(false).default(false)),
        ("subject", z::string().catch("").default("")),
        ("prompts", or_absent(z::string())),
        ("lineageId", or_absent(z::string().regex(&KNOWLEDGE_GRAPH_LINEAGE_ID_PATTERN))),
        ("sourceLineageId", or_absent(z::string().regex(&KNOWLEDGE_GRAPH_LINEAGE_ID_PATTERN))),
        ("imported", or_absent(z::boolean())),
        ("createdAt", timestamp()),
        ("updatedAt", timestamp()),
        ("deletedAt", or_absent(timestamp())),
    ])
    .passthrough();
}

/// A graph's `graph.json`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct KnowledgeGraphRecordConfig {
    /// Always 1.
    #[serde(with = "rt::serde_ext::int")]
    pub version: i64,
    pub id: String,
    pub name: String,
    pub description: String,
    /// "Visible to chats without a profile".
    pub global_chats: bool,
    /// What the material is and what is worth modelling in it (the indexing prompts' subject).
    pub subject: String,
    /// The indexing prompts the graph is linked with, when its place does not say: an imported graph keeps the set it was built with.
    /// Absent: the root graph's are the original ones, every other graph's the subject-neutral ones. Kept as written; a value this
    /// build does not know reads as absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompts: Option<String>,
    /// The graph's lineage id: random, minted the first time the graph is exported or imported, never changed. A graph file carries it;
    /// a copy names its source by it. Absent: never exported nor imported.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lineage_id: Option<String>,
    /// A copy: the lineage id of the graph it was imported from (and last updated from).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_lineage_id: Option<String>,
    /// Made by an import (older imports are told by an explicit `prompts`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub imported: Option<bool>,
    pub created_at: String,
    pub updated_at: String,
    /// Set while the graph is being deleted: a daemon that finds it finishes the deletion.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deleted_at: Option<String>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
    /// Which keys were set on the record after it was made or read: they are written last.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(KnowledgeGraphRecordConfig);

/// The record in a graph's `graph.json`; an error when this build cannot read it.
pub fn parse_knowledge_graph_record(raw: &Value) -> rt::Result<KnowledgeGraphRecordConfig> {
    KNOWLEDGE_GRAPH_RECORD_SCHEMA
        .safe_parse_as(raw)
        .map_err(|error| Error::new(format!("Not a version-1 knowledge graph record ({})", first_problem(&error))))
}
