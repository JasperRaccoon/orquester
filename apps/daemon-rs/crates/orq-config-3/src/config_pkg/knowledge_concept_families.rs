//! Port of packages/config/src/knowledge-concept-families.ts
//!
//! `concept-families.json`: the names and neutral summaries an LLM wrote of concept families. One record per family: its member
//! concepts, every entry its text was written from with its content hash (a family is named again only when it or its entries
//! change), the entries the writer was shown, the question it answers, the neutral text and each entry's own position.
//!
//! Tolerance as `concept-summaries.json`. Any change to an existing field's TYPE or MEANING must bump the file `version`.
pub use super::knowledge_concept_summaries::{KnowledgeConceptMember, KnowledgeConceptPosition};
use rt::json::{self, Value};
use serde::{Deserialize, Serialize};
use zod::z;

type Map = json::Map<String, Value>;

pub const KNOWLEDGE_CONCEPT_FAMILIES_VERSION: i64 = 1;

zod::schema! {
    pub static KNOWLEDGE_CONCEPT_FAMILY_RECORD_SCHEMA = z::object([
        ("familyId", z::string().min(1)),
        ("concepts", z::array(z::string().min(1)).min(2)),
        ("hash", z::string().min(1)),
        ("members", z::array(z::object([("id", z::string().min(1)), ("contentHash", z::string())]).passthrough()).min(1)),
        ("inputs", z::array(z::string().min(1))),
        ("attributed", z::array(z::string().min(1)).optional()),
        ("name", z::string().min(1)),
        ("text", z::string().min(1)),
        ("positions", z::array(z::object([("entryId", z::string().min(1)), ("claim", z::string().min(1))]).passthrough())),
        ("writtenAt", z::string().catch("")),
    ])
    .passthrough();
}

/// One concept family.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeConceptFamilyRecord {
    pub family_id: String,
    /// The member concepts when it was written (the graph's ids after the merge overlay).
    pub concepts: Vec<String>,
    /// A hash of `concepts` and `members`.
    pub hash: String,
    /// Every entry the text was written from (the members' entries, those attributed to them and the entries attributing them),
    /// with its content hash.
    pub members: Vec<KnowledgeConceptMember>,
    /// The entries the writer was shown (a subset of `members`).
    pub inputs: Vec<String>,
    /// Of `inputs`, those an author's link put there rather than the graph (absent: none).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attributed: Option<Vec<String>>,
    /// The question the members answer.
    pub name: String,
    pub text: String,
    pub positions: Vec<KnowledgeConceptPosition>,
    pub written_at: String,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// A read `concept-families.json`. Not serialised as is: `serialize_knowledge_concept_families_file`.
#[derive(Clone, Debug, PartialEq)]
pub struct KnowledgeConceptFamiliesFile {
    pub version: i64,
    pub families: Vec<KnowledgeConceptFamilyRecord>,
    /// Records this build could not read, written back as they were.
    pub unreadable: Vec<Value>,
    /// Unknown top-level keys, written back as they were.
    pub extra: Map,
    /// A newer build's file: read, never written.
    pub read_only: bool,
}

/// No families.
pub fn empty_knowledge_concept_families_file() -> KnowledgeConceptFamiliesFile {
    KnowledgeConceptFamiliesFile { version: KNOWLEDGE_CONCEPT_FAMILIES_VERSION, families: vec![], unreadable: vec![], extra: Map::new(), read_only: false }
}

/// Reads a `concept-families.json` value; anything that is not an object reads as an empty file. A family's first readable record
/// wins.
pub fn read_knowledge_concept_families_file(value: &Value) -> KnowledgeConceptFamiliesFile {
    todo!()
}

/// The file as written, with its final newline.
pub fn serialize_knowledge_concept_families_file(file: &KnowledgeConceptFamiliesFile) -> String {
    todo!()
}
