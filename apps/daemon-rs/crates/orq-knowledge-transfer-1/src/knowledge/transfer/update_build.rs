//! Port of apps/daemon/src/knowledge/transfer/update-build.ts
//!
//! Knowledge Graph plugin: building an updated copy: the unpacked file, made into the
//! copy's new graph directory, in place. The service then swaps it with the copy's directory (`graphs.rs`) and writes the record.
use super::baseline::{BaselineOfOptions, baseline_of, entry_file_names, write_graph_baseline};
use super::update_plan::KnowledgeGraphUpdatePlan;
use crate::knowledge::store::entry_file::{ParsedEntryFile, parse_entry_file, serialize_entry_file};
use crate::knowledge::search::text::{attribute_text, concept_name_key};
use orq_knowledge_linking_1::knowledge::linking::mykg_files::mykg_session_paths;
use orq_knowledge_linking_1::knowledge::store::fs::{read_text_or_null, write_file_atomic};
use orq_knowledge_linking_1::knowledge::store::validate::head_units;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{KNOWLEDGE_COLLECTION_NAME_MAX, KnowledgeGraphUpdateMode, KnowledgeLinkState};
use orq_config_3::config_pkg::{
    KnowledgeCollectionRecordConfig, KnowledgeCollectionsFile, KnowledgeConceptMergeRejection, KnowledgeConceptMergesFile, KnowledgeLinkingStateRead,
    empty_knowledge_concept_merges_file,
    empty_knowledge_linking_state, is_knowledge_entry_id, knowledge_collections_path, knowledge_concept_merges_path, knowledge_entries_dir,
    knowledge_mykg_dir, knowledge_state_path, parse_knowledge_collections_config, parse_knowledge_concept_merges_file, read_knowledge_linking_state,
    serialize_knowledge_collections_file, serialize_knowledge_concept_merges_file, serialize_knowledge_linking_state,
};
use rt::date::Date;
use rt::fs::{MkdirOptions, WriteFileOptions, mkdir, write_file_with};
use rt::path::join;
use rt::{Result, json, promise, str16};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// Entry files read or written at once.
const ENTRY_BATCH: usize = 64;

/// Options of [`build_updated_graph`].
#[derive(Clone, Debug)]
pub struct BuildUpdatedGraphOptions {
    pub appdir: String,
    /// The copy's graph directory (read only: the copy stays as it is until the swap).
    pub copy_dir: String,
    /// The unpacked file (`unpack_graph_file` with the copy's collection ids): made into the new directory in place.
    pub dir: String,
    pub plan: KnowledgeGraphUpdatePlan,
    pub mode: KnowledgeGraphUpdateMode,
    pub now: Date,
}

/// What [`build_updated_graph`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BuiltUpdatedGraph {
    /// How many entries it left to be linked.
    pub linking: i64,
}

/// Makes `dir` the copy's new graph directory, without its record (`graph.json`, the service's):
/// - both choices: the new baseline (`baseline_of`, over the file's entries as they now are in `dir`, with the plan's collections mapping,
///   lineage id and export date);
/// - keep-own: the copy's own entries copied in unchanged but `Pending` (and listed pending in `state.json`), the collections created here and
///   the removed ones that hold an own entry added to `collections.json`, every file entry's memberships in those collections carried over
///   from the copy, and the merges undone in the copy kept undone in `concept-merges.json`;
/// - mirror: nothing more.
pub async fn build_updated_graph(options: BuildUpdatedGraphOptions) -> Result<BuiltUpdatedGraph> {
    let BuildUpdatedGraphOptions { appdir, copy_dir, dir, plan, mode, now } = options;
    let (in_copy, in_dir) = (Some(copy_dir.as_str()), Some(dir.as_str()));
    let file_entry_ids: IndexSet<String> = plan.file_entry_ids.into_iter().collect();
    // Before the own entries come in: the baseline reads only the file's, and fewer files this way.
    let baseline = baseline_of(BaselineOfOptions {
        appdir: appdir.clone(),
        graph_dir: dir.clone(),
        file_entry_ids: file_entry_ids.clone(),
        collections: plan.collections,
        source_lineage_id: plan.source_lineage_id,
        exported_at: plan.exported_at,
        received_at: now,
    });
    write_graph_baseline(&dir, &baseline.await?).await?;
    if mode == KnowledgeGraphUpdateMode::Mirror {
        return Ok(BuiltUpdatedGraph { linking: 0 });
    }

    let entries = EntryDirs { copy: knowledge_entries_dir(&appdir, in_copy).into(), dir: knowledge_entries_dir(&appdir, in_dir).into() };

    // a. The own entries, unchanged but waiting to be linked.
    let own_ids: IndexSet<String> = plan.own_entry_ids.into_iter().filter(|id| is_knowledge_entry_id(id) && !file_entry_ids.contains(id)).collect();
    if !own_ids.is_empty() {
        mkdir(&entries.dir, MkdirOptions { recursive: true, mode: 0o700 }).await?;
    }
    // In the plan's order.
    let mut copied: Vec<String> = Vec::new();
    // Every collection id an own entry is in.
    let mut own_collections: HashSet<String> = HashSet::new();
    let copies = in_batches(own_ids.iter().cloned(), |id| {
        let entries = entries.clone();
        async move {
            let collections = entries.copy_own(&id).await?;
            Ok(collections.map(|collections| (id, collections)))
        }
    });
    for (id, collections) in copies.await?.into_iter().flatten() {
        copied.push(id);
        own_collections.extend(collections);
    }

    // b. Listed pending: myKG's next update run extracts exactly them against the file's concept graph.
    if !copied.is_empty() {
        list_pending(&knowledge_state_path(&appdir, in_dir), &copied, now).await?;
    }

    // c. The collections created here, and the removed ones an own entry is in, as the copy has them.
    let removed = plan.removed_collection_ids.into_iter().filter(|id| own_collections.contains(id));
    let keep: HashSet<String> = plan.here_collection_ids.into_iter().chain(removed).collect();
    let kept_ids = keep_collections(&knowledge_collections_path(&appdir, in_copy), &knowledge_collections_path(&appdir, in_dir), &keep).await?;

    // d. The file's entries keep their memberships in those collections (bodies and hashes untouched).
    if !kept_ids.is_empty() {
        carry_memberships(entries, &file_entry_ids, kept_ids).await?;
    }

    // e. What was undone here stays undone.
    keep_undone_merges(&appdir, &copy_dir, &dir).await?;

    Ok(BuiltUpdatedGraph { linking: copied.len() as i64 })
}

/// What `task` answers for each of `items`, in order.
async fn in_batches<T: Clone + 'static, F: Future<Output = Result<T>> + 'static>(items: impl Iterator<Item = String>, task: impl Fn(String) -> F) -> Result<Vec<T>> {
    let items: Vec<String> = items.collect();
    let mut out = Vec::with_capacity(items.len());
    for batch in items.chunks(ENTRY_BATCH) {
        out.extend(promise::all(batch.iter().cloned().map(&task)).await?);
    }
    Ok(out)
}

/// The entry file in `entries_dir`; `None` when it is not there. One that does not read fails: skipped, the swap would lose it.
async fn read_entry(entries_dir: &str, id: &str) -> Result<Option<ParsedEntryFile>> {
    let text = read_text_or_null(&join(&[entries_dir, &format!("{id}.md")])).await?;
    text.map(|text| parse_entry_file(&text, id)).transpose()
}

/// The entries' directories of the copy (read only) and of the new graph directory.
#[derive(Clone)]
struct EntryDirs {
    copy: Rc<str>,
    dir: Rc<str>,
}
impl EntryDirs {
    async fn write(&self, id: &str, entry: &ParsedEntryFile) -> Result<()> {
        let text = serialize_entry_file(&entry.meta, &entry.extra, &entry.body)?;
        write_file_with(&join(&[&self.dir, &format!("{id}.md")]), text, WriteFileOptions::new().mode(0o600)).await
    }

    /// Copies an entry of the copy, to be linked again; answers its collections, `None` when it is not there.
    async fn copy_own(&self, id: &str) -> Result<Option<Vec<String>>> {
        let Some(mut entry) = read_entry(&self.copy, id).await? else { return Ok(None) };
        entry.meta.link_state = KnowledgeLinkState::Pending;
        self.write(id, &entry).await?;
        Ok(Some(entry.meta.collections))
    }

    /// Adds a file entry's memberships in `kept_ids`, as the copy has them, to it.
    async fn carry(&self, id: &str, kept_ids: &HashSet<String>) -> Result<()> {
        let Some(in_copy) = read_entry(&self.copy, id).await? else { return Ok(()) };
        let mut missing = in_copy.meta.collections;
        missing.retain(|collection| kept_ids.contains(collection));
        if missing.is_empty() {
            return Ok(());
        }
        let Some(mut entry) = read_entry(&self.dir, id).await? else { return Ok(()) };
        missing.retain(|collection| !entry.meta.collections.contains(collection));
        if missing.is_empty() {
            return Ok(());
        }
        // Only the frontmatter's collections change: the body, its hash and myKG's input stay the file's.
        entry.meta.collections.extend(missing);
        self.write(id, &entry).await
    }
}

async fn list_pending(path: &str, ids: &[String], now: Date) -> Result<()> {
    // The unpack always writes a state it reads; the empty state stands in for a missing one.
    let read = match read_text_or_null(path).await? {
        Some(text) => read_knowledge_linking_state(&json::parse(&text)?)?,
        None => KnowledgeLinkingStateRead::Current { state: empty_knowledge_linking_state() },
    };
    let (mut state, version) = match read {
        KnowledgeLinkingStateRead::Current { state } => (state, None),
        KnowledgeLinkingStateRead::Newer { state, version, .. } => (state, Some(version)),
    };
    let listed: HashSet<String> = state.pending_entry_ids.iter().cloned().collect();
    state.pending_entry_ids.extend(ids.iter().filter(|id| !listed.contains(*id)).cloned());
    if state.pending_since.is_none() {
        state.pending_since = Some(now.to_iso_string()?);
    }
    write_file_atomic(path, serialize_knowledge_linking_state(&state, version)).await
}

async fn read_collections(path: &str) -> Result<Option<KnowledgeCollectionsFile>> {
    let text = read_text_or_null(path).await?;
    Ok(text.and_then(|text| parse_knowledge_collections_config(&json::parse(&text).ok()?).ok()))
}

pub(super) fn name_key(name: &str) -> String {
    str16::trim(name).to_lowercase()
}

/// `name`, numbered until no name in `taken` is it (case-insensitive), within the collection name limit.
fn free_name(name: &str, taken: &HashSet<String>) -> String {
    let mut candidate = name.to_owned();
    let mut n = 2;
    while taken.contains(&name_key(&candidate)) {
        let suffix = format!(" ({n})");
        candidate = format!("{}{suffix}", head_units(str16::trim(name), KNOWLEDGE_COLLECTION_NAME_MAX - suffix.len()));
        n += 1;
    }
    candidate
}

/// Appends the copy's collections in `keep` to the new directory's collections file, ids, names, colours and dates as the copy has them; a name
/// the file's collections already use is numbered ("Notes (2)"). Answers the ids added.
async fn keep_collections(copy_path: &str, dir_path: &str, keep: &HashSet<String>) -> Result<HashSet<String>> {
    let mut kept = HashSet::new();
    let mut wanted = read_collections(copy_path).await?.map(|copy| copy.collections).unwrap_or_default();
    wanted.retain(|collection| keep.contains(&collection.id));
    if wanted.is_empty() {
        return Ok(kept);
    }
    // A file without collections: a new collections file. One that does not read is the unpack's to refuse; left alone here.
    let file = match read_text_or_null(dir_path).await? {
        None => Some(KnowledgeCollectionsFile { version: 1, ..KnowledgeCollectionsFile::default() }),
        Some(_) => read_collections(dir_path).await?,
    };
    let Some(mut file) = file else { return Ok(kept) };
    let mut ids: HashSet<String> = file.collections.iter().map(|collection| collection.id.clone()).collect();
    let mut names: HashSet<String> = file.collections.iter().map(|collection| name_key(&collection.name)).collect();
    for collection in wanted {
        if !ids.insert(collection.id.clone()) {
            continue;
        }
        let name = free_name(&collection.name, &names);
        names.insert(name_key(&name));
        kept.insert(collection.id.clone());
        file.collections.push(KnowledgeCollectionRecordConfig { name, ..collection });
    }
    if !kept.is_empty() {
        write_file_atomic(dir_path, format!("{}\n", json::stringify_pretty(&serialize_knowledge_collections_file(&file), 2))).await?;
    }
    Ok(kept)
}

/// For every file entry the copy also has: its memberships in `kept_ids`, added to the entry in the new directory.
async fn carry_memberships(entries: EntryDirs, file_entry_ids: &IndexSet<String>, kept_ids: HashSet<String>) -> Result<()> {
    let names = entry_file_names(&entries.copy).await?;
    let shared = names.iter().filter_map(|name| name.strip_suffix(".md")).filter(|id| file_entry_ids.contains(*id));
    let kept_ids = Rc::new(kept_ids);
    in_batches(shared.map(str::to_owned), |id| {
        let (entries, kept_ids) = (entries.clone(), kept_ids.clone());
        async move { entries.carry(&id, &kept_ids).await }
    })
    .await?;
    Ok(())
}

/// The file as this build reads it; `None` when it is not there or is not this build's to rewrite.
async fn read_merges(path: &str) -> Result<Option<KnowledgeConceptMergesFile>> {
    let text = read_text_or_null(path).await?;
    Ok(text.and_then(|text| parse_knowledge_concept_merges_file(&json::parse(&text).ok()?).ok()))
}

/// The type and name of every concept of the graph in `dir`, by id; none before its first link.
async fn read_concepts(appdir: &str, dir: &str) -> Result<IndexMap<String, (String, String)>> {
    let mut concepts = IndexMap::new();
    let Some(state) = read_text_or_null(&knowledge_state_path(appdir, Some(dir))).await? else { return Ok(concepts) };
    let (KnowledgeLinkingStateRead::Current { state } | KnowledgeLinkingStateRead::Newer { state, .. }) = read_knowledge_linking_state(&json::parse(&state)?)?;
    let Some(session) = state.session else { return Ok(concepts) };
    let nodes = read_text_or_null(&mykg_session_paths(&knowledge_mykg_dir(appdir, Some(dir)), &session).nodes).await?;
    for line in nodes.iter().flat_map(|nodes| nodes.split('\n')) {
        let Ok(node) = json::parse(line) else { continue };
        let (Some(id), Some(r#type)) = (node["id"].as_str(), node["type"].as_str()) else { continue };
        if !concepts.contains_key(id) {
            let name = attribute_text(&node["attributes"]["name"]).unwrap_or_else(|| id.to_owned());
            concepts.insert(id.to_owned(), (r#type.to_owned(), name));
        }
    }
    Ok(concepts)
}

/// The copy's undone merges. One stored without its concepts' names (an older build's) gets them from the copy's graph or checks, which the
/// update replaces: only the names find the concepts again under other ids.
async fn read_undone_merges(appdir: &str, copy_dir: &str) -> Result<Vec<KnowledgeConceptMergeRejection>> {
    let Some(copy) = read_merges(&knowledge_concept_merges_path(appdir, Some(copy_dir))).await? else { return Ok(Vec::new()) };
    let mut rejected = copy.rejected;
    let name_at = |rejection: &KnowledgeConceptMergeRejection, i: usize| rejection.names.as_ref()?.get(i).filter(|name| !name.is_empty()).cloned();
    if rejected.iter().all(|rejection| (0..rejection.concepts.len()).all(|i| name_at(rejection, i).is_some())) {
        return Ok(rejected);
    }
    let mut name_of: HashMap<String, String> = copy.checks.into_iter().flat_map(|check| [(check.a, check.name_a), (check.b, check.name_b)]).collect();
    name_of.extend(read_concepts(appdir, copy_dir).await?.into_iter().map(|(id, (_, name))| (id, name)));
    for rejection in &mut rejected {
        let names = rejection.concepts.iter().enumerate().map(|(i, id)| name_at(rejection, i).or_else(|| name_of.get(id).cloned()).unwrap_or_default());
        let names: Vec<String> = names.collect();
        if names.iter().any(|name| !name.is_empty()) {
            rejection.names = Some(names);
        }
    }
    Ok(rejected)
}

/// The copy's undone merges kept undone: its rejections the file lacks are added, those the file has without their concepts' names get the
/// copy's, and the file's merges one of them forbids (two of the merge's concepts in one rejection, one whose id the file's graph lacks found
/// by its name, as `search/concept_merges.rs` reads them) are dropped, so they are not applied again.
async fn keep_undone_merges(appdir: &str, copy_dir: &str, dir: &str) -> Result<()> {
    let dir_path = &knowledge_concept_merges_path(appdir, Some(dir));
    let mut rejected = read_undone_merges(appdir, copy_dir).await?;
    if rejected.is_empty() {
        return Ok(());
    }
    let exists = read_text_or_null(dir_path).await?.is_some();
    let file = if exists { read_merges(dir_path).await? } else { Some(empty_knowledge_concept_merges_file()) };
    // A file a newer build wrote is not this build's to rewrite (the daemon then applies no merges).
    let Some(mut file) = file else { return Ok(()) };
    let merges_before = file.merges.len();
    let named = merges_before > 0 && rejected.iter().any(|rejection| rejection.names.iter().flatten().any(|name| !name.is_empty()));
    let in_file = if named { read_concepts(appdir, dir).await? } else { IndexMap::new() };
    let mut ids_of_key: HashMap<String, Vec<&str>> = HashMap::new();
    for (id, (r#type, name)) in &in_file {
        ids_of_key.entry(concept_name_key(r#type, name)).or_default().push(id);
    }
    // Per undone concept, the ids it has in the file's graph (concepts that share its name all stand for it).
    let mut undone: Vec<Vec<Vec<&str>>> = Vec::new();
    for rejection in &rejected {
        let names = rejection.names.iter().flatten().map(String::as_str).chain(std::iter::repeat(""));
        let ids_of = |(id, name): (&'_ String, &str)| {
            let known = name.is_empty() || in_file.contains_key(id);
            let found = if known { None } else { ids_of_key.get(&concept_name_key(&rejection.r#type, name)) };
            found.cloned()
        };
        undone.push(rejection.concepts.iter().zip(names).map(|(id, name)| ids_of((id, name)).unwrap_or_else(|| vec![id.as_str()])).collect());
    }
    file.merges.retain(|merge| {
        let concepts: HashSet<&str> = std::iter::once(&merge.into).chain(&merge.merged).map(String::as_str).collect();
        !undone.iter().any(|rejection| {
            let held: Vec<Vec<&str>> = rejection.iter().map(|ids| ids.iter().copied().filter(|id| concepts.contains(id)).collect()).collect();
            held.iter().enumerate().any(|(i, ids)| held[i + 1..].iter().flatten().any(|other| ids.iter().any(|id| id != other)))
        })
    });
    let mut filled = false;
    for rejection in &mut file.rejected {
        let Some(own) = rejected.iter().find(|own| own.id == rejection.id) else { continue };
        let copied = |id: &String| own.names.as_ref()?.get(own.concepts.iter().position(|concept| concept == id)?).cloned();
        let name_at = |i: usize| rejection.names.as_ref()?.get(i).filter(|name| !name.is_empty()).cloned();
        let names = rejection.concepts.iter().enumerate().map(|(i, id)| name_at(i).or_else(|| copied(id)).unwrap_or_default());
        let names: Vec<String> = names.collect();
        if (0..names.len()).any(|i| name_at(i).unwrap_or_default() != names[i]) {
            filled = true;
            rejection.names = Some(names);
        }
    }
    let known: HashSet<&String> = file.rejected.iter().map(|rejection| &rejection.id).collect();
    rejected.retain(|rejection| !known.contains(&rejection.id));
    if rejected.is_empty() && !filled && file.merges.len() == merges_before {
        return Ok(());
    }
    file.rejected.extend(rejected);
    write_file_atomic(dir_path, serialize_knowledge_concept_merges_file(&file)).await
}

#[cfg(test)]
#[path = "update_build_test.rs"]
mod update_build_test;
