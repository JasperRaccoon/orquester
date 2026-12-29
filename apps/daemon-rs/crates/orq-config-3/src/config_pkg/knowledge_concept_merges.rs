//! Port of packages/config/src/knowledge-concept-merges.ts
//!
//! `concept-merges.json`: the Knowledge Graph plugin's automatic concept merges, a daemon-side overlay re-applied over myKG's graph
//! at every load, since myKG rewrites its own output on every run. `merges` are in effect while their concepts exist; `rejected`
//! are merges a user undid, so the same concepts are never merged again; `checks` are the LLM's answers on pairs the name guards
//! refused, remembered either way so the same names are never asked again.
//!
//! A record this build cannot read is kept VERBATIM and written back unchanged; unknown top-level keys are kept. A bad outer shape
//! (a `version` other than 1 included) is an error: the daemon then leaves the file alone and makes no merges. Any change to an
//! existing field's TYPE or MEANING must bump the file `version`.
use orq_config_1::config_pkg::records::{first_problem, read_records, with_unread, without_keys};
use super::sessions::or_absent;
use rt::Error;
use rt::json::{self, Value};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashSet;
use zod::z;

type Map = json::Map<String, Value>;

pub const KNOWLEDGE_CONCEPT_MERGES_VERSION: i64 = 1;

zod::schema! {
    pub static KNOWLEDGE_CONCEPT_MERGE_RECORD_SCHEMA = z::object([
        ("id", z::string().min(1)),
        ("type", z::string().min(1)),
        ("into", z::string().min(1)),
        ("merged", z::array(z::string().min(1)).min(1)),
        ("similarity", z::number().catch(0)),
        ("createdAt", z::string().catch("")),
        ("source", or_absent(z::string())),
    ])
    .passthrough();

    pub static KNOWLEDGE_CONCEPT_MERGE_REJECTION_SCHEMA = z::object([
        ("id", z::string().min(1)),
        ("type", z::string().min(1)),
        ("concepts", z::array(z::string().min(1)).min(2)),
        ("names", or_absent(z::array(z::string()))),
        ("rejectedAt", z::string().catch("")),
    ])
    .passthrough();

    pub static KNOWLEDGE_CONCEPT_MERGE_CHECK_SCHEMA = z::object([
        ("a", z::string().min(1)),
        ("b", z::string().min(1)),
        ("type", z::string().min(1)),
        ("nameA", z::string()),
        ("nameB", z::string()),
        ("same", z::boolean()),
        ("keep", z::string().nullable().catch(Value::Null)),
        ("reason", z::string().catch("")),
        ("similarity", z::number().catch(0)),
        ("checkedAt", z::string().catch("")),
        ("inputVersion", or_absent(z::number().int().min(1))),
    ])
    .passthrough();

    static KNOWLEDGE_CONCEPT_MERGES_OUTER_SCHEMA = z::object([
        ("version", z::literal(KNOWLEDGE_CONCEPT_MERGES_VERSION)),
        ("merges", z::array(z::unknown()).default(json!([]))),
        ("rejected", z::array(z::unknown()).default(json!([]))),
        // An older build of this version kept `checks` among its unknown keys: anything but a list reads as none.
        ("checks", z::array(z::unknown()).catch(json!([])).default(json!([]))),
    ]);
}

/// One merge: `merged` concepts folded into `into` (all of concept type `type`).
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeConceptMergeRecord {
    /// Stable id (`cm_…`), the undo handle.
    pub id: String,
    pub r#type: String,
    /// The concept kept (a myKG node id).
    pub into: String,
    /// The concepts folded into it (myKG node ids), at least one.
    pub merged: Vec<String>,
    /// Lowest similarity among the concept pairs that justified it.
    pub similarity: f64,
    pub created_at: String,
    /// Why it was made: absent = the automatic rule; "checked" = an LLM check confirmed a pair the name guards refused. Any other
    /// text (a newer build's) reads as it is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// An undone merge: no two of `concepts` are ever merged automatically again.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeConceptMergeRejection {
    /// The undone merge's id.
    pub id: String,
    pub r#type: String,
    /// Every concept of the undone merge (its `into` first).
    pub concepts: Vec<String>,
    /// The names of `concepts`, in their order (`""`: not known): finds a concept again when its id changed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub names: Option<Vec<String>>,
    pub rejected_at: String,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// An LLM check of two same-type concepts the name guards kept apart: asked once per pair of names (`name_a`, `name_b` as asked; a
/// renamed concept is asked again). `a` < `b`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeConceptMergeCheck {
    pub a: String,
    pub b: String,
    pub r#type: String,
    pub name_a: String,
    pub name_b: String,
    pub same: bool,
    /// The concept the checker would keep (`a` or `b`'s id), when `same`.
    pub keep: Option<String>,
    pub reason: String,
    pub similarity: f64,
    pub checked_at: String,
    /// The version of the input it was asked on (the daemon's `CONCEPT_CHECK_INPUT_VERSION`); absent: 1.
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub input_version: Option<i64>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// `KnowledgeConceptMergesFile["unreadable"]`: list items this build could not read, exactly as found, in file order.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct KnowledgeConceptMergesUnreadable {
    pub merges: Vec<Value>,
    pub rejected: Vec<Value>,
    pub checks: Vec<Value>,
}

/// A read `concept-merges.json`. Not serialised as is: `serialize_knowledge_concept_merges_file`.
#[derive(Clone, Debug, PartialEq)]
pub struct KnowledgeConceptMergesFile {
    /// Always 1.
    pub version: i64,
    pub merges: Vec<KnowledgeConceptMergeRecord>,
    pub rejected: Vec<KnowledgeConceptMergeRejection>,
    pub checks: Vec<KnowledgeConceptMergeCheck>,
    pub unreadable: KnowledgeConceptMergesUnreadable,
    /// Every top-level key but `version`, `merges`, `rejected` and `checks`, exactly as found.
    pub extra: Map,
}

/// No merges.
pub fn empty_knowledge_concept_merges_file() -> KnowledgeConceptMergesFile {
    KnowledgeConceptMergesFile { version: 1, merges: vec![], rejected: vec![], checks: vec![], unreadable: Default::default(), extra: Map::new() }
}

/// Record-wise tolerant; a bad outer shape (a `version` other than 1 included) is an error.
pub fn parse_knowledge_concept_merges_file(raw: &Value) -> rt::Result<KnowledgeConceptMergesFile> {
    let outer = KNOWLEDGE_CONCEPT_MERGES_OUTER_SCHEMA.safe_parse(raw).map_err(|error| {
        Error::new(format!("Not a version-{KNOWLEDGE_CONCEPT_MERGES_VERSION} knowledge concept merges file ({})", first_problem(&error)))
    })?;
    let mut ids = HashSet::new();
    let (merges, unread_merges) =
        read_records(outer.get("merges"), &KNOWLEDGE_CONCEPT_MERGE_RECORD_SCHEMA, |merge: &KnowledgeConceptMergeRecord| ids.insert(merge.id.clone()));
    let (rejected, unread_rejected) = read_records(outer.get("rejected"), &KNOWLEDGE_CONCEPT_MERGE_REJECTION_SCHEMA, |_| true);
    let (checks, unread_checks) = read_records(outer.get("checks"), &KNOWLEDGE_CONCEPT_MERGE_CHECK_SCHEMA, |_| true);
    // A `checks` that is not a list is kept as it was (an unknown key's value).
    let known: &[&str] =
        if json::get_array(raw, &["checks"]).is_some() { &["version", "merges", "rejected", "checks"] } else { &["version", "merges", "rejected"] };
    Ok(KnowledgeConceptMergesFile {
        version: 1,
        merges,
        rejected,
        checks,
        unreadable: KnowledgeConceptMergesUnreadable { merges: unread_merges, rejected: unread_rejected, checks: unread_checks },
        extra: raw.as_object().map(|record| without_keys(record, known)).unwrap_or_default(),
    })
}

/// The file as written, with its final newline: what this build read, then what it could not read and the unknown keys, verbatim.
pub fn serialize_knowledge_concept_merges_file(file: &KnowledgeConceptMergesFile) -> String {
    let mut out = Map::from_iter([
        ("version".to_owned(), KNOWLEDGE_CONCEPT_MERGES_VERSION.into()),
        ("merges".to_owned(), with_unread(&file.merges, &file.unreadable.merges)),
        ("rejected".to_owned(), with_unread(&file.rejected, &file.unreadable.rejected)),
    ]);
    out.extend(file.extra.clone());
    // Written only once there are some (a file without checks reads exactly as before).
    if !file.checks.is_empty() || !file.unreadable.checks.is_empty() {
        out.insert("checks".to_owned(), with_unread(&file.checks, &file.unreadable.checks));
    }
    format!("{}\n", json::stringify_pretty(&out, 2))
}

#[cfg(test)]
#[path = "knowledge_concept_merges_test.rs"]
mod knowledge_concept_merges_test;
