//! Port of packages/config/src/knowledge-cluster-labels.ts
//!
//! `cluster-labels.json`: topic names an LLM gave the similarity graph's clusters. One record per cluster asked about: the member
//! set it was named from and the label. A record is reused for a cluster whose members are mostly the same.
//!
//! A record this build cannot read is kept verbatim and written back; unknown top-level keys too. A file of a newer version is
//! read for what this build knows and never written. Anything that is not an object reads as empty. Any change to an existing
//! field's TYPE or MEANING must bump the file `version`.
use rt::json::{self, Value};
use serde::{Deserialize, Serialize};
use zod::z;

type Map = json::Map<String, Value>;

pub const KNOWLEDGE_CLUSTER_LABELS_VERSION: i64 = 1;

zod::schema! {
    pub static KNOWLEDGE_CLUSTER_LABEL_RECORD_SCHEMA = z::object([
        ("key", z::string().min(1)),
        ("members", z::array(z::string().min(1)).min(1)),
        ("label", z::string().min(1)),
        ("labeledAt", z::string().catch("")),
    ])
    .passthrough();
}

/// One named cluster.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeClusterLabelRecord {
    /// A hash of the sorted member ids (`members`).
    pub key: String,
    /// Entry ids the cluster had when it was named, sorted.
    pub members: Vec<String>,
    pub label: String,
    pub labeled_at: String,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// A read `cluster-labels.json`. Not serialised as is: `serialize_knowledge_cluster_labels_file`.
#[derive(Clone, Debug, PartialEq)]
pub struct KnowledgeClusterLabelsFile {
    pub version: i64,
    pub labels: Vec<KnowledgeClusterLabelRecord>,
    /// Records this build could not read, written back as they were.
    pub unreadable: Vec<Value>,
    /// Unknown top-level keys, written back as they were.
    pub extra: Map,
    /// A newer build's file: read, never written.
    pub read_only: bool,
}

/// No labels.
pub fn empty_knowledge_cluster_labels_file() -> KnowledgeClusterLabelsFile {
    KnowledgeClusterLabelsFile { version: KNOWLEDGE_CLUSTER_LABELS_VERSION, labels: vec![], unreadable: vec![], extra: Map::new(), read_only: false }
}

/// Reads a `cluster-labels.json` value; anything that is not an object reads as an empty file. A key's first readable record wins.
pub fn read_knowledge_cluster_labels_file(value: &Value) -> KnowledgeClusterLabelsFile {
    todo!()
}

/// The file as written, with its final newline.
pub fn serialize_knowledge_cluster_labels_file(file: &KnowledgeClusterLabelsFile) -> String {
    todo!()
}
