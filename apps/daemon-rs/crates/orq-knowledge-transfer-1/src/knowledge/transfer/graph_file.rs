//! Port of apps/daemon/src/knowledge/transfer/graph-file.ts
//!
//! Knowledge Graph plugin: the graph file (spec
//! docs/superpowers/specs/2026-12-03-knowledge-graph-export-import-design.md): one graph, complete,
//! as a `.zip` another Orquester imports as a new graph without linking anything again.
//!
//! ## The format (`KNOWLEDGE_GRAPH_EXPORT_FORMAT`, version 1)
//!
//! ```text
//!   orquester-export.json     the marker: format, version, the graph's name, description, subject
//!                             and prompt set, what the file holds, the myKG session
//!   entries/<entryId>.md      as stored, without the chat that saved it
//!   collections.json          as stored
//!   state.json                the linking state reduced to what the copy needs ([`reduced_state`])
//!   concept-merges.json, pair-checks.json, cluster-labels.json,
//!   concept-summaries.json, concept-families.json     as stored
//!   mykg/mykg_sessions/<session>/…   the concept graph (myKG's session), see below
//! ```
//!
//! **Built from this list.** A file a later build adds to a graph directory does not travel until it
//! is added here on purpose.
//!
//! ## What never travels
//! - Which chat saved an entry (`savedFrom.sessionId` and any other key of that mapping but `by`).
//! - `graph.json` (the id, the visibility, the dates) and anything about Agent Profiles.
//! - Runs, workers, tokens, pauses, errors, a rebuild request, a session an interrupted full run left
//!   ([`reduced_state`]); `run.log`.
//! - The search index (`index/`, rebuilt by the importing daemon with its own embedder), `mykg-home/`,
//!   `pair-checks/` (a round's inbox), `mykg/mykg_config.yaml` (rewritten before every run) and
//!   `mykg/input/` (the store writes it again from the entries, byte for byte).
//! - **The exporting server's paths.** myKG keeps two files of them in a session's `intermediate/`:
//!   `raw_input_folder.json`, its registry of input folders, and `working_directory.json`. Neither is
//!   written to the file, and an import removes them if it finds them: myKG 0.4.10 then registers the
//!   importing graph's input folder as the session's FIRST one, with the empty prefix the session's
//!   files were mirrored under (`folder_registry.py` `load`/`register`). Carried along, the registry
//!   would name a folder that is not the importing graph's, the real one would be registered as a
//!   SECOND folder under a prefix, and every entry would read as new and be extracted again.
//!
//! ## What an import changes in what it reads
//! - **Collection ids are minted again.** They live only in `collections.json` and the entries'
//!   frontmatter (never in the concept graph), and Agent Profiles keep the ids they ticked after a
//!   collection is gone: a graph that arrived under ids a profile on this server still ticks (the
//!   same graph imported before and deleted, a profile brought from the other server) would be seen
//!   by that profile's chats at once. Under new ids no profile selects anything of it.
//! - **Entry ids are kept**: the concept graph names its entries by them.
//! - **What waits to be linked is read from the entries too**, not only from the state: an entry
//!   saved or edited while its graph was being exported is in the file as `pending` whether or not
//!   the state read a moment earlier lists it.
//! - **An entry marked `failed` that the concept graph holds is `linked`** (a rebuild that failed
//!   marks every entry failed and asks for another rebuild, which does not travel); one the concept
//!   graph does not hold waits to be linked; one myKG gave up on stays `failed`.
//!
//! ## Reading one back — strictly
//! The zip is extracted with the importer's rules (`agent_profile/import/zip.rs`: no absolute paths,
//! `..`, symlinks or encrypted entries; counted sizes). Then anything unexpected refuses the WHOLE
//! file (`KNOWLEDGE_INVALID`): a top-level entry not listed above, a missing or foreign marker, a
//! later format version, an entry file that does not read, a collections, state or derived file that
//! does not parse, a state from a newer Orquester, a concept graph other than the session the state
//! names, or one without its nodes and edges.
use orq_agent_profile_import_1::agent_profile::import::zip::ZipLimits;
use orq_api_5::api_pkg::{KnowledgeCollection, KnowledgeGraphPrompts};
use orq_config_3::config_pkg::KnowledgeLinkingStateRecord;
use orq_knowledge_linking_1::knowledge::store::errors::KnowledgeLogger;
use rt::date::Date;
use rt::{LocalBoxFuture, Result};
use std::rc::Rc;

/// What an unpacked graph file may hold. The upload is at most the shared upload limit; this bounds what it inflates to (text compresses about
/// tenfold) and how many files that is.
pub const GRAPH_FILE_LIMITS: ZipLimits = ZipLimits { max_entries: 2_000_000, max_bytes: 8 * 1024 * 1024 * 1024 };

/// The linking state a copy carries: where the concept graph is, the schema growth counters, what still waits to be linked and the re-link
/// bookkeeping (so nothing is re-linked twice). Never a run, a rebuild request, a session an interrupted full run left, a pause, an error,
/// workers or tokens: the importing server starts from the last completed concept graph and never by extracting it again.
pub fn reduced_state(state: &KnowledgeLinkingStateRecord, session: Option<&str>) -> KnowledgeLinkingStateRecord {
    todo!()
}

// Export

/// The graph's record, as its file says it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WriteGraphFileGraph {
    pub name: String,
    pub description: String,
    pub subject: String,
    pub prompts: KnowledgeGraphPrompts,
    pub lineage_id: Option<String>,
    pub source_lineage_id: Option<String>,
}

/// What [`write_graph_file`] reads in one turn of the store's chain.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GraphFileContents {
    pub entries: i64,
    pub collections: i64,
}

/// Runs its task while nothing writes the graph's entries or collections: `KnowledgeStore::exclusive`, or the task itself in a test.
pub type ExclusiveGraphRead =
    Rc<dyn Fn(LocalBoxFuture<'static, Result<GraphFileContents>>) -> LocalBoxFuture<'static, Result<GraphFileContents>>>;

/// Options of [`write_graph_file`].
#[derive(Clone)]
pub struct WriteGraphFileOptions {
    /// The zip to create (it must not exist).
    pub path: String,
    pub appdir: String,
    pub graph_dir: String,
    pub graph: WriteGraphFileGraph,
    /// The concepts the graph shows now (the marker's count, for the import's notice).
    pub concepts: i64,
    /// The installed myKG's version, when one is installed.
    pub mykg_version: Option<String>,
    pub exclusive: ExclusiveGraphRead,
    /// The most the file may weigh: what an import accepts.
    pub max_bytes: i64,
    pub now: Date,
}

/// What [`write_graph_file`] wrote.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WrittenGraphFile {
    pub bytes: i64,
    pub entries: i64,
    pub collections: i64,
}

/// Writes the graph's file. The caller holds linking runs off the graph for as long as this takes; a run that is recorded all the same (a
/// resumable one of a stopped linking module) is refused here.
pub async fn write_graph_file(options: WriteGraphFileOptions) -> Result<WrittenGraphFile> {
    todo!()
}

// Import

/// What [`peek_graph_file`] answers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PeekedGraphFile {
    /// The exporting graph's lineage id; `None` for a file from before updates.
    pub lineage_id: Option<String>,
    pub source_lineage_id: Option<String>,
    /// Sorted.
    pub entry_ids: Vec<String>,
}

/// What a graph file says of itself before it is unpacked, from the zip's central directory and its marker alone: nothing is written to disk.
/// `None` for anything that is not a graph file this build reads (not a zip, no marker, a name `extract_zip` would refuse, too many entries,
/// an encrypted or oversized marker): the unpack then refuses it with the proper reason.
pub async fn peek_graph_file(file: &str) -> Option<PeekedGraphFile> {
    todo!()
}

/// What the new graph's record takes from the file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnpackedGraphRecord {
    pub name: String,
    pub description: String,
    pub subject: String,
    pub prompts: KnowledgeGraphPrompts,
}

/// What an unpacked graph holds. `concepts` is the marker's count.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UnpackedGraphCounts {
    pub entries: i64,
    pub collections: i64,
    pub concepts: i64,
}

/// A collection a file had.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UnpackedGraphCollection {
    /// Its id in the file.
    pub source_id: String,
    /// Its id now (in the unpacked directory).
    pub id: String,
    pub name: String,
}

/// What [`unpack_graph_file`] answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnpackedGraphFile {
    /// Already within this build's limits.
    pub graph: UnpackedGraphRecord,
    /// Every entry id the graph holds: they must be free on this server. (Its collections have new ids.)
    pub entry_ids: Vec<String>,
    pub counts: UnpackedGraphCounts,
    /// The exporting graph's lineage id; `None` for a file exported before updates.
    pub lineage_id: Option<String>,
    /// The lineage id of the exporting graph's own source, when it was a copy.
    pub source_lineage_id: Option<String>,
    /// When the file was exported (ISO); `None` when it does not say.
    pub exported_at: Option<String>,
    /// Every collection the file had.
    pub collections: Vec<UnpackedGraphCollection>,
}

/// A collection by id and name (TS `{ id: string; name: string }`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GraphFileCollectionName {
    pub id: String,
    pub name: String,
}
impl From<&KnowledgeCollection> for GraphFileCollectionName {
    fn from(collection: &KnowledgeCollection) -> Self {
        Self { id: collection.id.clone(), name: collection.name.clone() }
    }
}

/// The id a collection of the file (its id and name there) takes, when it is to keep one this server already has; `None`: a new id is minted.
pub type CollectionIdFor = Rc<dyn Fn(&GraphFileCollectionName) -> Option<String>>;

/// Options of [`unpack_graph_file`].
#[derive(Clone)]
pub struct UnpackGraphFileOptions {
    pub file: String,
    /// Where to unpack: it must not exist.
    pub dir: String,
    pub now: Date,
    /// Whether an id is in use on this server (a collection's new id is minted until it is not); `None`: none is.
    pub id_taken: Option<Rc<dyn Fn(&str) -> bool>>,
    /// An update keeps a copy's collection ids.
    pub collection_id_for: Option<CollectionIdFor>,
    /// Told why this server could not unpack the file; `None`: nobody is.
    pub logger: Option<Rc<dyn KnowledgeLogger>>,
}

/// Unpacks a graph file into `dir` and leaves it as a graph directory ready for its record: checked, without the exporting server's leftovers,
/// its collections under new ids, its files private. Fails with `KNOWLEDGE_INVALID` for anything that is not a graph file this build reads, and
/// `KNOWLEDGE_ERROR` when this server could not unpack it; either way `dir` is removed.
pub async fn unpack_graph_file(options: UnpackGraphFileOptions) -> Result<UnpackedGraphFile> {
    todo!()
}
