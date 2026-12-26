//! Port of apps/daemon/src/knowledge/transfer/update-preview.ts
//!
//! Knowledge Graph plugin: an update's preview (update-from-file spec, "The comparison"): what a newer graph file changes in a copy and what
//! was changed in the copy, per choice, and the plan the update applies (`update_plan.rs`).
//!
//! Every entry id falls in one row of the spec's table: in the file only (new in the file, or with a baseline that has it, deleted here), in
//! both (changed in the file, here, or both, by fingerprint against the baseline; `Unknown` without one), in the copy only (removed in the
//! file when the baseline has it, else the copy's own). Lists carry at most `KNOWLEDGE_GRAPH_UPDATE_LIST_MAX` items by title; body diffs are
//! computed for the listed items only.
use super::baseline::{GraphEntryRead, ReadGraphEntryMetasOptions, fingerprint_knowledge_entry, read_graph_entry_body, read_graph_entry_metas, source_ids};
use super::graph_file::{CollectionIdFor, GraphFileCollectionName, UnpackedGraphFile};
use super::text_diff::paragraph_diff;
use super::update_build::name_key;
use super::update_plan::{KnowledgeGraphUpdatePlan, KnowledgeGraphUpdatePlanCounts};
use crate::knowledge::store::fs::read_text_or_null;
use orq_api_5::api_pkg::{
    KNOWLEDGE_GRAPH_UPDATE_DIFF_MAX_CHARS, KNOWLEDGE_GRAPH_UPDATE_LIST_MAX, KnowledgeGraphUpdateChangedDoc, KnowledgeGraphUpdateChangedIn,
    KnowledgeGraphUpdateCollection, KnowledgeGraphUpdateCollectionChanges, KnowledgeGraphUpdateCounts, KnowledgeGraphUpdateDoc, KnowledgeGraphUpdateField,
    KnowledgeGraphUpdateFile, KnowledgeGraphUpdateFileChanges, KnowledgeGraphUpdateLinking, KnowledgeGraphUpdateList, KnowledgeGraphUpdateLocalChanges,
    KnowledgeGraphUpdateOutcome, KnowledgeGraphUpdateOutcomes, KnowledgeGraphUpdatePreview, KnowledgeGraphUpdateReceived, KnowledgeProfileRef,
};
use orq_config_3::config_pkg::{KnowledgeGraphBaselineRecord, knowledge_collections_path, parse_knowledge_collections_config};
use rt::{Result, date, json, promise, str16};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// The rebuild estimate's rule (`linking/service.rs`): about 4 characters a token, one myKG task per ~16k tokens of an entry.
const CHARS_PER_TOKEN: usize = 4;
const TOKENS_PER_TASK: usize = 16_000;

/// The id a file's collection takes when the file is unpacked for an update of a copy (`UnpackGraphFileOptions::collection_id_for`): with a
/// baseline, the copy's id the baseline maps the source id to, while the copy still has that collection; without one, the copy's collection
/// of the same name (case-insensitive, trimmed); else `None` (a new id is minted: a collection the file adds). `copy_collections`: the copy's
/// collections now.
pub fn collection_id_for_copy(baseline: Option<&KnowledgeGraphBaselineRecord>, copy_collections: &[GraphFileCollectionName]) -> CollectionIdFor {
    if let Some(baseline) = baseline {
        let here: HashSet<&String> = copy_collections.iter().map(|collection| &collection.id).collect();
        let mut ids = baseline.collections.clone();
        ids.retain(|_, id| here.contains(id));
        return Rc::new(move |source| ids.get(&source.id).cloned());
    }
    let mut by_name: HashMap<String, String> = HashMap::new();
    for collection in copy_collections {
        by_name.entry(name_key(&collection.name)).or_insert_with(|| collection.id.clone());
    }
    Rc::new(move |source| by_name.get(&name_key(&source.name)).cloned())
}

/// Options of [`compute_update_preview`].
#[derive(Clone)]
pub struct ComputeUpdatePreviewOptions {
    pub appdir: String,
    /// The copy's graph directory (read only).
    pub copy_dir: String,
    /// The file, unpacked with [`collection_id_for_copy`] (read only).
    pub unpacked_dir: String,
    pub unpacked: UnpackedGraphFile,
    /// The copy's baseline; `None` for a copy without one (imported before updates).
    pub baseline: Option<KnowledgeGraphBaselineRecord>,
    /// The Agent Profiles that select a collection of the copy (by its id).
    pub profiles_for: Rc<dyn Fn(&str) -> Vec<KnowledgeProfileRef>>,
    /// The concepts the copy shows now.
    pub concepts_before: i64,
}

/// What [`compute_update_preview`] answers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ComputedUpdatePreview {
    /// TS `Omit<KnowledgeGraphUpdatePreview, "previewId" | "expiresAt" | "graph">`: those three are left at their defaults, and the service
    /// must set them.
    pub preview: KnowledgeGraphUpdatePreview,
    pub plan: KnowledgeGraphUpdatePlan,
}

/// A document in both that differs.
struct Changed<'a> {
    doc: KnowledgeGraphUpdateDoc,
    changed_in: KnowledgeGraphUpdateChangedIn,
    file: &'a GraphEntryRead,
    copy: &'a GraphEntryRead,
}

/// A graph's collection ids → the source's ids for them.
type SourceIds<'a> = HashMap<&'a str, &'a str>;

/// The preview without what the service adds (`preview_id`, `expires_at`, `graph`), and the plan.
pub async fn compute_update_preview(options: ComputeUpdatePreviewOptions) -> Result<ComputedUpdatePreview> {
    let ComputeUpdatePreviewOptions { appdir, copy_dir, unpacked_dir, unpacked, baseline, profiles_for, concepts_before } = &options;
    let baseline = baseline.as_ref();
    // Without their bodies: those of the listed changed documents are read one at a time, for their diffs.
    let no_bodies = ReadGraphEntryMetasOptions { bodies: Some(false) };
    let file_entries = read_graph_entry_metas(appdir, unpacked_dir, no_bodies).await;
    let copy_entries = read_graph_entry_metas(appdir, copy_dir, no_bodies).await;
    let copy_collections = read_collections(appdir, copy_dir).await?;

    // Collection ids: the unpacked file already uses the copy's ids where they matched.
    let file_source_id_of: SourceIds = unpacked.collections.iter().map(|collection| (collection.id.as_str(), collection.source_id.as_str())).collect();
    let copy_source_id_of = match baseline {
        None => file_source_id_of.clone(),
        Some(baseline) => baseline.collections.iter().map(|(source, local)| (local.as_str(), source.as_str())).collect(),
    };
    let received = |id: &str| baseline.and_then(|baseline| baseline.entries.get(id));

    // The table.
    let doc = |id: &String, entry: &GraphEntryRead| KnowledgeGraphUpdateDoc { id: id.clone(), title: entry.meta.title.clone() };
    let mut added = Vec::new();
    let mut deleted = Vec::new();
    let mut updated = Vec::new();
    let mut edited = Vec::new();
    for (id, file) in &file_entries {
        let Some(copy) = copy_entries.get(id) else {
            if received(id).is_some() { &mut deleted } else { &mut added }.push(doc(id, file));
            continue;
        };
        let fp_file = fingerprint_knowledge_entry(&file.meta, |local| file_source_id_of.get(local).map(ToString::to_string));
        let fp_copy = fingerprint_knowledge_entry(&copy.meta, |local| copy_source_id_of.get(local).map(ToString::to_string));
        if fp_file == fp_copy {
            continue;
        }
        let changed_in = match received(id) {
            None => KnowledgeGraphUpdateChangedIn::Unknown,
            Some(received) if fp_file == *received => KnowledgeGraphUpdateChangedIn::Here,
            Some(received) if fp_copy == *received => KnowledgeGraphUpdateChangedIn::File,
            Some(_) => KnowledgeGraphUpdateChangedIn::Both,
        };
        let list = if changed_in == KnowledgeGraphUpdateChangedIn::Here { &mut edited } else { &mut updated };
        list.push(Changed { doc: doc(id, file), changed_in, file, copy });
    }
    let mut removed = Vec::new();
    let mut own = Vec::new();
    let mut own_entries = Vec::new();
    for (id, copy) in copy_entries.iter().filter(|(id, _)| !file_entries.contains_key(*id)) {
        if received(id).is_some() {
            removed.push(doc(id, copy));
        } else {
            own.push(doc(id, copy));
            own_entries.push(copy);
        }
    }

    // Collections, by the copy's ids.
    let copy_name: HashMap<&str, &str> = copy_collections.iter().map(|collection| (collection.id.as_str(), collection.name.as_str())).collect();
    let file_source_ids: HashSet<&str> = unpacked.collections.iter().map(|collection| collection.source_id.as_str()).collect();
    let baseline_ids: HashSet<&str> = baseline.into_iter().flat_map(|baseline| baseline.collections.values()).map(String::as_str).collect();
    let collection = |id: &str, name: &str, name_here: Option<&str>| KnowledgeGraphUpdateCollection {
        id: Some(id.to_owned()),
        name: name.to_owned(),
        name_here: name_here.map(str::to_owned),
        profiles: profiles_for(id),
    };
    let sorted = |mut list: Vec<KnowledgeGraphUpdateCollection>| {
        list.sort_by(by_name);
        list
    };
    let new_in_file = unpacked.collections.iter().filter(|collection| !copy_name.contains_key(collection.id.as_str()));
    let collections_added = sorted(new_in_file.map(|new| KnowledgeGraphUpdateCollection { name: new.name.clone(), ..Default::default() }).collect());
    let renamed = unpacked.collections.iter().filter_map(|in_file| {
        let name_here = copy_name.get(in_file.id.as_str()).filter(|name| **name != in_file.name)?;
        Some(collection(&in_file.id, &in_file.name, Some(name_here)))
    });
    let collections_renamed = sorted(renamed.collect());
    let gone = baseline.into_iter().flat_map(|baseline| &baseline.collections).filter_map(|(source, local)| {
        let name = copy_name.get(local.as_str()).filter(|_| !file_source_ids.contains(source.as_str()))?;
        Some(collection(local, name, None))
    });
    let collections_removed = sorted(gone.collect());
    let created_here = copy_collections.iter().filter(|here| !baseline_ids.contains(here.id.as_str()) && !file_source_id_of.contains_key(here.id.as_str()));
    let collections_here = sorted(created_here.map(|here| collection(&here.id, &here.name, None)).collect());

    // What each choice leaves.
    let own_collection_ids: HashSet<&String> = own_entries.iter().flat_map(|entry| &entry.meta.collections).collect();
    let tasks_of = |entry: &&GraphEntryRead| (str16::len(&entry.meta.title) + entry.size).div_ceil(CHARS_PER_TOKEN).div_ceil(TOKENS_PER_TASK).max(1);
    let tasks: usize = own_entries.iter().map(tasks_of).sum();
    let concepts = KnowledgeGraphUpdateCounts { before: *concepts_before, after: unpacked.counts.concepts };
    let entries_after = |after: usize| KnowledgeGraphUpdateCounts { before: copy_entries.len() as i64, after: after as i64 };
    let mut removed_keeping_own = collections_removed.clone();
    removed_keeping_own.retain(|collection| !collection.id.as_ref().is_some_and(|id| own_collection_ids.contains(id)));
    let keep_own = KnowledgeGraphUpdateOutcome {
        entries: entries_after(file_entries.len() + own.len()),
        concepts,
        linking: KnowledgeGraphUpdateLinking { entries: own.len() as i64, tasks: tasks as i64 },
        collections_removed: removed_keeping_own,
        entries_removed: removed.len() as i64,
    };
    let mirror = KnowledgeGraphUpdateOutcome {
        entries: entries_after(file_entries.len()),
        concepts,
        linking: KnowledgeGraphUpdateLinking::default(),
        collections_removed: sorted([collections_removed.clone(), collections_here.clone()].concat()),
        entries_removed: (removed.len() + own.len()) as i64,
    };

    let ids_of = |list: &[KnowledgeGraphUpdateCollection]| list.iter().filter_map(|collection| collection.id.clone()).collect();
    let doc_ids = |list: &[KnowledgeGraphUpdateDoc]| list.iter().map(|doc| doc.id.clone()).collect();
    let plan = KnowledgeGraphUpdatePlan {
        file_entry_ids: file_entries.keys().cloned().collect(),
        own_entry_ids: doc_ids(&own),
        removed_entry_ids: doc_ids(&removed),
        here_collection_ids: ids_of(&collections_here),
        removed_collection_ids: ids_of(&collections_removed),
        collections: unpacked.collections.iter().map(|collection| (collection.source_id.clone(), collection.id.clone())).collect(),
        source_lineage_id: unpacked.lineage_id.clone().or_else(|| baseline?.source_lineage_id.clone()),
        exported_at: unpacked.exported_at.clone(),
        counts: KnowledgeGraphUpdatePlanCounts { added: added.len() as i64, updated: updated.len() as i64, removed: removed.len() as i64 },
    };

    let nothing_to_update = [added.len(), updated.len(), removed.len(), edited.len(), deleted.len()].iter().all(|count| *count == 0)
        && [&collections_added, &collections_renamed, &collections_removed].iter().all(|list| list.is_empty());
    let last_exported_at = baseline.map(|baseline| baseline.exported_at.clone()).filter(|at| !at.is_empty());
    let older = match (&unpacked.exported_at, &last_exported_at) {
        (Some(file), Some(last)) => date::parse(file) < date::parse(last),
        _ => false,
    };
    let changed = ChangedLists { options: &options, file_source_id_of: &file_source_id_of, copy_source_id_of: &copy_source_id_of };
    let preview = KnowledgeGraphUpdatePreview {
        file: KnowledgeGraphUpdateFile { graph_name: unpacked.graph.name.clone(), exported_at: unpacked.exported_at.clone() },
        last_received: baseline.map(|baseline| KnowledgeGraphUpdateReceived { exported_at: last_exported_at, at: baseline.received_at.clone() }),
        exact: baseline.is_some(),
        older,
        nothing_to_update,
        file_changes: KnowledgeGraphUpdateFileChanges {
            added: list_of(added),
            updated: changed.list_of(updated).await,
            removed: list_of(removed),
            collections: KnowledgeGraphUpdateCollectionChanges { added: collections_added, renamed: collections_renamed, removed: collections_removed },
        },
        local_changes: KnowledgeGraphUpdateLocalChanges {
            own: list_of(own),
            edited: changed.list_of(edited).await,
            deleted: list_of(deleted),
            collections: collections_here,
        },
        outcomes: KnowledgeGraphUpdateOutcomes { keep_own, mirror },
        ..KnowledgeGraphUpdatePreview::default()
    };
    Ok(ComputedUpdatePreview { preview, plan })
}

async fn read_collections(appdir: &str, graph_dir: &str) -> Result<Vec<GraphFileCollectionName>> {
    let Some(text) = read_text_or_null(&knowledge_collections_path(appdir, Some(graph_dir))).await? else { return Ok(Vec::new()) };
    // The store reads an unreadable file as no collections (and moves it aside).
    let file = json::parse(&text).and_then(|raw| parse_knowledge_collections_config(&raw)).unwrap_or_default();
    Ok(file.collections.into_iter().map(|collection| GraphFileCollectionName { id: collection.id, name: collection.name }).collect())
}

/// Case-folded, then as written.
fn by_text(a: &str, b: &str) -> Ordering {
    str16::compare(&a.to_lowercase(), &b.to_lowercase()).then_with(|| str16::compare(a, b))
}

/// By title (case-folded, then as written), then id: the same order on every server.
fn by_title(a: &KnowledgeGraphUpdateDoc, b: &KnowledgeGraphUpdateDoc) -> Ordering {
    by_text(&a.title, &b.title).then_with(|| str16::compare(&a.id, &b.id))
}

fn by_name(a: &KnowledgeGraphUpdateCollection, b: &KnowledgeGraphUpdateCollection) -> Ordering {
    by_text(&a.name, &b.name).then_with(|| str16::compare(a.id.as_deref().unwrap_or_default(), b.id.as_deref().unwrap_or_default()))
}

fn list_of(mut docs: Vec<KnowledgeGraphUpdateDoc>) -> KnowledgeGraphUpdateList<KnowledgeGraphUpdateDoc> {
    let count = docs.len() as i64;
    docs.sort_by(by_title);
    docs.truncate(KNOWLEDGE_GRAPH_UPDATE_LIST_MAX);
    KnowledgeGraphUpdateList { count, items: docs }
}

/// What the lists of changed documents read.
struct ChangedLists<'a> {
    options: &'a ComputeUpdatePreviewOptions,
    file_source_id_of: &'a SourceIds<'a>,
    copy_source_id_of: &'a SourceIds<'a>,
}
impl ChangedLists<'_> {
    /// The listed documents with what differs; the body diffed (from the copy's text to the file's) for these only.
    async fn list_of(&self, mut docs: Vec<Changed<'_>>) -> KnowledgeGraphUpdateList<KnowledgeGraphUpdateChangedDoc> {
        let count = docs.len() as i64;
        docs.sort_by(|a, b| by_title(&a.doc, &b.doc));
        docs.truncate(KNOWLEDGE_GRAPH_UPDATE_LIST_MAX);
        let mut items = Vec::with_capacity(docs.len());
        for changed in docs {
            // Every diff may take a while on a long document: the event loop gets a turn between two.
            if !items.is_empty() {
                promise::tick().await;
            }
            items.push(self.item(changed).await);
        }
        KnowledgeGraphUpdateList { count, items }
    }

    async fn item(&self, Changed { doc, changed_in, file, copy }: Changed<'_>) -> KnowledgeGraphUpdateChangedDoc {
        use KnowledgeGraphUpdateField as Field;
        let (file, copy) = (&file.meta, &copy.meta);
        let sources = |collections: &[String], source_id_of: &SourceIds| source_ids(collections, |id| source_id_of.get(id).map(ToString::to_string));
        let body_changed = file.content_hash != copy.content_hash;
        let fields = [
            (Field::Title, file.title != copy.title),
            (Field::Kind, file.kind != copy.kind),
            (Field::Author, file.author != copy.author),
            (Field::Handle, file.handle != copy.handle),
            (Field::Url, file.url != copy.url),
            (Field::PostedAt, file.posted_at != copy.posted_at),
            (Field::Collections, sources(&file.collections, self.file_source_id_of) != sources(&copy.collections, self.copy_source_id_of)),
            (Field::Body, body_changed),
        ];
        let body = if body_changed {
            let ComputeUpdatePreviewOptions { appdir, copy_dir, unpacked_dir, .. } = self.options;
            let before = read_graph_entry_body(appdir, copy_dir, &doc.id).await;
            let after = read_graph_entry_body(appdir, unpacked_dir, &doc.id).await;
            Some(paragraph_diff(&before, &after, Some(KNOWLEDGE_GRAPH_UPDATE_DIFF_MAX_CHARS)))
        } else {
            None
        };
        KnowledgeGraphUpdateChangedDoc {
            doc,
            changed_in,
            fields: fields.into_iter().filter(|(_, differs)| *differs).map(|(field, _)| field).collect(),
            title_here: (copy.title != file.title).then(|| copy.title.clone()),
            body,
        }
    }
}

#[cfg(test)]
#[path = "update_preview_test.rs"]
mod update_preview_test;
