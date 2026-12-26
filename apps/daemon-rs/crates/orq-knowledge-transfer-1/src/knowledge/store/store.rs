//! Port of apps/daemon/src/knowledge/store/store.ts
use super::entry_file::{parse_entry_file, render_mykg_input, serialize_entry_file};
use super::fs::{is_temp_name, read_text_or_null, remove_if_exists, write_file_atomic, write_file_atomic_mode};
use super::ids::{new_knowledge_collection_id, new_knowledge_entry_id};
use super::normalize::{
    KnowledgeTextSignature, NEAR_DUPLICATE_JACCARD, jaccard, knowledge_content_hash, knowledge_shingles, knowledge_text_signature, may_be_near_duplicate,
    normalize_knowledge_url,
};
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    CreateKnowledgeCollectionRequest, KNOWLEDGE_COLLECTIONS_MAX, KNOWLEDGE_COLORS, KNOWLEDGE_MERGE_MAX_ENTRIES, KNOWLEDGE_SAVE_MAX_ENTRIES,
    KnowledgeCollection, KnowledgeColor, KnowledgeEntry, KnowledgeEntryMeta, KnowledgeEntrySource, KnowledgeErrorCode, KnowledgeLinkState,
    KnowledgeMergeRequest, KnowledgeSaveItem, KnowledgeSaveRequest, KnowledgeSaveResult, KnowledgeSaveStatus, KnowledgeSavedBy,
    UpdateKnowledgeCollectionRequest, UpdateKnowledgeEntryRequest, knowledge_citation, knowledge_merge_keep,
};
use orq_config_3::config_pkg::{
    KNOWLEDGE_ENTRY_LINK_CONTEXT_KEY, KnowledgeCollectionRecordConfig, KnowledgeCollectionsFile, is_knowledge_entry_id, knowledge_collections_path,
    knowledge_entries_dir, knowledge_mykg_input_dir, parse_knowledge_collections_config, read_knowledge_link_context, serialize_knowledge_collections_file,
};
use orq_knowledge_linking_1::knowledge::ports::{KnowledgeEntryChange, KnowledgeEntryChangeKind, KnowledgeEntryMirror, KnowledgeStorePort};
use orq_knowledge_linking_1::knowledge::store::errors::{KnowledgeError, KnowledgeLogger};
use orq_knowledge_linking_1::knowledge::store::validate::{
    check_author, check_body, check_collection_description, check_collection_name, check_handle, check_kind, check_posted_at, check_title, check_url, derive_title,
};
use rt::events::{Emitter, Subscription};
use rt::fs::{MkdirOptions, RmOptions, mkdir, read_file_to_string, readdir, rename, rm};
use rt::path::join;
use rt::{Error, Promise, Result, crypto, date, intl, json, num, str16};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::rc::{Rc, Weak};
use yaml_js::Object;

/// Options of [`KnowledgeStore::open`].
#[derive(Clone, Default)]
pub struct KnowledgeStoreOptions {
    /// The appdir: paths come from the `config_pkg` helpers.
    pub appdir: String,
    /// The graph's own directory (`knowledge_graph_dir`); `None`: the root graph's, the plugin directory.
    pub graph_dir: Option<String>,
    /// Whether another graph already uses this entry or collection id: ids are unique across every graph, so a citation, a tool call by entry
    /// id and a profile's ticked collections need no graph.
    pub id_taken: Option<Rc<dyn Fn(&str) -> bool>>,
    /// `console` when `None`.
    pub logger: Option<Rc<dyn KnowledgeLogger>>,
}

/// What one save request did (the route turns it into a `KnowledgeSaveResponse`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct KnowledgeSaveOutcome {
    pub results: Vec<KnowledgeSaveResult>,
    pub created_collections: Vec<KnowledgeCollection>,
    /// The changes emitted, in order (also delivered to `on_change` listeners).
    pub changes: Vec<KnowledgeEntryChange>,
}

/// An entry a merge could not delete, with why.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KnowledgeMergeNotDeleted {
    pub id: String,
    pub message: String,
}

/// What one merge did (the route turns it into a `KnowledgeMergeResponse`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct KnowledgeMergeOutcome {
    pub kept: KnowledgeEntry,
    /// The kept entry was rewritten (its title, text or collections changed).
    pub kept_changed: bool,
    pub collections_changed: bool,
    pub deleted: Vec<String>,
    /// Entries still there after the edit landed (deleting them failed), with why.
    pub not_deleted: Vec<KnowledgeMergeNotDeleted>,
}

/// One entry in memory: all but its body.
#[derive(Clone)]
struct StoredEntry {
    meta: Rc<KnowledgeEntryMeta>,
    /// Frontmatter keys this build does not know, written back verbatim.
    extra: Rc<Object>,
    signature: Rc<KnowledgeTextSignature>,
    url_key: Option<String>,
}

/// A new entry of a save request, checked and not written yet.
struct PlannedEntry {
    meta: KnowledgeEntryMeta,
    body: String,
    signature: KnowledgeTextSignature,
    shingles: HashSet<u32>,
    url_key: Option<String>,
}

/// What a save request's item becomes.
enum Step {
    /// The planned entry at this index.
    New(usize),
    /// A duplicate of a stored entry: its id, and the collections it gains.
    Existing(String, Vec<String>),
    /// A duplicate of an earlier item of the request: that planned entry's index, and the collections it gains.
    Planned(usize, Vec<String>),
}

/// A stored duplicate that gains collections, its rewrite ready.
struct Relabel {
    id: String,
    stored: StoredEntry,
    meta: Rc<KnowledgeEntryMeta>,
    previous: String,
    next: String,
}

/// An entry file as read: its text, and the body of it.
struct EntryText {
    text: String,
    body: String,
}

/// `<entryId>.md` → the entry id.
fn entry_id_of(name: &str) -> Option<&str> {
    name.strip_suffix(".md").filter(|id| is_knowledge_entry_id(id))
}

/// A collection reference with its blanks collapsed and trimmed.
fn collection_key(reference: &str) -> String {
    str16::trim(&rt::re!(r"\s+", "g").replace(reference, " ")).to_owned()
}

/// The labels of `lists` in order, each once.
fn union<'a>(lists: impl IntoIterator<Item = &'a Vec<String>>) -> Vec<String> {
    lists.into_iter().flatten().collect::<IndexSet<_>>().into_iter().cloned().collect()
}

fn invalid(message: impl Into<String>) -> Error {
    KnowledgeError::new(KnowledgeErrorCode::Invalid, message).into()
}

fn not_found(message: impl Into<String>) -> Error {
    KnowledgeError::new(KnowledgeErrorCode::NotFound, message).into()
}

/// The knowledge base's durable record (spec "Storage"): `entries/<id>.md` (frontmatter + verbatim body), `collections.json`, and the
/// generated myKG input mirror `mykg/input/<id>.md`.
///
/// - Every mutation runs on one serialized chain and validates everything before writing anything. It takes its place in the chain when its
///   future is first polled (`rt::spawn` for a call that is not awaited at once), and from then on finishes even when the future is dropped.
/// - Writes are atomic (hidden temp file + rename); memory changes only after the writes landed.
/// - A malformed entry file is skipped with a warning, never rewritten or deleted (and its mirror file is left alone). An unreadable
///   `collections.json` is moved aside and the store starts with no collections (entries keep their ids, so restoring the file by hand
///   restores the labels). One a newer version wrote is left in place, and collection changes are refused until then.
/// - Change events follow `ports.rs`: `Edited` when a field the mirror carries changed, `Relabelled` for every metadata-only change
///   (collections, and the URL, which myKG never sees).
pub struct KnowledgeStore {
    pub entries_dir: String,
    pub mykg_input_dir: String,
    pub collections_path: String,
    logger: Rc<dyn KnowledgeLogger>,
    id_taken: Rc<dyn Fn(&str) -> bool>,
    entries: RefCell<IndexMap<String, StoredEntry>>,
    /// Ids with a file in `entries/` this build could not read: kept, and their mirror kept too.
    unreadable: RefCell<HashSet<String>>,
    by_hash: RefCell<HashMap<String, String>>,
    by_url: RefCell<HashMap<String, String>>,
    /// sha256 of each mirror file as last written or verified.
    mirror_digest: RefCell<HashMap<String, String>>,
    collections_file: RefCell<Rc<KnowledgeCollectionsFile>>,
    /// Set when `collections.json` was written by a newer version: it is kept as-is and never written.
    collections_read_only: RefCell<Option<String>>,
    meta_cache: RefCell<Option<Rc<[Rc<KnowledgeEntryMeta>]>>>,
    listeners: Emitter<KnowledgeEntryChange>,
    link_state_listeners: Emitter<Vec<String>>,
    /// Settled once every write queued so far is done.
    chain: RefCell<Promise<()>>,
    /// Set by [`Self::retire`]: this store's directory was replaced, so it writes nothing any more.
    retired: Cell<bool>,
    this: Weak<Self>,
}
impl KnowledgeStore {
    /// Load the entries and collections into memory and reconcile the myKG mirror with them.
    pub async fn open(options: KnowledgeStoreOptions) -> Result<Rc<KnowledgeStore>> {
        let graph_dir = options.graph_dir.as_deref();
        let store = Rc::new_cyclic(|this| Self {
            entries_dir: knowledge_entries_dir(&options.appdir, graph_dir),
            mykg_input_dir: knowledge_mykg_input_dir(&options.appdir, graph_dir),
            collections_path: knowledge_collections_path(&options.appdir, graph_dir),
            logger: options.logger.clone().unwrap_or_else(rt::console::console),
            id_taken: options.id_taken.clone().unwrap_or_else(|| Rc::new(|_| false)),
            entries: RefCell::default(),
            unreadable: RefCell::default(),
            by_hash: RefCell::default(),
            by_url: RefCell::default(),
            mirror_digest: RefCell::default(),
            collections_file: RefCell::new(Rc::new(KnowledgeCollectionsFile { version: 1, ..KnowledgeCollectionsFile::default() })),
            collections_read_only: RefCell::default(),
            meta_cache: RefCell::default(),
            listeners: Emitter::new(),
            link_state_listeners: Emitter::new(),
            chain: RefCell::new(Promise::resolved(())),
            retired: Cell::new(false),
            this: this.clone(),
        });
        store.load().await?;
        Ok(store)
    }
    /// Entries whose link state moved (a linking run's verdict). Not a [`KnowledgeEntryChange`]: nothing needs re-linking or re-indexing,
    /// only what shows the state (the UI) refetches.
    pub fn on_link_state_change(&self, listener: Rc<dyn Fn(&[String])>) -> Subscription {
        self.link_state_listeners.on(move |ids| listener(ids))
    }

    // Collections

    /// The collections, in stored order. A colour this build does not know shows as the first; the record keeps it.
    pub fn list_collections(&self) -> Vec<KnowledgeCollection> {
        self.collections_file.borrow().collections.iter().map(to_collection).collect()
    }
    /// Whether this graph uses the entry or collection id (ids are unique across every graph).
    pub fn uses_id(&self, id: &str) -> bool {
        self.entries.borrow().contains_key(id)
            || self.unreadable.borrow().contains(id)
            || self.collections_file.borrow().collections.iter().any(|collection| collection.id == id)
    }
    pub fn get_collection(&self, id: &str) -> Option<KnowledgeCollection> {
        self.collections_file.borrow().collections.iter().find(|collection| collection.id == id).map(to_collection)
    }
    /// A collection by id or by exact (case-insensitive, trimmed) name.
    pub fn resolve_collection(&self, reference: &str) -> Option<KnowledgeCollection> {
        self.get_collection(str16::trim(reference)).or_else(|| {
            let key = collection_key(reference).to_lowercase();
            self.collections_file.borrow().collections.iter().find(|collection| collection.name.to_lowercase() == key).map(to_collection)
        })
    }
    pub async fn create_collection(&self, request: CreateKnowledgeCollectionRequest) -> Result<KnowledgeCollection> {
        self.serialize(async move |store| {
            let name = check_collection_name(&request.name)?;
            let description = check_collection_description(request.description.as_deref())?;
            store.assert_name_free(&name, None)?;
            let file = store.collections_file();
            if file.collections.len() >= KNOWLEDGE_COLLECTIONS_MAX {
                return Err(too_many_collections());
            }
            let at = date::now_iso();
            let record = KnowledgeCollectionRecordConfig {
                id: store.fresh_collection_id(&HashSet::new()),
                name,
                description,
                color: request.color.unwrap_or_else(|| store.next_color(None)).as_str().to_owned(),
                created_at: at.clone(),
                updated_at: at,
                ..KnowledgeCollectionRecordConfig::default()
            };
            let created = to_collection(&record);
            let mut next = (*file).clone();
            next.collections.push(record);
            store.write_collections(Rc::new(next)).await?;
            Ok(created)
        })
        .await
    }
    pub async fn update_collection(&self, id: &str, request: UpdateKnowledgeCollectionRequest) -> Result<KnowledgeCollection> {
        let id = id.to_owned();
        self.serialize(async move |store| {
            let file = store.collections_file();
            let index = file.collections.iter().position(|collection| collection.id == id).ok_or_else(|| not_found("No such collection."))?;
            let current = &file.collections[index];
            let name = request.name.as_deref().map_or_else(|| Ok(current.name.clone()), check_collection_name)?;
            if name.to_lowercase() != current.name.to_lowercase() {
                store.assert_name_free(&name, Some(&id))?;
            }
            let description =
                request.description.as_deref().map_or_else(|| Ok(current.description.clone()), |description| check_collection_description(Some(description)))?;
            let color = request.color.map_or_else(|| current.color.clone(), |color| color.as_str().to_owned());
            if name == current.name && description == current.description && color == current.color {
                return Ok(to_collection(current));
            }
            let mut next = (*file).clone();
            let record = &mut next.collections[index];
            record.name = name;
            record.description = description;
            record.color = color;
            record.updated_at = date::now_iso();
            let updated = to_collection(record);
            store.write_collections(Rc::new(next)).await?;
            Ok(updated)
        })
        .await
    }
    /// Removes the label from every entry (`Relabelled`), then the collection.
    pub async fn delete_collection(&self, id: &str) -> Result<()> {
        let id = id.to_owned();
        self.serialize(async move |store| {
            if !store.collections_file().collections.iter().any(|collection| collection.id == id) {
                return Err(not_found("No such collection."));
            }
            let mut relabelled = Vec::new();
            for stored in store.all_stored() {
                if !stored.meta.collections.contains(&id) {
                    continue;
                }
                let Some(body) = store.read_body(&stored.meta.id).await? else { continue };
                let mut meta = (*stored.meta).clone();
                meta.collections.retain(|collection| *collection != id);
                write_file_atomic(&store.entry_path(&meta.id), serialize_entry_file(&meta, &stored.extra, &body)?).await?;
                relabelled.push(meta.id.clone());
                store.set_stored(StoredEntry { meta: Rc::new(meta), ..stored });
            }
            let mut next = (*store.collections_file()).clone();
            next.collections.retain(|collection| collection.id != id);
            store.write_collections(Rc::new(next)).await?;
            if !relabelled.is_empty() {
                store.listeners.emit(&KnowledgeEntryChange { kind: KnowledgeEntryChangeKind::Relabelled, entry_ids: relabelled });
            }
            Ok(())
        })
        .await
    }

    // Saving

    /// Save one request, all or nothing: every item and new collection is validated (collections resolved, duplicates found) before anything
    /// is written. A duplicate (same normalized URL, same content hash, or near-identical text) keeps the existing entry and gains the item's
    /// collections.
    pub async fn save(&self, request: KnowledgeSaveRequest) -> Result<KnowledgeSaveOutcome> {
        self.serialize(async move |store| store.save_now(request).await).await
    }

    // Editing and deleting (the Knowledge tab)

    /// One edit. Checks every field before writing; writes nothing when nothing changes.
    pub async fn update_entry(&self, id: &str, request: UpdateKnowledgeEntryRequest) -> Result<KnowledgeEntry> {
        let id = id.to_owned();
        self.serialize(async move |store| store.apply_update(&id, request, None).await).await
    }
    pub async fn delete_entry(&self, id: &str) -> Result<()> {
        let id = id.to_owned();
        self.serialize(async move |store| store.remove_entry(&id).await).await
    }
    /// Merge entries into one, on one turn of the chain (nothing else writes in between). Checks the ids, the kept one and the new title and
    /// text before writing anything; then edits the kept entry (the union of every merged entry's collections, its own first; not rewritten
    /// when nothing changes) and deletes the others. A delete that fails after the edit landed is reported in `not_deleted`, not an error, so
    /// the caller can say exactly what happened. `request.session_id` is not read.
    pub async fn merge_entries(&self, request: KnowledgeMergeRequest) -> Result<KnowledgeMergeOutcome> {
        self.serialize(async move |store| store.merge_now(request).await).await
    }
    /// Resolves once every queued write has finished (tests and shutdown).
    pub async fn idle(&self) {
        let chain = self.chain.borrow().clone();
        chain.await;
    }
    /// Runs `task` on the mutation chain: nothing writes an entry, a collection or a mirror file while it runs (an export reads the entries
    /// and collections as one moment). `task` starts when its turn comes, and must not mutate the store.
    pub async fn exclusive<T: 'static>(&self, task: impl Future<Output = Result<T>> + 'static) -> Result<T> {
        self.serialize(async move |_| task.await).await
    }
    /// The graph's directory is about to be replaced (an update from a graph file): every write queued from now on is refused
    /// `KNOWLEDGE_BUSY` instead of landing in the new directory. Call it from an [`Self::exclusive`] task, so nothing is in flight; the store is
    /// then closed and a new one opened.
    pub fn retire(&self) {
        self.retired.set(true);
    }

    // Internals

    /// Runs `work` on the mutation chain: after every write queued before it, and to its end whatever becomes of this future.
    async fn serialize<T: 'static>(&self, work: impl AsyncFnOnce(Rc<Self>) -> Result<T> + 'static) -> Result<T> {
        let closed = || Error::new("the knowledge store is closed");
        let store = self.this.upgrade().ok_or_else(closed)?;
        let before = self.chain.borrow().clone();
        let slot = Rc::new(RefCell::new(None));
        let out = slot.clone();
        let run = rt::spawn(async move {
            before.await;
            // As in JS, a turn never starts on the caller's stack.
            rt::promise::after_microtasks(1).await;
            let result = if store.retired.get() {
                Err(KnowledgeError::new(KnowledgeErrorCode::Busy, "This graph was just updated. Try again.").into())
            } else {
                work(store).await
            };
            *out.borrow_mut() = Some(result);
        });
        *self.chain.borrow_mut() = run.clone();
        run.await;
        slot.take().unwrap_or_else(|| Err(closed()))
    }

    fn collections_file(&self) -> Rc<KnowledgeCollectionsFile> {
        self.collections_file.borrow().clone()
    }

    fn stored(&self, id: &str) -> Option<StoredEntry> {
        self.entries.borrow().get(id).cloned()
    }

    fn all_stored(&self) -> Vec<StoredEntry> {
        self.entries.borrow().values().cloned().collect()
    }

    /// `entry` in memory, under its meta's id.
    fn set_stored(&self, entry: StoredEntry) {
        self.entries.borrow_mut().insert(entry.meta.id.clone(), entry);
        self.meta_cache.take();
    }

    async fn set_link_states(&self, ids: IndexSet<String>, state: KnowledgeLinkState, changed: &mut Vec<String>) -> Result<()> {
        for id in ids {
            let Some(stored) = self.stored(&id).filter(|stored| stored.meta.link_state != state) else { continue };
            let Some(body) = self.read_body(&id).await? else { continue };
            let meta = KnowledgeEntryMeta { link_state: state, ..(*stored.meta).clone() };
            write_file_atomic(&self.entry_path(&id), serialize_entry_file(&meta, &stored.extra, &body)?).await?;
            self.set_stored(StoredEntry { meta: Rc::new(meta), ..stored });
            changed.push(id);
        }
        Ok(())
    }

    async fn save_now(&self, request: KnowledgeSaveRequest) -> Result<KnowledgeSaveOutcome> {
        let items = request.entries;
        if items.is_empty() {
            return Err(invalid("Nothing to save: `entries` is empty."));
        }
        if items.len() > KNOWLEDGE_SAVE_MAX_ENTRIES {
            let message = format!("At most {KNOWLEDGE_SAVE_MAX_ENTRIES} entries per save; split the import into several calls.");
            return Err(KnowledgeError::new(KnowledgeErrorCode::TooLarge, message).into());
        }
        let at = date::now_iso();
        let saved_from = match request.session_id.filter(|id| !id.is_empty()) {
            Some(id) => KnowledgeEntrySource { by: KnowledgeSavedBy::Agent, session_id: Some(id) },
            None => KnowledgeEntrySource { by: KnowledgeSavedBy::User, session_id: None },
        };

        // New collections first (an existing name is reused, not an error).
        let mut created: Vec<KnowledgeCollection> = Vec::new();
        let mut records = self.collections_file().collections.clone();
        let mut taken_ids = HashSet::new();
        for (index, item) in request.new_collections.unwrap_or_default().iter().enumerate() {
            let name = check_collection_name(&item.name)?;
            let description = check_collection_description(Some(&item.description))?;
            if description.is_empty() {
                return Err(invalid(format!("newCollections[{index}] (\"{name}\") needs a one-line description.")));
            }
            if records.iter().any(|record| record.name.to_lowercase() == name.to_lowercase()) {
                continue;
            }
            if records.len() >= KNOWLEDGE_COLLECTIONS_MAX {
                return Err(too_many_collections());
            }
            let record = KnowledgeCollectionRecordConfig {
                id: self.fresh_collection_id(&taken_ids),
                name,
                description,
                color: self.next_color(created.last().map(|collection| collection.color)).as_str().to_owned(),
                created_at: at.clone(),
                updated_at: at.clone(),
                ..KnowledgeCollectionRecordConfig::default()
            };
            taken_ids.insert(record.id.clone());
            created.push(to_collection(&record));
            records.push(record);
        }

        // Validate and dedup every item.
        let mut steps: Vec<Step> = Vec::new();
        let mut planned: Vec<PlannedEntry> = Vec::new();
        for (index, item) in items.iter().enumerate() {
            let step = self.plan_item(item, &format!("entries[{index}]"), &records, &mut planned).await?;
            if let Step::New(index) = step {
                let meta = &mut planned[index].meta;
                meta.saved_at.clone_from(&at);
                meta.updated_at.clone_from(&at);
                meta.saved_from = saved_from.clone();
            }
            steps.push(step);
        }
        // A later duplicate of an item in this request adds its collections to that new entry.
        for step in &steps {
            if let Step::Planned(index, add) = step {
                let meta = &mut planned[*index].meta;
                meta.collections = union([&meta.collections, add]);
            }
        }
        // Existing duplicates: the union of every item's collections, per entry.
        let mut additions: IndexMap<&str, IndexSet<String>> = IndexMap::new();
        for step in &steps {
            if let Step::Existing(id, add) = step {
                let set = additions.entry(id).or_insert_with(|| self.stored(id).map(|stored| stored.meta.collections.iter().cloned().collect()).unwrap_or_default());
                set.extend(add.iter().cloned());
            }
        }
        let relabels = self.plan_relabels(additions, &at).await?;

        // Write: collections, then new entries (file, then mirror), then relabelled duplicates. Any failure undoes what this request wrote,
        // so memory and events see all of it or none.
        let collections_before = self.collections_file();
        let mut written: Vec<&str> = Vec::new();
        let mut rewritten: Vec<&Relabel> = Vec::new();
        let writing = async {
            if !created.is_empty() {
                self.write_collections(Rc::new(KnowledgeCollectionsFile { collections: records, ..(*collections_before).clone() })).await?;
            }
            for plan in &planned {
                write_file_atomic(&self.entry_path(&plan.meta.id), serialize_entry_file(&plan.meta, &Object::new(), &plan.body)?).await?;
                written.push(&plan.meta.id);
                self.write_mirror(&plan.meta, &plan.body).await?;
            }
            for relabel in &relabels {
                write_file_atomic(&self.entry_path(&relabel.id), &relabel.next).await?;
                rewritten.push(relabel);
            }
            Ok(())
        };
        if let Err(error) = writing.await {
            for relabel in rewritten {
                let _ = write_file_atomic(&self.entry_path(&relabel.id), &relabel.previous).await;
            }
            for id in written {
                let _ = remove_if_exists(&self.entry_path(id)).await;
                let _ = remove_if_exists(&self.mirror_path(id)).await;
                self.mirror_digest.borrow_mut().remove(id);
            }
            if !Rc::ptr_eq(&self.collections_file(), &collections_before) {
                let _ = self.write_collections(collections_before).await;
            }
            return Err(error);
        }
        let added: Vec<String> = planned.iter().map(|plan| plan.meta.id.clone()).collect();
        for plan in planned {
            self.index(&plan.meta.id, &plan.meta.content_hash, plan.url_key.as_deref());
            self.set_stored(StoredEntry { meta: Rc::new(plan.meta), extra: Rc::default(), signature: Rc::new(plan.signature), url_key: plan.url_key });
        }
        let mut relabelled = Vec::new();
        for relabel in relabels {
            self.set_stored(StoredEntry { meta: relabel.meta, ..relabel.stored });
            relabelled.push(relabel.id);
        }

        let results = steps.iter().map(|step| {
            let (id, status) = match step {
                Step::New(index) => (&added[*index], KnowledgeSaveStatus::Saved),
                Step::Planned(index, _) => (&added[*index], KnowledgeSaveStatus::Duplicate),
                Step::Existing(id, _) => (id, KnowledgeSaveStatus::Duplicate),
            };
            let meta = self.get_meta(id).unwrap_or_default();
            KnowledgeSaveResult {
                entry_id: id.clone(),
                status,
                title: meta.title.clone(),
                collections: meta.collections.clone(),
                citation: knowledge_citation(&*meta),
                ..KnowledgeSaveResult::default()
            }
        });
        let results = results.collect();
        let mut changes = Vec::new();
        if !added.is_empty() {
            changes.push(KnowledgeEntryChange { kind: KnowledgeEntryChangeKind::Added, entry_ids: added });
        }
        if !relabelled.is_empty() {
            changes.push(KnowledgeEntryChange { kind: KnowledgeEntryChangeKind::Relabelled, entry_ids: relabelled });
        }
        for change in &changes {
            self.listeners.emit(change);
        }
        Ok(KnowledgeSaveOutcome { results, created_collections: created, changes })
    }

    /// Checks one item of a save request and finds what it duplicates; a new entry is added to `planned`, without what the request's entries
    /// share (when and by whom they are saved).
    async fn plan_item(&self, item: &KnowledgeSaveItem, at: &str, records: &[KnowledgeCollectionRecordConfig], planned: &mut Vec<PlannedEntry>) -> Result<Step> {
        let body = check_body(&item.body, at)?;
        let title = match item.title.as_deref().filter(|title| !str16::trim(title).is_empty()) {
            Some(title) => check_title(title, at)?,
            None => derive_title(&body),
        };
        if item.collections.is_empty() {
            return Err(invalid(format!("{at}: name at least one collection. {}", valid_names_hint(records))));
        }
        let mut collections: Vec<String> = Vec::new();
        for reference in &item.collections {
            let key = collection_key(reference);
            let record =
                records.iter().find(|record| record.id == key).or_else(|| records.iter().find(|record| record.name.to_lowercase() == key.to_lowercase()));
            let Some(record) = record else {
                let message = format!(
                    "{at}: no collection \"{}\". {} To make a new one, pass it in newCollections with a description.",
                    str16::slice(reference, 0, 80),
                    valid_names_hint(records)
                );
                return Err(KnowledgeError::new(KnowledgeErrorCode::UnknownCollection, message).into());
            };
            if !collections.contains(&record.id) {
                collections.push(record.id.clone());
            }
        }
        let url = check_url(item.url.as_deref(), at)?;
        let url_key = url.as_deref().and_then(normalize_knowledge_url);
        let content_hash = knowledge_content_hash(&body);
        let shingles = knowledge_shingles(&body);
        let signature = knowledge_text_signature(&shingles);

        if let Some(existing) = self.find_duplicate(url_key.as_deref(), &content_hash, &signature, &shingles).await? {
            return Ok(Step::Existing(existing, collections));
        }
        let earlier = planned.iter().position(|plan| {
            (url_key.is_some() && plan.url_key == url_key)
                || plan.meta.content_hash == content_hash
                || (may_be_near_duplicate(&plan.signature, &signature) && jaccard(&plan.shingles, &shingles) >= NEAR_DUPLICATE_JACCARD)
        });
        if let Some(earlier) = earlier {
            return Ok(Step::Planned(earlier, collections));
        }
        let mut id = new_knowledge_entry_id();
        while self.entries.borrow().contains_key(&id)
            || self.unreadable.borrow().contains(&id)
            || planned.iter().any(|plan| plan.meta.id == id)
            || (self.id_taken)(&id)
        {
            id = new_knowledge_entry_id();
        }
        let meta = KnowledgeEntryMeta {
            id,
            title,
            kind: check_kind(item.kind.as_deref(), at)?,
            author: check_author(item.author.as_deref(), at)?,
            handle: check_handle(item.handle.as_deref(), at)?,
            url,
            posted_at: check_posted_at(item.posted_at.as_deref(), at)?,
            collections,
            content_hash,
            link_state: KnowledgeLinkState::Pending,
            ..KnowledgeEntryMeta::default()
        };
        planned.push(PlannedEntry { meta, body, signature, shingles, url_key });
        Ok(Step::New(planned.len() - 1))
    }

    /// Relabelled duplicates are read (and their rewrite prepared) before anything is written.
    async fn plan_relabels(&self, additions: IndexMap<&str, IndexSet<String>>, at: &str) -> Result<Vec<Relabel>> {
        let mut relabels = Vec::new();
        for (id, set) in additions {
            let Some(stored) = self.stored(id).filter(|stored| set.len() != stored.meta.collections.len()) else { continue };
            let Some(current) = self.read_entry_text(id).await? else { continue };
            let meta = KnowledgeEntryMeta { collections: set.into_iter().collect(), updated_at: at.to_owned(), ..(*stored.meta).clone() };
            let next = serialize_entry_file(&meta, &stored.extra, &current.body)?;
            relabels.push(Relabel { id: id.to_owned(), stored, meta: Rc::new(meta), previous: current.text, next });
        }
        Ok(relabels)
    }

    /// One edit, already on the chain. Checks every field before writing; writes nothing when nothing changes. `collection_ids` (a merge's
    /// union) sets the collections as they are, where `request.collections` resolves names and ids.
    async fn apply_update(&self, id: &str, request: UpdateKnowledgeEntryRequest, collection_ids: Option<Vec<String>>) -> Result<KnowledgeEntry> {
        let at = "entry";
        let stored = self.stored(id).ok_or_else(|| not_found("No such entry."))?;
        let current_body = self.read_body(id).await?.ok_or_else(|| not_found("No such entry."))?;
        let before = &*stored.meta;
        let body = request.body.as_deref().map_or_else(|| Ok(current_body.clone()), |body| check_body(body, at))?;
        let mut collections = collection_ids.unwrap_or_else(|| before.collections.clone());
        if let Some(references) = &request.collections {
            collections = Vec::new();
            for reference in references {
                // By id (the Knowledge tab) or by name (an agent's knowledge_update), as saving resolves them.
                let Some(collection) = self.resolve_collection(reference) else {
                    let hint = valid_names_hint(&self.collections_file().collections);
                    let message = format!("No collection \"{}\". {hint}", str16::slice(reference, 0, 80));
                    return Err(KnowledgeError::new(KnowledgeErrorCode::UnknownCollection, message).into());
                };
                if !collections.contains(&collection.id) {
                    collections.push(collection.id);
                }
            }
        }
        let body_changed = body != current_body;
        let content_hash = if body_changed { knowledge_content_hash(&body) } else { before.content_hash.clone() };
        /// The stored value, or the new one checked.
        fn field(new: &Option<Option<String>>, stored: &Option<String>, check: fn(Option<&str>, &str) -> Result<Option<String>>, at: &str) -> Result<Option<String>> {
            new.as_ref().map_or_else(|| Ok(stored.clone()), |new| check(new.as_deref(), at))
        }
        let mut meta = KnowledgeEntryMeta {
            title: request.title.as_deref().map_or_else(|| Ok(before.title.clone()), |title| check_title(title, at))?,
            kind: request.kind.as_deref().map_or_else(|| Ok(before.kind.clone()), |kind| check_kind(Some(kind), at))?,
            author: field(&request.author, &before.author, check_author, at)?,
            handle: field(&request.handle, &before.handle, check_handle, at)?,
            url: field(&request.url, &before.url, check_url, at)?,
            posted_at: field(&request.posted_at, &before.posted_at, check_posted_at, at)?,
            collections,
            content_hash,
            ..before.clone()
        };
        let edited = body_changed
            || meta.title != before.title
            || meta.kind != before.kind
            || meta.author != before.author
            || meta.handle != before.handle
            || meta.posted_at != before.posted_at;
        let relabelled = meta.url != before.url || meta.collections != before.collections;
        if !edited && !relabelled {
            return Ok(KnowledgeEntry { meta: before.clone(), body: current_body });
        }
        meta.updated_at = date::now_iso();
        // An edit is linked again: the linking-context version it was linked with no longer holds (the run that links it records its own,
        // `set_link_context`).
        let mut extra = stored.extra.clone();
        if edited {
            meta.link_state = KnowledgeLinkState::Pending;
            if extra.contains_key(KNOWLEDGE_ENTRY_LINK_CONTEXT_KEY) {
                Rc::make_mut(&mut extra).shift_remove(KNOWLEDGE_ENTRY_LINK_CONTEXT_KEY);
            }
        }
        write_file_atomic(&self.entry_path(id), serialize_entry_file(&meta, &extra, &body)?).await?;
        let signature = if body_changed { Rc::new(knowledge_text_signature(&knowledge_shingles(&body))) } else { stored.signature.clone() };
        let url_key = meta.url.as_deref().and_then(normalize_knowledge_url);
        let meta = Rc::new(meta);
        self.unindex(id, &before.content_hash, stored.url_key.as_deref());
        self.set_stored(StoredEntry { meta: meta.clone(), extra, signature, url_key: url_key.clone() });
        self.index(id, &meta.content_hash, url_key.as_deref());
        if edited {
            self.write_mirror(&meta, &body).await?;
        }
        let kind = if edited { KnowledgeEntryChangeKind::Edited } else { KnowledgeEntryChangeKind::Relabelled };
        self.listeners.emit(&KnowledgeEntryChange { kind, entry_ids: vec![id.to_owned()] });
        Ok(KnowledgeEntry { meta: (*meta).clone(), body })
    }

    /// One delete, already on the chain.
    async fn remove_entry(&self, id: &str) -> Result<()> {
        let stored = self.stored(id).ok_or_else(|| not_found("No such entry."))?;
        remove_if_exists(&self.entry_path(id)).await?;
        remove_if_exists(&self.mirror_path(id)).await?;
        self.mirror_digest.borrow_mut().remove(id);
        self.unindex(id, &stored.meta.content_hash, stored.url_key.as_deref());
        self.entries.borrow_mut().shift_remove(id);
        self.meta_cache.take();
        self.listeners.emit(&KnowledgeEntryChange { kind: KnowledgeEntryChangeKind::Deleted, entry_ids: vec![id.to_owned()] });
        Ok(())
    }

    async fn merge_now(&self, request: KnowledgeMergeRequest) -> Result<KnowledgeMergeOutcome> {
        let ids = &request.ids;
        if ids.len() < 2 || ids.len() > KNOWLEDGE_MERGE_MAX_ENTRIES {
            return Err(invalid(format!("A merge takes 2 to {KNOWLEDGE_MERGE_MAX_ENTRIES} entry ids.")));
        }
        if let Some((_, repeated)) = ids.iter().enumerate().find(|(index, id)| ids[..*index].contains(id)) {
            return Err(invalid(format!("Entry {} is named twice.", str16::slice(repeated, 0, 80))));
        }
        let keep = request.keep.as_ref().map(|keep| ids.iter().position(|id| id == keep).ok_or_else(|| invalid("keep must be one of the ids merged.")));
        let keep = keep.transpose()?;
        let find = |id: &String| self.get_meta(id).ok_or_else(|| not_found(format!("No such entry: {}.", str16::slice(id, 0, 80))));
        let metas = ids.iter().map(find).collect::<Result<Vec<_>>>()?;
        let kept = keep.map(|index| &metas[index]).or_else(|| knowledge_merge_keep(&metas)).unwrap_or(&metas[0]);
        let others = || metas.iter().filter(|meta| meta.id != kept.id);
        // Ids as they are (a label whose collection is gone stays, as on the entries merged).
        let collections = union(std::iter::once(kept).chain(others()).map(|meta| &meta.collections));
        let edit = UpdateKnowledgeEntryRequest { title: request.title, body: request.body, ..UpdateKnowledgeEntryRequest::default() };
        let entry = self.apply_update(&kept.id, edit, Some(collections)).await?;
        // A write replaces the stored meta; no change leaves it as it was.
        let kept_changed = !self.get_meta(&kept.id).is_some_and(|meta| Rc::ptr_eq(&meta, kept));
        let mut deleted = Vec::new();
        let mut not_deleted = Vec::new();
        for other in others() {
            match self.remove_entry(&other.id).await {
                Ok(()) => deleted.push(other.id.clone()),
                Err(error) => {
                    self.logger.error(&format!("knowledge: merging into {}, {} could not be deleted ({})", kept.id, other.id, error.message()));
                    let message = if error.is::<KnowledgeError>() { error.message() } else { "It could not be deleted." };
                    not_deleted.push(KnowledgeMergeNotDeleted { id: other.id.clone(), message: message.to_owned() });
                }
            }
        }
        Ok(KnowledgeMergeOutcome {
            kept_changed,
            collections_changed: entry.meta.collections.join(",") != kept.collections.join(","),
            kept: entry,
            deleted,
            not_deleted,
        })
    }

    fn entry_path(&self, id: &str) -> String {
        join(&[&self.entries_dir, &format!("{id}.md")])
    }

    fn mirror_path(&self, id: &str) -> String {
        join(&[&self.mykg_input_dir, &format!("{id}.md")])
    }

    async fn read_body(&self, id: &str) -> Result<Option<String>> {
        Ok(self.read_entry_text(id).await?.map(|entry| entry.body))
    }

    /// The entry file's text and body; `None` when it is gone or no longer parses.
    async fn read_entry_text(&self, id: &str) -> Result<Option<EntryText>> {
        let Some(text) = read_text_or_null(&self.entry_path(id)).await? else { return Ok(None) };
        match parse_entry_file(&text, id) {
            Ok(parsed) => Ok(Some(EntryText { body: parsed.body, text })),
            Err(error) => {
                self.logger.warn(&format!("knowledge: entry {id} became unreadable ({})", error.message()));
                Ok(None)
            }
        }
    }

    /// Writes the mirror file only when its bytes change.
    async fn write_mirror(&self, meta: &KnowledgeEntryMeta, body: &str) -> Result<()> {
        let content = render_mykg_input(meta, body);
        let digest = crypto::sha256_hex(&content);
        if self.mirror_digest.borrow().get(&meta.id) == Some(&digest) {
            return Ok(());
        }
        write_file_atomic_mode(&self.mirror_path(&meta.id), &content, 0o644).await?;
        self.mirror_digest.borrow_mut().insert(meta.id.clone(), digest);
        Ok(())
    }

    fn index(&self, id: &str, hash: &str, url_key: Option<&str>) {
        self.by_hash.borrow_mut().entry(hash.to_owned()).or_insert_with(|| id.to_owned());
        if let Some(url_key) = json::non_empty(url_key) {
            self.by_url.borrow_mut().entry(url_key.to_owned()).or_insert_with(|| id.to_owned());
        }
    }

    fn unindex(&self, id: &str, hash: &str, url_key: Option<&str>) {
        let entries = self.entries.borrow();
        let another = |same: &dyn Fn(&StoredEntry) -> bool| entries.values().find(|other| other.meta.id != id && same(other)).map(|other| other.meta.id.clone());
        let mut by_hash = self.by_hash.borrow_mut();
        if by_hash.get(hash).is_some_and(|of| of == id) {
            by_hash.remove(hash);
            if let Some(other) = another(&|other| other.meta.content_hash == hash) {
                by_hash.insert(hash.to_owned(), other);
            }
        }
        let Some(url_key) = json::non_empty(url_key) else { return };
        let mut by_url = self.by_url.borrow_mut();
        if by_url.get(url_key).is_some_and(|of| of == id) {
            by_url.remove(url_key);
            if let Some(other) = another(&|other| other.url_key.as_deref() == Some(url_key)) {
                by_url.insert(url_key.to_owned(), other);
            }
        }
    }

    async fn find_duplicate(&self, url_key: Option<&str>, hash: &str, signature: &KnowledgeTextSignature, shingles: &HashSet<u32>) -> Result<Option<String>> {
        let known = json::non_empty(url_key).and_then(|url_key| self.by_url.borrow().get(url_key).cloned());
        if let Some(known) = known.or_else(|| self.by_hash.borrow().get(hash).cloned()) {
            return Ok(Some(known));
        }
        let near: Vec<String> = {
            let entries = self.entries.borrow();
            entries.values().filter(|stored| may_be_near_duplicate(&stored.signature, signature)).map(|stored| stored.meta.id.clone()).collect()
        };
        for id in near {
            let body = self.read_body(&id).await?;
            if body.is_some_and(|body| jaccard(&knowledge_shingles(&body), shingles) >= NEAR_DUPLICATE_JACCARD) {
                return Ok(Some(id));
            }
        }
        Ok(None)
    }

    fn assert_name_free(&self, name: &str, except_id: Option<&str>) -> Result<()> {
        let file = self.collections_file();
        let clash = file.collections.iter().find(|collection| Some(collection.id.as_str()) != except_id && collection.name.to_lowercase() == name.to_lowercase());
        match clash {
            Some(clash) => {
                let message = format!("A collection named \"{}\" already exists.", clash.name);
                Err(KnowledgeError::new(KnowledgeErrorCode::CollectionExists, message).into())
            }
            None => Ok(()),
        }
    }

    fn fresh_collection_id(&self, taken: &HashSet<String>) -> String {
        let file = self.collections_file();
        loop {
            let id = new_knowledge_collection_id();
            if !file.collections.iter().any(|collection| collection.id == id) && !taken.contains(&id) && !(self.id_taken)(&id) {
                return id;
            }
        }
    }

    /// Round-robin through the palette, continuing from the most recently created collection (`pending`: the last one of a request).
    fn next_color(&self, pending: Option<KnowledgeColor>) -> KnowledgeColor {
        let file = self.collections_file();
        let newest = || file.collections.iter().max_by(|a, b| intl::locale_compare(&a.created_at, &b.created_at));
        let last = pending.or_else(|| KnowledgeColor::from_name(&newest()?.color));
        let next = last.and_then(|last| KNOWLEDGE_COLORS.iter().position(|color| *color == last)).map_or(0, |index| index + 1);
        KNOWLEDGE_COLORS[next % KNOWLEDGE_COLORS.len()]
    }

    async fn write_collections(&self, file: Rc<KnowledgeCollectionsFile>) -> Result<()> {
        let read_only = self.collections_read_only.borrow().clone();
        if let Some(message) = read_only {
            return Err(KnowledgeError::with_status(KnowledgeErrorCode::Invalid, message, 409).into());
        }
        let text = json::stringify_pretty(&serialize_knowledge_collections_file(&file), 2);
        write_file_atomic(&self.collections_path, format!("{text}\n")).await?;
        *self.collections_file.borrow_mut() = file;
        Ok(())
    }

    async fn load(&self) -> Result<()> {
        mkdir(&self.entries_dir, MkdirOptions::RECURSIVE).await?;
        mkdir(&self.mykg_input_dir, MkdirOptions::RECURSIVE).await?;
        self.load_collections().await?;
        let mut names = readdir(&self.entries_dir).await?;
        rt::sort::sort(&mut names);
        for name in names {
            let path = join(&[&self.entries_dir, &name]);
            if is_temp_name(&name) {
                let _ = rm(&path, RmOptions::FORCE).await;
                continue;
            }
            let Some(id) = entry_id_of(&name) else { continue };
            let text = match read_file_to_string(&path).await {
                Ok(text) => text,
                Err(error) => {
                    self.unreadable.borrow_mut().insert(id.to_owned());
                    self.logger.warn(&format!("knowledge: skipped entry {id} ({})", error.code().unwrap_or("unreadable")));
                    continue;
                }
            };
            if let Err(error) = self.load_entry(id, &text).await {
                self.unreadable.borrow_mut().insert(id.to_owned());
                self.logger.warn(&format!("knowledge: skipped malformed entry {id} ({})", error.message()));
            }
        }
        // Orphans: mirror files with no entry file at all (an unreadable entry keeps its mirror).
        for name in readdir(&self.mykg_input_dir).await? {
            let path = join(&[&self.mykg_input_dir, &name]);
            if is_temp_name(&name) {
                let _ = rm(&path, RmOptions::FORCE).await;
                continue;
            }
            if !name.ends_with(".md") || entry_id_of(&name).is_some_and(|id| self.entries.borrow().contains_key(id) || self.unreadable.borrow().contains(id)) {
                continue;
            }
            if let Err(error) = rm(&path, RmOptions::FORCE).await {
                self.logger.warn(&format!("knowledge: could not remove orphan mirror file {name} ({})", error.message()));
            }
        }
        self.meta_cache.take();
        Ok(())
    }

    async fn load_entry(&self, id: &str, text: &str) -> Result<()> {
        let parsed = parse_entry_file(text, id)?;
        let meta = Rc::new(parsed.meta);
        let url_key = meta.url.as_deref().and_then(normalize_knowledge_url);
        let signature = Rc::new(knowledge_text_signature(&knowledge_shingles(&parsed.body)));
        self.set_stored(StoredEntry { meta: meta.clone(), extra: Rc::new(parsed.extra), signature, url_key: url_key.clone() });
        self.index(id, &meta.content_hash, url_key.as_deref());
        self.reconcile_mirror(&meta, &parsed.body).await
    }

    async fn reconcile_mirror(&self, meta: &KnowledgeEntryMeta, body: &str) -> Result<()> {
        let content = render_mykg_input(meta, body);
        let digest = crypto::sha256_hex(&content);
        let path = self.mirror_path(&meta.id);
        if read_text_or_null(&path).await?.as_ref() != Some(&content) {
            write_file_atomic_mode(&path, &content, 0o644).await?;
        }
        self.mirror_digest.borrow_mut().insert(meta.id.clone(), digest);
        Ok(())
    }

    async fn load_collections(&self) -> Result<()> {
        let Some(text) = read_text_or_null(&self.collections_path).await? else { return Ok(()) };
        let raw = json::parse(&text);
        let version = raw.as_ref().ok().and_then(|raw| raw.get("version")?.as_f64()).filter(|version| *version > 1.0);
        if let Some(version) = version {
            // Not damage: a newer build's format. Moving it aside would let the next write replace it.
            let message = format!(
                "collections.json was written by a newer version of Orquester (version {}); collections can't be changed until Orquester is updated.",
                num::to_string(version)
            );
            self.logger.error(&format!("knowledge: {message}"));
            *self.collections_read_only.borrow_mut() = Some(message);
            return Ok(());
        }
        match raw.and_then(|raw| parse_knowledge_collections_config(&raw)) {
            Ok(file) => {
                if !file.rejected.is_empty() {
                    self.logger.warn(&format!("knowledge: {} collection record(s) could not be read; kept as-is", file.rejected.len()));
                }
                *self.collections_file.borrow_mut() = Rc::new(file);
                Ok(())
            }
            Err(error) => {
                let aside = format!("{}.corrupt-{}", self.collections_path, date::now());
                self.logger.error(&format!("knowledge: collections.json is unreadable ({}); moved to {aside}", error.message()));
                rename(&self.collections_path, &aside).await
            }
        }
    }
}

fn too_many_collections() -> Error {
    invalid(format!("There can be at most {KNOWLEDGE_COLLECTIONS_MAX} collections."))
}

fn valid_names_hint(records: &[KnowledgeCollectionRecordConfig]) -> String {
    if records.is_empty() {
        return "There are no collections yet.".to_owned();
    }
    let names: Vec<String> = records.iter().map(|record| format!("\"{}\"", record.name)).collect();
    format!("Valid collections: {}.", names.join(", "))
}

/// The linking-context version among an entry's extra keys.
fn link_context_of(extra: &Object) -> Option<i64> {
    let version = extra.get(KNOWLEDGE_ENTRY_LINK_CONTEXT_KEY)?;
    read_knowledge_link_context(&serde_json::Map::from_iter([(KNOWLEDGE_ENTRY_LINK_CONTEXT_KEY.to_owned(), version.to_json())]))
}

/// A colour this build does not know (a newer build's palette key) shows as the first; the record keeps it.
fn to_collection(record: &KnowledgeCollectionRecordConfig) -> KnowledgeCollection {
    KnowledgeCollection {
        id: record.id.clone(),
        name: record.name.clone(),
        description: record.description.clone(),
        color: KnowledgeColor::from_name(&record.color).unwrap_or(KNOWLEDGE_COLORS[0]),
        created_at: record.created_at.clone(),
        updated_at: record.updated_at.clone(),
    }
}
impl KnowledgeEntryMirror for KnowledgeStore {
    fn list_meta(&self) -> Rc<[Rc<KnowledgeEntryMeta>]> {
        self.meta_cache.borrow_mut().get_or_insert_with(|| self.entries.borrow().values().map(|entry| entry.meta.clone()).collect()).clone()
    }
    fn mykg_input_dir(&self) -> &str {
        &self.mykg_input_dir
    }
}
#[async_trait(?Send)]
impl KnowledgeStorePort for KnowledgeStore {
    /// The same `Rc` until the entry is rewritten.
    fn get_meta(&self, id: &str) -> Option<Rc<KnowledgeEntryMeta>> {
        self.entries.borrow().get(id).map(|entry| entry.meta.clone())
    }
    async fn get_entry(&self, id: &str) -> Result<Option<KnowledgeEntry>> {
        if !self.entries.borrow().contains_key(id) {
            return Ok(None);
        }
        let Some(text) = read_text_or_null(&self.entry_path(id)).await? else { return Ok(None) };
        let entry = parse_entry_file(&text, id).and_then(|parsed| {
            // Memory is the truth for metadata (it changes only after a write landed).
            let meta = self.get_meta(id).ok_or_else(|| Error::type_error("Cannot read properties of undefined (reading 'meta')"))?;
            Ok(KnowledgeEntry { meta: (*meta).clone(), body: parsed.body })
        });
        Ok(entry.map_err(|error| self.logger.warn(&format!("knowledge: entry {id} became unreadable ({})", error.message()))).ok())
    }
    async fn set_link_state(&self, ids: &[String], state: KnowledgeLinkState) -> Result<()> {
        let ids: IndexSet<String> = ids.iter().cloned().collect();
        self.serialize(async move |store| {
            let mut changed = Vec::new();
            let result = store.set_link_states(ids, state, &mut changed).await;
            // Also after a failure: what was written before it did change.
            if !changed.is_empty() {
                store.link_state_listeners.emit(&changed);
            }
            result
        })
        .await
    }
    fn link_context(&self, id: &str) -> Option<i64> {
        link_context_of(&self.entries.borrow().get(id)?.extra)
    }
    /// The frontmatter's `linkContext` (phase 2 spec, "Context version"), kept with the entry's extra keys so every later rewrite carries it.
    /// No change event: nothing needs re-linking or re-indexing.
    async fn set_link_context(&self, ids: &[String], version: i64) -> Result<()> {
        let ids: IndexSet<String> = ids.iter().cloned().collect();
        self.serialize(async move |store| {
            for id in ids {
                let Some(stored) = store.stored(&id).filter(|stored| link_context_of(&stored.extra) != Some(version)) else { continue };
                let Some(body) = store.read_body(&id).await? else { continue };
                let mut extra = (*stored.extra).clone();
                extra.insert(KNOWLEDGE_ENTRY_LINK_CONTEXT_KEY.to_owned(), version.into());
                write_file_atomic(&store.entry_path(&id), serialize_entry_file(&stored.meta, &extra, &body)?).await?;
                store.entries.borrow_mut().insert(id, StoredEntry { extra: Rc::new(extra), ..stored });
            }
            Ok(())
        })
        .await
    }
    fn on_change(&self, listener: Rc<dyn Fn(&KnowledgeEntryChange)>) -> Subscription {
        self.listeners.on(move |change| listener(change))
    }
}

#[cfg(test)]
#[path = "store_test.rs"]
mod store_test;
