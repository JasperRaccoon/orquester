//! Port of apps/daemon/src/knowledge/transfer/baseline.ts
//!
//! Knowledge Graph plugin: a copy's baseline (spec docs/superpowers/specs/2026-12-12-knowledge-graph-update-from-file-design.md, "The
//! baseline"): what an imported graph received from its source the last time, so an update can tell "changed in the file" from "changed
//! here".
//!
//! - **A fingerprint** of an entry ([`fingerprint_knowledge_entry`]) covers what a person edits: the body (its content hash), title, kind,
//!   author, handle, url, posted date, and its memberships in **the source's** collections, by their source ids. Memberships in collections
//!   created here are the copy's own and never part of it. The link state, dates and anything else are not.
//! - The record (`origin.json`, `config_pkg::knowledge_graph_baseline`) also keeps the source collection id → copy collection id mapping, the
//!   file's `exportedAt` and the source's lineage id. It is written by an import and by every update, in the copy's own directory, and never
//!   exported.
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::KnowledgeEntryMeta;
use orq_config_3::config_pkg::KnowledgeGraphBaselineRecord;
use rt::Result;
use rt::date::Date;

/// TS `Pick<KnowledgeEntryMeta, "contentHash" | "title" | "kind" | "author" | "handle" | "url" | "postedAt" | "collections">`: the fields
/// [`fingerprint_knowledge_entry`] reads; the others are ignored.
pub type KnowledgeEntryFingerprintFields = KnowledgeEntryMeta;

/// An entry's fingerprint. `source_id_of` maps one of the entry's collection ids to the source's id for it, or `None` for a collection that
/// is not the source's (created here): those are left out.
pub fn fingerprint_knowledge_entry(meta: &KnowledgeEntryFingerprintFields, source_id_of: impl Fn(&str) -> Option<String>) -> String {
    todo!()
}

/// The copy's baseline; `None` when it has none, or none this build reads (the copy is then updated inexactly once).
pub async fn read_graph_baseline(graph_dir: &str) -> Option<KnowledgeGraphBaselineRecord> {
    todo!()
}

/// Writes the copy's baseline.
pub async fn write_graph_baseline(graph_dir: &str, record: &KnowledgeGraphBaselineRecord) -> Result<()> {
    todo!()
}

/// An entry file read by [`read_graph_entry_metas`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GraphEntryRead {
    pub meta: KnowledgeEntryMeta,
    /// "" when the bodies were not asked for.
    pub body: String,
    /// The body's length in UTF-16 units, also when `body` was not kept.
    pub size: usize,
}

/// Options of [`read_graph_entry_metas`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReadGraphEntryMetasOptions {
    /// Whether to keep the bodies; `None`: yes.
    pub bodies: Option<bool>,
}

/// Every entry file of a graph directory that reads, by id (an unreadable one is left out), sorted by file name. With `bodies: Some(false)`
/// the bodies are not kept: a large graph's texts are never all in memory at once.
pub async fn read_graph_entry_metas(appdir: &str, graph_dir: &str, options: ReadGraphEntryMetasOptions) -> IndexMap<String, GraphEntryRead> {
    todo!()
}

/// One entry's body as its file has it; "" when the file no longer reads.
pub async fn read_graph_entry_body(appdir: &str, graph_dir: &str, id: &str) -> String {
    todo!()
}

/// Options of [`baseline_of`].
#[derive(Clone, Debug)]
pub struct BaselineOfOptions {
    pub appdir: String,
    /// The graph directory as it now holds what the file brought (an unpacked file, or a copy just built).
    pub graph_dir: String,
    /// The entries that came from the file (a copy's own documents are not in its baseline).
    pub file_entry_ids: IndexSet<String>,
    /// Source collection id → this copy's collection id, for every collection the file had.
    pub collections: IndexMap<String, String>,
    pub source_lineage_id: Option<String>,
    pub exported_at: Option<String>,
    pub received_at: Date,
}

/// The baseline a copy gets once it holds a file's contents: the file's entries fingerprinted as they are in `graph_dir`. Call it on a
/// directory where the file's entries are exactly as the file has them (memberships in the copy's own collections are left out of the
/// fingerprint anyway).
pub async fn baseline_of(options: BaselineOfOptions) -> Result<KnowledgeGraphBaselineRecord> {
    todo!()
}
