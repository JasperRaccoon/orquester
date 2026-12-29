//! Port of apps/daemon/src/knowledge/graphs.ts
//!
//! Knowledge Graph plugin: the graphs: several independent
//! knowledge bases side by side.
//!
//! - Every graph directory describes itself: its record is `graph.json` inside it. There is no central list to lose; the graphs are the directories that
//!   hold a record or data.
//! - The **root graph** is the knowledge base from before graphs existed. Its files are the plugin directory itself and are never moved; its id is fixed
//!   (`KNOWLEDGE_ROOT_GRAPH_ID`). Every other graph lives in `graphs/<graphId>/` with the same layout.
//! - First start of a build with graphs (no `graphs/` directory yet): `graphs/` is created and the root record written, named "Main" and open to chats
//!   without a profile, exactly as the single knowledge base behaved.
//! - A graph whose record is missing or unreadable is still a graph, and comes back **private** (it fails closed): a directory under `graphs/` named like
//!   a graph id, named after its id; the plugin directory when it holds entries or collections, had an unreadable record, or no other graph is left. An
//!   unreadable record is copied aside before a new one replaces it. A directory with no record at all and nothing saved is no graph.
//!   [`KnowledgeGraphRegistry::notices`] says what happened.
//! - Deleting a graph is permanent. Its record is marked first (`deletedAt`), and a graph in `graphs/` is moved aside in one step (`graphs/.deleted-…`)
//!   before its files go, so a daemon that stops half-way finishes the deletion at its next start instead of bringing the graph back. What an update of
//!   it left aside goes first. Deleting the root graph removes only that graph's own files (never `runtime/` or `graphs/`), its record last.
//! - At least one graph always exists; at most `KNOWLEDGE_GRAPHS_MAX`.
//! - A graph made from a graph file (`transfer/graph_file.rs`) is unpacked in `graphs/.transfer-…`, which is never read as a graph, and becomes one in a
//!   single rename ([`KnowledgeGraphRegistry::adopt_imported`]). What an import or export that did not finish left there is removed at the next start.
//! - A graph is linked with the prompts its record names (`prompts`), else by its place: the root graph with the original prompts, every other graph with
//!   the subject-neutral ones. An imported graph's record names them, so it keeps the set it was built with.
//! - Lineage: a graph's `lineageId` is minted the first time it is exported ([`KnowledgeGraphRegistry::ensure_lineage_id`]) or imported; a copy also
//!   records its source's (`sourceLineageId`) and that it came from an import.
//! - An update of a copy replaces its directory in two renames ([`KnowledgeGraphRegistry::replace_graph_dir`]): the copy's directory goes aside to
//!   `graphs/.replaced-<graphId>-<ms>`, the new one takes its place, the aside one is removed. A daemon that stopped between the renames finds the aside
//!   directory and no graph directory at its next start, and puts the copy back; one that stopped after them removes the aside directory.
//!
//! Order: the root graph first, then oldest first. The first is the default graph.
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    CreateKnowledgeGraphRequest, KNOWLEDGE_GRAPH_DESCRIPTION_MAX, KNOWLEDGE_GRAPH_NAME_MAX, KNOWLEDGE_GRAPH_SUBJECT_MAX, KNOWLEDGE_GRAPHS_MAX, KnowledgeErrorCode,
    KnowledgeGraphInfo, KnowledgeGraphPrompts, UpdateKnowledgeGraphRequest,
};
use orq_config_3::config_pkg::{
    KNOWLEDGE_GRAPH_ID_PATTERN, KNOWLEDGE_GRAPH_NEUTRAL_PROMPTS, KNOWLEDGE_GRAPH_ORIGINAL_PROMPTS, KNOWLEDGE_GRAPH_TRANSFER_PREFIX, KNOWLEDGE_ROOT_GRAPH_ID,
    KnowledgeGraphRecordConfig, is_knowledge_graph_id, knowledge_graph_dir, knowledge_graph_plugin_dir, knowledge_graph_record_path, knowledge_graphs_dir,
    parse_knowledge_graph_record,
};
use orq_knowledge_linking_1::knowledge::store::errors::{KnowledgeError, KnowledgeLogger, invalid};
use orq_knowledge_transfer_1::knowledge::search::text::one_line;
use orq_knowledge_linking_1::knowledge::store::fs::{read_text_or_null, write_file_atomic};
use orq_knowledge_linking_1::knowledge::store::validate::head_units;
use orq_knowledge_transfer_1::knowledge::store::ids::{new_knowledge_graph_id, new_knowledge_lineage_id};
use orq_knowledge_transfer_1::knowledge::transfer::graph_file::UnpackedGraphRecord;
use rt::console::console;
use rt::date::Date;
use rt::fs::{MkdirOptions, RmOptions, copy_file, mkdir, readdir, rename, rm, stat};
use rt::path::join;
use rt::{Error, Promise, Result, intl, json, num, re, sort, str16};
use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::rc::Rc;

/// The root graph's name when its record is first written.
pub const KNOWLEDGE_ROOT_GRAPH_NAME: &str = "Main";

/// A graph's own files and directories, as they sit in its directory (the plugin directory for the root graph): what deleting the root graph removes.
/// `graph.json` goes last.
pub const KNOWLEDGE_GRAPH_OWN_FILES: &[&str] = &[
    "entries",
    "collections.json",
    "index",
    "mykg",
    "mykg-home",
    "state.json",
    "concept-merges.json",
    "pair-checks.json",
    "pair-checks",
    "cluster-labels.json",
    "concept-summaries.json",
    "concept-families.json",
    "origin.json",
];

/// A graph directory moved aside to be deleted: never read as a graph, removed at the next start if it is still there.
const DELETED_PREFIX: &str = ".deleted-";
/// A copy's directory moved aside while an update swaps the new one in (see the header).
const REPLACED_PREFIX: &str = ".replaced-";

/// Options of [`KnowledgeGraphRegistry::open`].
#[derive(Clone, Default)]
pub struct KnowledgeGraphRegistryOptions {
    /// The appdir: paths come from the config helpers.
    pub appdir: String,
    /// The current time; the clock when `None`.
    pub now: Option<Rc<dyn Fn() -> Date>>,
    /// `console` when `None`.
    pub logger: Option<Rc<dyn KnowledgeLogger>>,
}

/// One graph as the registry holds it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct KnowledgeGraphEntry {
    pub info: KnowledgeGraphInfo,
    /// Its own directory.
    pub dir: String,
    /// Its lineage id; `None` until it is first exported or imported.
    pub lineage_id: Option<String>,
    /// A copy: the lineage id of the graph it was imported (and last updated) from; `None` when unknown.
    pub source_lineage_id: Option<String>,
    /// It came from an import: its record says so, or, for an import made before lineage ids, it is not the root graph and its record names its prompts
    /// (graphs made here never do).
    pub imported: bool,
}

/// What an update of a copy changes in its record ([`KnowledgeGraphRegistry::replace_graph_dir`]).
#[derive(Clone, Debug, PartialEq)]
pub struct KnowledgeGraphReplacePatch {
    pub description: String,
    pub subject: String,
    pub prompts: KnowledgeGraphPrompts,
    /// The source's lineage id the file carried; `None`: the record keeps the one it has.
    pub source_lineage_id: Option<String>,
}

/// What a graph directory's record says. `Unreadable`: this build cannot read it, and it was copied aside.
enum RecordRead {
    Record(Box<KnowledgeGraphRecordConfig>),
    Deleted,
    Unreadable,
    None,
}

fn is_not_found(error: &Error) -> bool {
    matches!(error.code(), Some("ENOENT" | "ENOTDIR"))
}

async fn exists(path: &str) -> Result<bool> {
    match stat(path).await {
        Ok(_) => Ok(true),
        Err(error) if is_not_found(&error) => Ok(false),
        Err(error) => Err(error),
    }
}

async fn names_in(dir: &str) -> Result<Vec<String>> {
    match readdir(dir).await {
        Ok(names) => Ok(names),
        Err(error) if is_not_found(&error) => Ok(Vec::new()),
        Err(error) => Err(error),
    }
}

async fn make_private_dir(dir: &str) -> Result<()> {
    mkdir(dir, MkdirOptions::RECURSIVE.mode(0o700)).await.map(drop)
}

async fn remove_tree(path: &str) -> Result<()> {
    rm(path, RmOptions::RECURSIVE_FORCE).await
}

fn too_many_graphs() -> Error {
    invalid(format!("There are already {KNOWLEDGE_GRAPHS_MAX} graphs, the most the plugin keeps. Delete one first."))
}

/// The graphs on disk. Writes run one at a time, and finish even when the caller drops the future once it was polled. Reads never await.
pub struct KnowledgeGraphRegistry {
    appdir: String,
    now: Rc<dyn Fn() -> Date>,
    logger: Rc<dyn KnowledgeLogger>,
    /// The records as last written, by graph id (unknown keys kept for the next rewrite).
    records: RefCell<IndexMap<String, KnowledgeGraphRecordConfig>>,
    order: RefCell<Vec<String>>,
    notice_list: RefCell<Vec<String>>,
    chain: RefCell<Promise<()>>,
}
impl KnowledgeGraphRegistry {
    /// Read every graph's record, finish deletions a stopped daemon left, and make sure one graph exists.
    pub async fn open(options: KnowledgeGraphRegistryOptions) -> Result<Rc<Self>> {
        let registry = Rc::new(Self {
            appdir: options.appdir,
            now: options.now.unwrap_or_else(|| Rc::new(Date::now)),
            logger: options.logger.unwrap_or_else(console),
            records: RefCell::default(),
            order: RefCell::default(),
            notice_list: RefCell::default(),
            chain: RefCell::new(Promise::resolved(())),
        });
        registry.load().await?;
        Ok(registry)
    }

    // Reads

    /// Every graph: the root graph first, then oldest first.
    pub fn list(&self) -> Vec<KnowledgeGraphEntry> {
        self.order.borrow().iter().filter_map(|id| self.get(id)).collect()
    }
    /// A graph by id.
    pub fn get(&self, id: &str) -> Option<KnowledgeGraphEntry> {
        let records = self.records.borrow();
        let record = records.get(id)?;
        let root = id == KNOWLEDGE_ROOT_GRAPH_ID;
        let prompts = prompts_of(record, root);
        Some(KnowledgeGraphEntry {
            info: KnowledgeGraphInfo {
                id: id.to_owned(),
                name: record.name.clone(),
                description: record.description.clone(),
                global_chats: record.global_chats,
                // The original prompts were written for their knowledge base: they take no subject.
                subject: if prompts == KnowledgeGraphPrompts::Original { String::new() } else { record.subject.clone() },
                root,
                prompts: Some(prompts),
                created_at: record.created_at.clone(),
                updated_at: record.updated_at.clone(),
            },
            dir: knowledge_graph_dir(&self.appdir, id),
            lineage_id: record.lineage_id.clone(),
            source_lineage_id: record.source_lineage_id.clone(),
            imported: record.imported == Some(true) || (!root && record.prompts.is_some()),
        })
    }
    /// The graph a request that names none is answered from: the first.
    pub fn default_id(&self) -> String {
        self.order.borrow().first().cloned().unwrap_or_default()
    }
    /// What loading had to repair (a record copied aside, a graph brought back private), for the status, until the user next creates, changes or deletes a
    /// graph: they have dealt with it then.
    pub fn notices(&self) -> Vec<String> {
        self.notice_list.borrow().clone()
    }
    /// A graph by id or by name (case-insensitive, trimmed); `None` for none.
    pub fn find(&self, reference: &str) -> Option<KnowledgeGraphEntry> {
        let wanted = str16::trim(reference);
        if let Some(by_id) = self.get(wanted) {
            return Some(by_id);
        }
        let lower = wanted.to_lowercase();
        let named = |id: &&String| self.records.borrow().get(*id).is_some_and(|record| record.name.to_lowercase() == lower);
        let id = self.order.borrow().iter().find(named).cloned()?;
        self.get(&id)
    }

    // Writes (one at a time)

    /// A new, empty graph in `graphs/<id>/`.
    pub async fn create(self: &Rc<Self>, request: CreateKnowledgeGraphRequest) -> Result<KnowledgeGraphEntry> {
        self.serialize(async move |registry| {
            if registry.order.borrow().len() >= KNOWLEDGE_GRAPHS_MAX {
                return Err(too_many_graphs());
            }
            let name = registry.checked_name(&request.name, None)?;
            let description = checked_description(request.description.as_deref().unwrap_or_default())?;
            let subject = checked_subject(request.subject.as_deref().unwrap_or_default())?;
            let id = registry.free_id().await?;
            let at = (registry.now)().to_iso_string()?;
            let record = KnowledgeGraphRecordConfig {
                version: 1,
                id: id.clone(),
                name,
                description,
                global_chats: request.global_chats == Some(true),
                subject,
                created_at: at.clone(),
                updated_at: at,
                ..KnowledgeGraphRecordConfig::default()
            };
            make_private_dir(&knowledge_graph_dir(&registry.appdir, &id)).await?;
            registry.write(&record).await?;
            registry.records.borrow_mut().insert(id.clone(), record);
            registry.sort();
            registry.notice_list.borrow_mut().clear();
            registry.entry(&id)
        })
        .await
    }
    /// Only the fields named change. `None` for no such graph.
    pub async fn update(self: &Rc<Self>, id: &str, request: UpdateKnowledgeGraphRequest) -> Result<Option<KnowledgeGraphEntry>> {
        let id = id.to_owned();
        self.serialize(async move |registry| {
            let Some(current) = registry.record(&id) else { return Ok(None) };
            let mut next = current.clone();
            if let Some(name) = &request.name {
                next.name = registry.checked_name(name, Some(&id))?;
            }
            if let Some(description) = &request.description {
                next.description = checked_description(description)?;
            }
            if let Some(subject) = &request.subject
                && prompts_of(&current, id == KNOWLEDGE_ROOT_GRAPH_ID) == KnowledgeGraphPrompts::Neutral
            {
                next.subject = checked_subject(subject)?;
            }
            if let Some(global_chats) = request.global_chats {
                next.global_chats = global_chats;
            }
            if next == current {
                return registry.entry(&id).map(Some);
            }
            next.updated_at = (registry.now)().to_iso_string()?;
            registry.write(&next).await?;
            registry.records.borrow_mut().insert(id.clone(), next);
            registry.notice_list.borrow_mut().clear();
            registry.entry(&id).map(Some)
        })
        .await
    }
    /// A graph file unpacked in `dir` (a `graphs/.transfer-…` directory, already checked) becomes a new graph: a new id, its record written into `dir`, then
    /// `dir` renamed to `graphs/<id>` in one step. Always private. A name that is taken is numbered (`Main (2)`). Refused, leaving `dir` in place for the
    /// caller to remove, when the plugin already keeps its most graphs. The record says it was imported, gets a lineage id of its own, and names its
    /// source's (`source_lineage_id`, TS `origin.sourceLineageId`) when the file carried one.
    pub async fn adopt_imported(
        self: &Rc<Self>,
        dir: &str,
        graph: UnpackedGraphRecord,
        source_lineage_id: Option<&str>,
    ) -> Result<KnowledgeGraphEntry> {
        let dir = dir.to_owned();
        let source_lineage_id = source_lineage_id.filter(|id| !id.is_empty()).map(str::to_owned);
        self.serialize(async move |registry| {
            if registry.order.borrow().len() >= KNOWLEDGE_GRAPHS_MAX {
                return Err(too_many_graphs());
            }
            let taken = registry.names();
            let id = registry.free_id().await?;
            let at = (registry.now)().to_iso_string()?;
            let record = KnowledgeGraphRecordConfig {
                version: 1,
                id: id.clone(),
                name: free_name(&graph.name, &taken),
                description: graph.description,
                global_chats: false,
                subject: graph.subject,
                prompts: Some(graph.prompts.as_str().to_owned()),
                lineage_id: Some(new_knowledge_lineage_id()),
                source_lineage_id,
                imported: Some(true),
                created_at: at.clone(),
                updated_at: at,
                ..KnowledgeGraphRecordConfig::default()
            };
            write_file_atomic(&knowledge_graph_record_path(&dir), format!("{}\n", json::stringify_pretty(&record, 2))).await?;
            rename(&dir, &knowledge_graph_dir(&registry.appdir, &id)).await?;
            registry.records.borrow_mut().insert(id.clone(), record);
            registry.sort();
            registry.notice_list.borrow_mut().clear();
            registry.entry(&id)
        })
        .await
    }
    /// The graph's lineage id, minted and written first when it has none; `None` for no such graph.
    pub async fn ensure_lineage_id(self: &Rc<Self>, id: &str) -> Result<Option<String>> {
        let id = id.to_owned();
        self.serialize(async move |registry| {
            let Some(mut next) = registry.record(&id) else { return Ok(None) };
            if next.lineage_id.is_some() {
                return Ok(next.lineage_id);
            }
            // Not a change the user made: `updatedAt` stays.
            let lineage_id = new_knowledge_lineage_id();
            next.lineage_id = Some(lineage_id.clone());
            next.origin = next.origin.then("lineageId");
            registry.write(&next).await?;
            registry.records.borrow_mut().insert(id, next);
            Ok(Some(lineage_id))
        })
        .await
    }
    /// An update of a copy: `new_dir` (a `graphs/.transfer-…` directory, built and checked) becomes the graph's directory under the same id. Its record is
    /// the graph's as it is, with `patch` and a new `updatedAt` (name, visibility, creation date and id unchanged), written into `new_dir` first; then the
    /// graph's directory is renamed aside, `new_dir` renamed into its place, and the aside one removed (see the header for a daemon that stops in between).
    /// Never the root graph. The caller has closed the graph's modules. `None` for no such graph (`new_dir` is then left for the caller).
    pub async fn replace_graph_dir(
        self: &Rc<Self>,
        id: &str,
        new_dir: &str,
        patch: KnowledgeGraphReplacePatch,
    ) -> Result<Option<KnowledgeGraphEntry>> {
        let (id, new_dir) = (id.to_owned(), new_dir.to_owned());
        self.serialize(async move |registry| {
            if id == KNOWLEDGE_ROOT_GRAPH_ID {
                return Err(invalid("The root graph cannot be replaced."));
            }
            let Some(mut next) = registry.record(&id) else { return Ok(None) };
            let had = [
                ("prompts", next.prompts.is_some()),
                ("lineageId", next.lineage_id.is_some()),
                ("sourceLineageId", next.source_lineage_id.is_some()),
                ("imported", next.imported.is_some()),
            ];
            for (key, _) in had.iter().filter(|(_, had)| !had) {
                next.origin = next.origin.then(key);
            }
            next.description = patch.description;
            next.subject = patch.subject;
            next.prompts = Some(patch.prompts.as_str().to_owned());
            next.lineage_id.get_or_insert_with(new_knowledge_lineage_id);
            if let Some(source) = patch.source_lineage_id.filter(|source| !source.is_empty()) {
                next.source_lineage_id = Some(source);
            }
            next.imported = Some(true);
            next.updated_at = (registry.now)().to_iso_string()?;
            write_file_atomic(&knowledge_graph_record_path(&new_dir), format!("{}\n", json::stringify_pretty(&next, 2))).await?;
            let dir = knowledge_graph_dir(&registry.appdir, &id);
            let aside = join(&[&knowledge_graphs_dir(&registry.appdir), &format!("{REPLACED_PREFIX}{id}-{}", registry.now_ms())]);
            rename(&dir, &aside).await?;
            if let Err(error) = rename(&new_dir, &dir).await {
                // The copy goes back as it was; `new_dir` is the caller's to remove.
                rename(&aside, &dir).await?;
                return Err(error);
            }
            registry.records.borrow_mut().insert(id.clone(), next);
            registry.notice_list.borrow_mut().clear();
            registry.discard(&aside).await;
            registry.entry(&id).map(Some)
        })
        .await
    }
    /// Mark the graph deleted and take it out of the list; false for no such graph. The caller closes the graph's modules, then calls
    /// [`remove_files`](Self::remove_files). Refused for the last graph.
    pub async fn remove(self: &Rc<Self>, id: &str) -> Result<bool> {
        let id = id.to_owned();
        self.serialize(async move |registry| {
            let Some(mut record) = registry.record(&id) else { return Ok(false) };
            if registry.order.borrow().len() <= 1 {
                return Err(invalid("The last graph cannot be deleted. Create another one first."));
            }
            record.deleted_at = Some((registry.now)().to_iso_string()?);
            record.origin = record.origin.then("deletedAt");
            registry.write(&record).await?;
            registry.records.borrow_mut().shift_remove(&id);
            registry.sort();
            registry.notice_list.borrow_mut().clear();
            Ok(true)
        })
        .await
    }
    /// Remove a deleted graph's files (its record last). Never another graph's, never the runtime.
    pub async fn remove_files(self: &Rc<Self>, id: &str) -> Result<()> {
        let id = id.to_owned();
        self.serialize(async move |registry| registry.erase(&id).await).await
    }

    // Loading

    async fn load(&self) -> Result<()> {
        let plugin_dir = knowledge_graph_plugin_dir(&self.appdir);
        let graphs_dir = knowledge_graphs_dir(&self.appdir);
        // No `graphs/` yet: this is the first start of a build with graphs (or a fresh install).
        let first_start = !exists(&graphs_dir).await?;
        // What a deletion that did not finish moved aside, and what an import or export that did not finish left.
        for name in names_in(&graphs_dir).await? {
            if name.starts_with(DELETED_PREFIX) || name.starts_with(KNOWLEDGE_GRAPH_TRANSFER_PREFIX) {
                self.discard(&join(&[&graphs_dir, &name])).await;
            }
        }
        self.finish_replacements(&graphs_dir).await?;

        match self.read_record(&plugin_dir, KNOWLEDGE_ROOT_GRAPH_ID).await? {
            RecordRead::Deleted => self.erase(KNOWLEDGE_ROOT_GRAPH_ID).await?,
            RecordRead::Record(record) => {
                self.records.borrow_mut().insert(KNOWLEDGE_ROOT_GRAPH_ID.to_owned(), *record);
            }
            // The knowledge base as it always was: one graph, open to chats without a profile.
            RecordRead::None if first_start => self.adopt(KNOWLEDGE_ROOT_GRAPH_ID, KNOWLEDGE_ROOT_GRAPH_NAME, true).await?,
            RecordRead::Unreadable => self.adopt_lost_root().await?,
            RecordRead::None if self.holds_data(&plugin_dir).await? => self.adopt_lost_root().await?,
            RecordRead::None => {}
        }
        // Only now, with the root record written: a daemon that stops before this line starts over as a first start, and never takes the knowledge base for one whose
        // record was lost.
        make_private_dir(&graphs_dir).await?;

        let mut names = names_in(&graphs_dir).await?;
        sort::sort(&mut names);
        for name in names {
            if !is_knowledge_graph_id(&name) || name == KNOWLEDGE_ROOT_GRAPH_ID {
                continue;
            }
            let dir = join(&[&graphs_dir, &name]);
            if !stat(&dir).await.is_ok_and(|stats| stats.is_directory()) {
                continue;
            }
            let read = self.read_record(&dir, &name).await?;
            let unreadable = matches!(read, RecordRead::Unreadable);
            match read {
                RecordRead::Deleted => {
                    self.erase(&name).await?;
                    continue;
                }
                RecordRead::Record(record) => {
                    self.records.borrow_mut().insert(name, *record);
                    continue;
                }
                RecordRead::Unreadable | RecordRead::None => {}
            }
            // No record and nothing saved in it: what a creation or a deletion that did not finish left.
            if !unreadable && !self.holds_data(&dir).await? {
                remove_tree(&dir).await?;
                continue;
            }
            self.adopt(&name, &name, false).await?;
            let named = self.record(&name).map(|record| record.name).unwrap_or_default();
            self.notice(format!("The record of the graph in graphs/{name} was missing or unreadable: it is back as a private graph named \"{named}\"."));
        }

        // Two records with one name (a hand edit, a restored directory): the later ones are renamed.
        let mut names = IndexSet::new();
        self.sort();
        let order = self.order.borrow().clone();
        for id in order {
            let Some(record) = self.record(&id) else { continue };
            let mut name = record.name.clone();
            if names.contains(&name.to_lowercase()) {
                name = free_name(&record.name, &names);
                let renamed = KnowledgeGraphRecordConfig { name: name.clone(), updated_at: (self.now)().to_iso_string()?, ..record.clone() };
                self.write(&renamed).await?;
                self.records.borrow_mut().insert(id, renamed);
                self.notice(format!("Two graphs were named \"{}\": one is now \"{name}\".", record.name));
            }
            names.insert(name.to_lowercase());
        }

        // One graph always has a record, and this is no first start: the records were lost.
        let none = self.records.borrow().is_empty();
        if none {
            self.adopt_lost_root().await?;
        }
        self.sort();
        Ok(())
    }

    /// What an update that did not finish left (see the header): a copy moved aside with no graph directory in its place is put back (the newest one, should there
    /// be several); any other is removed.
    async fn finish_replacements(&self, graphs_dir: &str) -> Result<()> {
        let mut aside: Vec<(String, Option<String>, f64)> = names_in(graphs_dir)
            .await?
            .into_iter()
            .filter(|name| name.starts_with(REPLACED_PREFIX))
            .map(|name| {
                let found = re!(r"^\.replaced-(kg_[a-z0-9]{10})-(\d+)$").exec(&name).map(|found| (found.str(1).to_owned(), num::number(found.str(2))));
                let (id, at) = found.unzip();
                (name, id, at.unwrap_or(0.0))
            })
            .collect();
        sort::sort_by_num(&mut aside, |a, b| b.2 - a.2);
        for (name, id, _) in aside {
            let path = join(&[graphs_dir, &name]);
            // The graph's directory is missing, or holds no record (a swap whose way back failed, whose empty place a store then opened): the copy moved aside is
            // the graph, and comes back.
            if let Some(id) = id.filter(|id| id != KNOWLEDGE_ROOT_GRAPH_ID) {
                let in_place = join(&[graphs_dir, &id]);
                if !exists(&knowledge_graph_record_path(&in_place)).await? {
                    remove_tree(&in_place).await?;
                    rename(&path, &in_place).await?;
                    self.logger.warn(&format!("knowledge: an update of graphs/{id} did not finish; the graph is back as it was before it"));
                    continue;
                }
            }
            self.discard(&path).await;
        }
        Ok(())
    }

    /// Remove a directory or file set aside in `graphs/`. A failure is only logged: it is never read as a graph, and the next start tries again.
    async fn discard(&self, path: &str) {
        if let Err(error) = remove_tree(path).await {
            self.logger.warn(&format!("knowledge: {path} could not be removed ({}); it goes at the next start", error.message()));
        }
    }

    fn notice(&self, message: String) {
        self.logger.warn(&format!("knowledge: {message}"));
        self.notice_list.borrow_mut().push(message);
    }

    /// A graph directory's record: read, marked deleted, one this build cannot read (copied aside), or none.
    async fn read_record(&self, dir: &str, id: &str) -> Result<RecordRead> {
        let path = knowledge_graph_record_path(dir);
        let Some(text) = read_text_or_null(&path).await? else { return Ok(RecordRead::None) };
        let parsed = json::parse(&text).and_then(|raw| parse_knowledge_graph_record(&raw)).and_then(|record| {
            if record.id == id { Ok(record) } else { Err(Error::new(format!("it names the graph {}", str16::slice(&record.id, 0, 20)))) }
        });
        match parsed {
            Ok(record) if record.deleted_at.is_some() => Ok(RecordRead::Deleted),
            Ok(record) => Ok(RecordRead::Record(Box::new(record))),
            Err(error) => {
                let aside = format!("{path}.corrupt-{}", self.now_ms());
                self.logger.warn(&format!("knowledge: {path} could not be read ({}); copied aside to {aside}", error.message()));
                // It stays in place until the new record replaces it: a start cut short in between still finds a record here.
                if let Err(error) = copy_file(&path, &aside, 0).await {
                    self.logger.error(&format!("knowledge: {path} could not be copied aside ({})", error.message()));
                }
                Ok(RecordRead::Unreadable)
            }
        }
    }

    /// The root graph, its record lost after graphs existed: it may have been private. Fail closed.
    async fn adopt_lost_root(&self) -> Result<()> {
        self.adopt(KNOWLEDGE_ROOT_GRAPH_ID, KNOWLEDGE_ROOT_GRAPH_NAME, false).await?;
        self.notice(format!(
            "The record of the graph \"{KNOWLEDGE_ROOT_GRAPH_NAME}\" was missing or unreadable: it is back as a private graph. Turn \"Visible to chats without a profile\" on again if it was."
        ));
        Ok(())
    }

    /// Write a first record for a graph directory that has none.
    async fn adopt(&self, id: &str, name: &str, global_chats: bool) -> Result<()> {
        let at = (self.now)().to_iso_string()?;
        let record = KnowledgeGraphRecordConfig {
            version: 1,
            id: id.to_owned(),
            name: free_name(name, &self.names()),
            global_chats,
            created_at: at.clone(),
            updated_at: at,
            ..KnowledgeGraphRecordConfig::default()
        };
        make_private_dir(&knowledge_graph_dir(&self.appdir, id)).await?;
        self.write(&record).await?;
        self.records.borrow_mut().insert(id.to_owned(), record);
        Ok(())
    }

    /// Whether a graph directory holds a knowledge base's own data (entries or collections).
    async fn holds_data(&self, dir: &str) -> Result<bool> {
        if exists(&join(&[dir, "collections.json"])).await? {
            return Ok(true);
        }
        Ok(names_in(&join(&[dir, "entries"])).await?.iter().any(|name| name.ends_with(".md")))
    }

    fn record(&self, id: &str) -> Option<KnowledgeGraphRecordConfig> {
        self.records.borrow().get(id).cloned()
    }

    /// [`get`](Self::get) of a graph a write has just kept.
    fn entry(&self, id: &str) -> Result<KnowledgeGraphEntry> {
        self.get(id).ok_or_else(|| Error::new(format!("the graph {id} is gone")))
    }

    /// Every graph's name, lowercased.
    fn names(&self) -> IndexSet<String> {
        self.records.borrow().values().map(|record| record.name.to_lowercase()).collect()
    }

    async fn free_id(&self) -> Result<String> {
        loop {
            let id = new_knowledge_graph_id();
            let taken = self.records.borrow().contains_key(&id);
            if !taken && !exists(&knowledge_graph_dir(&self.appdir, &id)).await? {
                return Ok(id);
            }
        }
    }

    fn now_ms(&self) -> String {
        (self.now)().ms().map_or_else(|| "NaN".to_owned(), |ms| ms.to_string())
    }

    fn checked_name(&self, raw: &str, except_id: Option<&str>) -> Result<String> {
        let name = one_line(raw);
        if name.is_empty() {
            return Err(invalid("A graph needs a name."));
        }
        if str16::len(&name) > KNOWLEDGE_GRAPH_NAME_MAX {
            return Err(invalid(format!("A graph name is at most {KNOWLEDGE_GRAPH_NAME_MAX} characters.")));
        }
        // A name that reads as a graph id would be ambiguous wherever a graph is named by id or name.
        if KNOWLEDGE_GRAPH_ID_PATTERN.test(&name) {
            return Err(invalid("A graph name cannot look like a graph id."));
        }
        let lower = name.to_lowercase();
        for (id, record) in self.records.borrow().iter() {
            if Some(id.as_str()) != except_id && record.name.to_lowercase() == lower {
                return Err(KnowledgeError::new(KnowledgeErrorCode::GraphExists, format!("A graph named \"{}\" already exists.", record.name)).into());
            }
        }
        Ok(name)
    }

    fn sort(&self) {
        let records = self.records.borrow();
        let mut graphs: Vec<_> = records.iter().map(|(id, record)| (id.as_str(), record.created_at.as_str())).collect();
        sort::sort_by(&mut graphs, |a, b| match (a.0, b.0) {
            (KNOWLEDGE_ROOT_GRAPH_ID, _) => Ordering::Less,
            (_, KNOWLEDGE_ROOT_GRAPH_ID) => Ordering::Greater,
            _ => intl::locale_compare(a.1, b.1).then_with(|| if a.0 < b.0 { Ordering::Less } else { Ordering::Greater }),
        });
        self.order.replace(graphs.into_iter().map(|(id, _)| id.to_owned()).collect());
    }

    async fn write(&self, record: &KnowledgeGraphRecordConfig) -> Result<()> {
        let path = knowledge_graph_record_path(&knowledge_graph_dir(&self.appdir, &record.id));
        write_file_atomic(&path, format!("{}\n", json::stringify_pretty(record, 2))).await
    }

    async fn erase(&self, id: &str) -> Result<()> {
        let dir = knowledge_graph_dir(&self.appdir, id);
        if id != KNOWLEDGE_ROOT_GRAPH_ID {
            let graphs_dir = knowledge_graphs_dir(&self.appdir);
            // What an update left aside goes before the graph's directory: without that one, the next start would put it back.
            for name in names_in(&graphs_dir).await? {
                let Some(rest) = name.strip_prefix(REPLACED_PREFIX).filter(|rest| rest.starts_with(&format!("{id}-"))) else { continue };
                let leftover = join(&[&graphs_dir, &format!("{DELETED_PREFIX}{rest}")]);
                rename(&join(&[&graphs_dir, &name]), &leftover).await?;
                self.discard(&leftover).await;
            }
            // Moved aside in one step first: a removal cut short leaves nothing that reads as a graph.
            let aside = join(&[&graphs_dir, &format!("{DELETED_PREFIX}{id}-{}", self.now_ms())]);
            return match rename(&dir, &aside).await {
                Ok(()) => remove_tree(&aside).await,
                Err(error) if is_not_found(&error) => Ok(()),
                Err(error) => Err(error),
            };
        }
        // The plugin directory also holds the runtime and the other graphs: only this graph's own files go.
        for name in KNOWLEDGE_GRAPH_OWN_FILES {
            remove_tree(&join(&[&dir, name])).await?;
        }
        rm(&knowledge_graph_record_path(&dir), RmOptions::FORCE).await
    }

    /// Runs `task` after every write queued before it, and to its end whatever becomes of this future.
    async fn serialize<T: 'static>(self: &Rc<Self>, task: impl AsyncFnOnce(Rc<Self>) -> Result<T> + 'static) -> Result<T> {
        let registry = self.clone();
        let before = self.chain.borrow().clone();
        let slot = Rc::new(Cell::new(None));
        let out = slot.clone();
        let run = rt::spawn(async move {
            before.await;
            // As in JS, a turn never starts on the caller's stack.
            rt::promise::after_microtasks(1).await;
            out.set(Some(task(registry).await));
        });
        self.chain.replace(run.clone());
        run.await;
        slot.take().unwrap_or_else(|| Err(Error::new("a write of the knowledge graphs was cut short")))
    }
}

/// The prompts a graph is linked with: what its record names, else by its place (see the header).
fn prompts_of(record: &KnowledgeGraphRecordConfig, root: bool) -> KnowledgeGraphPrompts {
    match record.prompts.as_deref() {
        Some(KNOWLEDGE_GRAPH_ORIGINAL_PROMPTS) => KnowledgeGraphPrompts::Original,
        Some(KNOWLEDGE_GRAPH_NEUTRAL_PROMPTS) => KnowledgeGraphPrompts::Neutral,
        _ if root => KnowledgeGraphPrompts::Original,
        _ => KnowledgeGraphPrompts::Neutral,
    }
}

/// `name`, numbered when it is one of `taken` (lowercased names).
fn free_name(name: &str, taken: &IndexSet<String>) -> String {
    if !taken.contains(&name.to_lowercase()) {
        return name.to_owned();
    }
    let mut n = 2;
    loop {
        let suffix = format!(" ({n})");
        let candidate = format!("{}{suffix}", head_units(name, KNOWLEDGE_GRAPH_NAME_MAX - suffix.len()));
        if !taken.contains(&candidate.to_lowercase()) {
            return candidate;
        }
        n += 1;
    }
}

fn checked_description(raw: &str) -> Result<String> {
    let description = one_line(raw);
    if str16::len(&description) > KNOWLEDGE_GRAPH_DESCRIPTION_MAX {
        return Err(invalid(format!("A graph description is at most {KNOWLEDGE_GRAPH_DESCRIPTION_MAX} characters.")));
    }
    Ok(description)
}

fn checked_subject(raw: &str) -> Result<String> {
    let text = re!(r"\r\n?", "g").replace(raw, "\n");
    let subject = str16::trim(&text);
    if str16::len(subject) > KNOWLEDGE_GRAPH_SUBJECT_MAX {
        return Err(invalid(format!("A graph subject is at most {KNOWLEDGE_GRAPH_SUBJECT_MAX} characters.")));
    }
    Ok(subject.to_owned())
}

#[cfg(test)]
#[path = "graphs_test.rs"]
mod graphs_test;
