//! Port of packages/config/src/knowledge-concept-summaries.ts
//!
//! `concept-summaries.json`: neutral summaries an LLM wrote of concepts with several entries. One record per concept: every entry
//! behind it when it was written with its content hash (a summary is written again only when its entries change), the entries the
//! writer was shown, the neutral text and each entry's own position.
//!
//! Tolerance as `cluster-labels.json`. Any change to an existing field's TYPE or MEANING must bump the file `version`.
use orq_config_1::config_pkg::records::{read_records, with_unread, without_keys};
use rt::json::{self, Value};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use zod::z;

type Map = json::Map<String, Value>;

pub const KNOWLEDGE_CONCEPT_SUMMARIES_VERSION: i64 = 1;

zod::schema! {
    pub static KNOWLEDGE_CONCEPT_SUMMARY_RECORD_SCHEMA = z::object([
        ("conceptId", z::string().min(1)),
        ("hash", z::string().min(1)),
        ("members", z::array(z::object([("id", z::string().min(1)), ("contentHash", z::string())]).passthrough()).min(1)),
        ("inputs", z::array(z::string().min(1))),
        ("attributed", z::array(z::string().min(1)).optional()),
        ("text", z::string().min(1)),
        ("positions", z::array(z::object([("entryId", z::string().min(1)), ("claim", z::string().min(1))]).passthrough())),
        ("writtenAt", z::string().catch("")),
    ])
    .passthrough();
}

/// `members[number]` of a concept or family record: an entry and its content hash.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeConceptMember {
    pub id: String,
    pub content_hash: String,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// `positions[number]` of a concept or family record: what one entry claims.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeConceptPosition {
    pub entry_id: String,
    pub claim: String,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// One concept's summary.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeConceptSummaryRecord {
    /// The concept (the graph's id after the merge overlay: a merge's kept concept).
    pub concept_id: String,
    /// A hash of `members` (ids and content hashes).
    pub hash: String,
    /// Every entry behind the concept when the summary was written, with its content hash.
    pub members: Vec<KnowledgeConceptMember>,
    /// The entries the writer was shown (a subset of `members`).
    pub inputs: Vec<String>,
    /// Of `inputs`, those an author's link put there rather than the graph. Absent: none (an older build).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attributed: Option<Vec<String>>,
    pub text: String,
    pub positions: Vec<KnowledgeConceptPosition>,
    pub written_at: String,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// A read `concept-summaries.json`. Not serialised as is: `serialize_knowledge_concept_summaries_file`.
#[derive(Clone, Debug, PartialEq)]
pub struct KnowledgeConceptSummariesFile {
    pub version: i64,
    pub summaries: Vec<KnowledgeConceptSummaryRecord>,
    /// Records this build could not read, written back as they were.
    pub unreadable: Vec<Value>,
    /// Unknown top-level keys, written back as they were.
    pub extra: Map,
    /// A newer build's file: read, never written.
    pub read_only: bool,
}

/// No summaries.
pub fn empty_knowledge_concept_summaries_file() -> KnowledgeConceptSummariesFile {
    KnowledgeConceptSummariesFile { version: KNOWLEDGE_CONCEPT_SUMMARIES_VERSION, summaries: vec![], unreadable: vec![], extra: Map::new(), read_only: false }
}

/// Reads a `concept-summaries.json` value; anything that is not an object reads as an empty file. A concept's first readable
/// record wins.
pub fn read_knowledge_concept_summaries_file(value: &Value) -> KnowledgeConceptSummariesFile {
    let Some(record) = value.as_object() else {
        return empty_knowledge_concept_summaries_file();
    };
    let version = record.get("version").and_then(json::int).unwrap_or(KNOWLEDGE_CONCEPT_SUMMARIES_VERSION);
    let mut seen = HashSet::new();
    let (summaries, unreadable) =
        read_records(record.get("summaries"), &KNOWLEDGE_CONCEPT_SUMMARY_RECORD_SCHEMA, |item: &KnowledgeConceptSummaryRecord| seen.insert(item.concept_id.clone()));
    KnowledgeConceptSummariesFile {
        version: version.max(KNOWLEDGE_CONCEPT_SUMMARIES_VERSION),
        summaries,
        unreadable,
        extra: without_keys(record, &["version", "summaries"]),
        read_only: version > KNOWLEDGE_CONCEPT_SUMMARIES_VERSION,
    }
}

/// The file as written, with its final newline.
pub fn serialize_knowledge_concept_summaries_file(file: &KnowledgeConceptSummariesFile) -> String {
    let mut out = Map::from_iter([("version".to_owned(), file.version.into()), ("summaries".to_owned(), with_unread(&file.summaries, &file.unreadable))]);
    out.extend(file.extra.clone());
    format!("{}\n", json::stringify_pretty(&out, 2))
}

#[cfg(test)]
#[path = "knowledge_concept_summaries_test.rs"]
mod knowledge_concept_summaries_test;
