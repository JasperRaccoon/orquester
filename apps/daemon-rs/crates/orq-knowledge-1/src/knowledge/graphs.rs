//! Port of apps/daemon/src/knowledge/graphs.ts
//!
//! Knowledge Graph plugin: the graphs (spec docs/superpowers/specs/2026-12-03-knowledge-multiple-graphs-design.md, "Storage"): several independent
//! knowledge bases side by side.
//!
//! - Every graph directory describes itself: its record is `graph.json` inside it. There is no central list to lose; the graphs are the directories that
//!   hold a record or data.
//! - The **root graph** is the knowledge base from before graphs existed. Its files are the plugin directory itself and are never moved; its id is fixed
//!   (`KNOWLEDGE_ROOT_GRAPH_ID`). Every other graph lives in `graphs/<graphId>/` with the same layout.
//! - First start of a build with graphs (no `graphs/` directory yet): `graphs/` is created and the root record written, named "Main" and open to chats
//!   without a profile, exactly as the single knowledge base behaved.
//! - A graph whose record is missing or unreadable is still a graph, and comes back **private** (it fails closed): a directory under `graphs/` named like
//!   a graph id, named after its id; the plugin directory when it holds entries or collections. An unreadable record is moved aside, never written over.
//!   [`KnowledgeGraphRegistry::notices`] says what happened.
//! - Deleting a graph is permanent. Its record is marked first (`deletedAt`), and a graph in `graphs/` is moved aside in one step (`graphs/.deleted-…`)
//!   before its files go, so a daemon that stops half-way finishes the deletion at its next start instead of bringing the graph back. Deleting the root
//!   graph removes only that graph's own files (never `runtime/` or `graphs/`), its record last.
//! - At least one graph always exists; at most `KNOWLEDGE_GRAPHS_MAX`.
//! - A graph made from a graph file (`transfer/graph_file.rs`) is unpacked in `graphs/.transfer-…`, which is never read as a graph, and becomes one in a
//!   single rename ([`KnowledgeGraphRegistry::adopt_imported`]). What an import or export that did not finish left there is removed at the next start.
//! - A graph is linked with the prompts its record names (`prompts`), else by its place: the root graph with the original prompts, every other graph with
//!   the subject-neutral ones. An imported graph's record names them, so it keeps the set it was built with.
//! - Lineage (update-from-file spec, "Which graph a file updates"): a graph's `lineageId` is minted the first time it is exported
//!   ([`KnowledgeGraphRegistry::ensure_lineage_id`]) or imported; a copy also records its source's (`sourceLineageId`) and that it came from an import.
//! - An update of a copy replaces its directory in two renames ([`KnowledgeGraphRegistry::replace_graph_dir`]): the copy's directory goes aside to
//!   `graphs/.replaced-<graphId>-<ms>`, the new one takes its place, the aside one is removed. A daemon that stopped between the renames finds the aside
//!   directory and no graph directory at its next start, and puts the copy back; one that stopped after them removes the aside directory.
//!
//! Order: the root graph first, then oldest first. The first is the default graph.
use orq_api_5::api_pkg::{CreateKnowledgeGraphRequest, KnowledgeGraphInfo, KnowledgeGraphPrompts, UpdateKnowledgeGraphRequest};
use orq_knowledge_linking_1::knowledge::store::errors::KnowledgeLogger;
use orq_knowledge_transfer_1::knowledge::transfer::graph_file::UnpackedGraphRecord;
use rt::Result;
use rt::date::Date;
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

/// The graphs on disk. Writes run one at a time, and finish even when the caller drops the future once it was polled. Reads never await.
pub struct KnowledgeGraphRegistry {
    _state: (),
}
impl KnowledgeGraphRegistry {
    /// Read every graph's record, finish deletions a stopped daemon left, and make sure one graph exists.
    pub async fn open(options: KnowledgeGraphRegistryOptions) -> Result<Rc<Self>> {
        let _ = options;
        todo!()
    }

    // Reads

    /// Every graph: the root graph first, then oldest first.
    pub fn list(&self) -> Vec<KnowledgeGraphEntry> {
        todo!()
    }
    /// A graph by id.
    pub fn get(&self, id: &str) -> Option<KnowledgeGraphEntry> {
        let _ = id;
        todo!()
    }
    /// The graph a request that names none is answered from: the first.
    pub fn default_id(&self) -> String {
        todo!()
    }
    /// What loading had to repair (a record moved aside, a graph brought back private), for the status, until the user next creates, changes or deletes a
    /// graph: they have dealt with it then.
    pub fn notices(&self) -> Vec<String> {
        todo!()
    }
    /// A graph by id or by name (case-insensitive, trimmed); `None` for none.
    pub fn find(&self, reference: &str) -> Option<KnowledgeGraphEntry> {
        let _ = reference;
        todo!()
    }

    // Writes (one at a time)

    /// A new, empty graph in `graphs/<id>/`.
    pub async fn create(self: &Rc<Self>, request: CreateKnowledgeGraphRequest) -> Result<KnowledgeGraphEntry> {
        let _ = request;
        todo!()
    }
    /// Only the fields named change. `None` for no such graph.
    pub async fn update(self: &Rc<Self>, id: &str, request: UpdateKnowledgeGraphRequest) -> Result<Option<KnowledgeGraphEntry>> {
        let _ = (id, request);
        todo!()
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
        let _ = (dir, graph, source_lineage_id);
        todo!()
    }
    /// The graph's lineage id, minted and written first when it has none; `None` for no such graph.
    pub async fn ensure_lineage_id(self: &Rc<Self>, id: &str) -> Result<Option<String>> {
        let _ = id;
        todo!()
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
        let _ = (id, new_dir, patch);
        todo!()
    }
    /// Mark the graph deleted and take it out of the list; false for no such graph. The caller closes the graph's modules, then calls
    /// [`remove_files`](Self::remove_files). Refused for the last graph.
    pub async fn remove(self: &Rc<Self>, id: &str) -> Result<bool> {
        let _ = id;
        todo!()
    }
    /// Remove a deleted graph's files (its record last). Never another graph's, never the runtime.
    pub async fn remove_files(self: &Rc<Self>, id: &str) -> Result<()> {
        let _ = id;
        todo!()
    }
}
