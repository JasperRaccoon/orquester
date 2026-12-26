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
use orq_config_3::config_pkg::{
    KNOWLEDGE_GRAPH_BASELINE_VERSION, KnowledgeGraphBaselineRecord, is_knowledge_entry_id, knowledge_entries_dir, knowledge_graph_baseline_path,
    parse_knowledge_graph_baseline, serialize_knowledge_graph_baseline,
};
use rt::date::Date;
use rt::fs::{read_file_to_string, readdir};
use rt::path::join;
use rt::{Result, crypto, json, promise, str16};
use serde_json::json;
use std::collections::HashMap;

use crate::knowledge::store::entry_file::parse_entry_file;
use crate::knowledge::store::fs::{read_text_or_null, write_file_atomic};

/// Entry files read at once.
const READ_BATCH: usize = 64;

/// TS `Pick<KnowledgeEntryMeta, "contentHash" | "title" | "kind" | "author" | "handle" | "url" | "postedAt" | "collections">`: the fields
/// [`fingerprint_knowledge_entry`] reads; the others are ignored.
pub type KnowledgeEntryFingerprintFields = KnowledgeEntryMeta;

/// An entry's fingerprint. `source_id_of` maps one of the entry's collection ids to the source's id for it, or `None` for a collection that
/// is not the source's (created here): those are left out.
pub fn fingerprint_knowledge_entry(meta: &KnowledgeEntryFingerprintFields, source_id_of: impl Fn(&str) -> Option<String>) -> String {
    let collections = source_ids(&meta.collections, source_id_of);
    let fields = json!([meta.content_hash, meta.title, meta.kind, meta.author, meta.handle, meta.url, meta.posted_at, collections]);
    crypto::sha256_hex(json::stringify(&fields))[..32].to_owned()
}

/// The source's ids of an entry's collections, sorted, each once; one that is not the source's is left out.
pub(super) fn source_ids(collections: &[String], source_id_of: impl Fn(&str) -> Option<String>) -> Vec<String> {
    let ids: IndexSet<String> = collections.iter().filter_map(|id| source_id_of(id)).collect();
    let mut ids: Vec<String> = ids.into_iter().collect();
    rt::sort::sort(&mut ids);
    ids
}

/// The copy's baseline; `None` when it has none, or none this build reads (the copy is then updated inexactly once).
pub async fn read_graph_baseline(graph_dir: &str) -> Option<KnowledgeGraphBaselineRecord> {
    let text = read_text_or_null(&knowledge_graph_baseline_path(graph_dir)).await.ok()??;
    parse_knowledge_graph_baseline(&json::parse(&text).ok()?).ok()
}

/// Writes the copy's baseline.
pub async fn write_graph_baseline(graph_dir: &str, record: &KnowledgeGraphBaselineRecord) -> Result<()> {
    write_file_atomic(&knowledge_graph_baseline_path(graph_dir), serialize_knowledge_graph_baseline(record)).await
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
    let keep_bodies = options.bodies != Some(false);
    let dir = knowledge_entries_dir(appdir, Some(graph_dir));
    let mut names = readdir(&dir).await.unwrap_or_default();
    names.retain(|name| name.strip_suffix(".md").is_some_and(is_knowledge_entry_id));
    rt::sort::sort(&mut names);
    let mut out = IndexMap::new();
    for batch in names.chunks(READ_BATCH) {
        let texts = promise::all_settled(batch.iter().map(|name| {
            let path = join(&[&dir, name]);
            async move { read_file_to_string(&path).await.ok() }
        }));
        for (name, text) in batch.iter().zip(texts.await) {
            let (Some(id), Some(text)) = (name.strip_suffix(".md"), text) else { continue };
            // Not an entry this build reads: neither the store's.
            let Ok(parsed) = parse_entry_file(&text, id) else { continue };
            let size = str16::len(&parsed.body);
            out.insert(id.to_owned(), GraphEntryRead { meta: parsed.meta, body: if keep_bodies { parsed.body } else { String::new() }, size });
        }
    }
    out
}

/// One entry's body as its file has it; "" when the file no longer reads.
pub async fn read_graph_entry_body(appdir: &str, graph_dir: &str, id: &str) -> String {
    let path = join(&[&knowledge_entries_dir(appdir, Some(graph_dir)), &format!("{id}.md")]);
    let read = read_file_to_string(&path).await.and_then(|text| parse_entry_file(&text, id));
    read.map(|parsed| parsed.body).unwrap_or_default()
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
    let source_id_of: HashMap<&str, &String> = options.collections.iter().map(|(source, local)| (local.as_str(), source)).collect();
    let read = read_graph_entry_metas(&options.appdir, &options.graph_dir, ReadGraphEntryMetasOptions { bodies: Some(false) }).await;
    let entries = read.into_iter().filter(|(id, _)| options.file_entry_ids.contains(id)).map(|(id, entry)| {
        let fingerprint = fingerprint_knowledge_entry(&entry.meta, |local| source_id_of.get(local).map(ToString::to_string));
        (id, fingerprint)
    });
    Ok(KnowledgeGraphBaselineRecord {
        version: KNOWLEDGE_GRAPH_BASELINE_VERSION,
        source_lineage_id: options.source_lineage_id,
        exported_at: options.exported_at.unwrap_or_default(),
        received_at: options.received_at.to_iso_string()?,
        entries: entries.collect(),
        collections: options.collections,
        extra: json::Map::new(),
    })
}
