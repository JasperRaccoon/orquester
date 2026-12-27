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
use super::unpack_worker::{UnpackJob, UnpackReply, unpack_worker};
use super::zip_writer::{ZipFileWriter, ZipFileWriterOptions, ZipItem, ZipTooLargeError, ask_worker};
use crate::knowledge::store::entry_file::{parse_entry_file, serialize_entry_file};
use crate::knowledge::store::fs::{is_temp_name, read_text_or_null};
use crate::knowledge::store::ids::new_knowledge_collection_id;
use futures::StreamExt;
use orq_agent_profile_import_1::agent_profile::import::zip::ZipLimits;
use orq_agent_profile_infra_1::agent_profile::errors::AgentProfileError;
use orq_api_5::api_pkg::{
    KNOWLEDGE_GRAPH_DESCRIPTION_MAX, KNOWLEDGE_GRAPH_NAME_MAX, KNOWLEDGE_GRAPH_SUBJECT_MAX, KnowledgeCollection, KnowledgeEntryMeta, KnowledgeEntrySource,
    KnowledgeErrorCode, KnowledgeGraphPrompts, KnowledgeLinkState,
};
use orq_config_3::config_pkg::{
    KNOWLEDGE_GRAPH_EXPORT_FORMAT, KNOWLEDGE_GRAPH_EXPORT_MARKER_FILE, KNOWLEDGE_GRAPH_EXPORT_VERSION, KNOWLEDGE_GRAPH_ID_PATTERN,
    KNOWLEDGE_GRAPH_ORIGINAL_PROMPTS, KnowledgeGraphExportCounts, KnowledgeGraphExportGraph, KnowledgeGraphExportMarker, KnowledgeGraphExportMarkerRead,
    KnowledgeGraphExportMykg, KnowledgeLinkingStateRead, KnowledgeLinkingStateRecord, KnowledgeRelinkAttemptRecord, KnowledgeRelinkStateRecord,
    KnowledgeSchemaGrowthRecord, empty_knowledge_linking_state, is_knowledge_entry_id, knowledge_cluster_labels_path, knowledge_collections_path,
    knowledge_concept_families_path, knowledge_concept_merges_path, knowledge_concept_summaries_path, knowledge_entries_dir, knowledge_mykg_dir,
    knowledge_pair_checks_path, knowledge_state_path, parse_knowledge_collections_config, read_knowledge_graph_export_marker, read_knowledge_linking_state,
    serialize_knowledge_collections_file, serialize_knowledge_linking_state,
};
use orq_knowledge_linking_1::knowledge::linking::mykg_files::{
    COMMITTED_MANIFEST_FILE, GOOD_GRAPH_DIR, MYKG_MANIFEST_FILE, MYKG_SESSIONS_DIR, MykgSessionPaths, is_mykg_session_name, mykg_session_paths,
    read_failed_entry_ids,
};
use orq_knowledge_linking_1::knowledge::store::errors::{KnowledgeError, KnowledgeLogger};
use orq_root_5::ts_worker::start_ts_worker;
use rt::date::Date;
use rt::fs::{MkdirOptions, RmOptions, WriteFileOptions, mkdir, read_file, read_file_to_string, readdir, readdir_types, rm, stat, write_file_with};
use rt::json::{self, Value};
use rt::path::{basename, join};
use rt::{Error, LocalBoxFuture, Result, promise, re, str16};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use yaml_js::Object;
use zip_js::{ReadStreamOptions, ZipFile};

/// Where a graph keeps a file: of the appdir and the graph's directory.
type PathOf = fn(&str, Option<&str>) -> String;

/// The graph's derived files, by name in the file: what Orquester computed over the concept graph.
const DERIVED_FILES: [(&str, PathOf); 5] = [
    ("concept-merges.json", knowledge_concept_merges_path),
    ("pair-checks.json", knowledge_pair_checks_path),
    ("cluster-labels.json", knowledge_cluster_labels_path),
    ("concept-summaries.json", knowledge_concept_summaries_path),
    ("concept-families.json", knowledge_concept_families_path),
];

const ENTRIES_DIR: &str = "entries";
const COLLECTIONS_FILE: &str = "collections.json";
const STATE_FILE: &str = "state.json";
const MYKG_DIR: &str = "mykg";

fn is_top_level(name: &str) -> bool {
    [KNOWLEDGE_GRAPH_EXPORT_MARKER_FILE, ENTRIES_DIR, COLLECTIONS_FILE, STATE_FILE, MYKG_DIR].contains(&name)
        || DERIVED_FILES.iter().any(|(file, _)| *file == name)
}

/// myKG's own record of the exporting server's paths (see the header), and its log.
const SESSION_PATH_FILES: [&str; 2] = ["raw_input_folder.json", "working_directory.json"];
const SESSION_LOG_FILE: &str = "run.log";

/// Entry files read at once while exporting.
const ENTRY_READ_BATCH: usize = 64;

fn refused(message: impl AsRef<str>) -> Error {
    KnowledgeError::new(KnowledgeErrorCode::Invalid, format!("The graph file was refused: {}", message.as_ref())).into()
}

const NOT_AN_EXPORT: &str = "it is not a graph exported from Orquester's Knowledge tab.";
const NEWER_ORQUESTER: &str = "a newer Orquester made it. Update this Orquester, then import it again.";
const UNNAMED_CONCEPT_GRAPH: &str = "it holds a concept graph its linking state does not name.";

async fn is_file(path: &str) -> bool {
    stat(path).await.is_ok_and(|found| found.is_file())
}

/// Writes a file only this user reads.
async fn write_private(path: &str, content: impl AsRef<[u8]>) -> Result<()> {
    write_file_with(path, content, WriteFileOptions::new().mode(0o600)).await
}

/// `<entryId>.md` → the entry id.
fn entry_id_of(name: &str) -> Option<&str> {
    name.strip_suffix(".md").filter(|id| is_knowledge_entry_id(id))
}

/// What an unpacked graph file may hold. The upload is at most the shared upload limit; this bounds what it inflates to (text compresses about
/// tenfold) and how many files that is.
pub const GRAPH_FILE_LIMITS: ZipLimits = ZipLimits { max_entries: 2_000_000, max_bytes: 8 * 1024 * 1024 * 1024 };

/// The linking state a copy carries: where the concept graph is, the schema growth counters, what still waits to be linked and the re-link
/// bookkeeping (so nothing is re-linked twice). Never a run, a rebuild request, a session an interrupted full run left, a pause, an error,
/// workers or tokens: the importing server starts from the last completed concept graph and never by extracting it again.
pub fn reduced_state(state: &KnowledgeLinkingStateRecord, session: Option<&str>) -> KnowledgeLinkingStateRecord {
    let mut reduced = empty_knowledge_linking_state();
    reduced.session = session.map(str::to_owned);
    reduced.pending_entry_ids.clone_from(&state.pending_entry_ids);
    reduced.pending_since.clone_from(&state.pending_since);
    if session.is_some() {
        reduced.schema = KnowledgeSchemaGrowthRecord {
            entries_at_change: state.schema.entries_at_change,
            changed_since: state.schema.changed_since,
            ..KnowledgeSchemaGrowthRecord::default()
        };
        let attempts = state.relink.attempts.iter().map(|(id, attempt)| {
            let known = KnowledgeRelinkAttemptRecord { extra: json::Map::new(), ..attempt.clone() };
            (id.clone(), known)
        });
        reduced.relink = KnowledgeRelinkStateRecord {
            done: state.relink.done,
            gap_queue: state.relink.gap_queue.clone(),
            gap_pairs: state.relink.gap_pairs.clone(),
            prepared: state.relink.prepared.clone(),
            attempts: attempts.collect(),
            extra: json::Map::new(),
        };
    }
    reduced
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
    // To its end even when the caller stops waiting: it removes what it could not finish.
    rt::spawn(write(options)).await
}

async fn write(options: WriteGraphFileOptions) -> Result<WrittenGraphFile> {
    let graph_dir = Some(options.graph_dir.as_str());
    let state = read_state(&knowledge_state_path(&options.appdir, graph_dir)).await?;
    if state.current_run.is_some() {
        return Err(KnowledgeError::new(KnowledgeErrorCode::Busy, "This graph is being linked. Export it once linking has finished.").into());
    }
    let session = completed_session(&knowledge_mykg_dir(&options.appdir, graph_dir), state.session.as_deref()).await;
    let zip = ZipFileWriter::create(&options.path, ZipFileWriterOptions { max_bytes: options.max_bytes, when: Some(options.now) }).await?;
    let zip = Rc::new(zip);
    let written = fill_graph_file(&options, &zip, &state, session).await;
    if let Err(error) = written {
        zip.abort().await;
        let _ = rm(&options.path, RmOptions::FORCE).await;
        if error.is::<ZipTooLargeError>() {
            let message = format!("This graph's file would be larger than {} MB, the most an import accepts.", options.max_bytes.div_euclid(1024 * 1024));
            return Err(KnowledgeError::new(KnowledgeErrorCode::TooLarge, message).into());
        }
        return Err(error);
    }
    written
}

async fn fill_graph_file(
    options: &WriteGraphFileOptions, zip: &Rc<ZipFileWriter>, state: &KnowledgeLinkingStateRecord, session: Option<&str>,
) -> Result<WrittenGraphFile> {
    let graph_dir = Some(options.graph_dir.as_str());
    // Entries and collections in one turn of the store's chain: a save, edit or delete is fully in or fully out.
    let entries_dir = knowledge_entries_dir(&options.appdir, graph_dir);
    let collections_path = knowledge_collections_path(&options.appdir, graph_dir);
    let contents = (options.exclusive)(Box::pin(write_contents(zip.clone(), entries_dir, collections_path))).await?;
    zip.add(STATE_FILE, serialize_knowledge_linking_state(&reduced_state(state, session), None).as_bytes()).await?;
    for (name, path_of) in DERIVED_FILES {
        match read_file(&path_of(&options.appdir, graph_dir)).await {
            Ok(data) => zip.add(name, &data).await?,
            Err(error) if error.code() == Some("ENOENT") => {}
            Err(error) => return Err(error),
        }
    }
    if let Some(session) = session {
        let root = mykg_session_paths(&knowledge_mykg_dir(&options.appdir, graph_dir), session).root;
        // Not the daemon's copy of the good graph: `output/` is that graph here (no run is going on).
        let good_graph = format!("{GOOD_GRAPH_DIR}/");
        let keep = |rel: &str| {
            let names_paths = rel.strip_prefix("intermediate/").is_some_and(|name| SESSION_PATH_FILES.contains(&name));
            rel != SESSION_LOG_FILE && !rel.starts_with(&good_graph) && !names_paths
        };
        zip.add_many(list_tree(&root, &format!("{MYKG_DIR}/{MYKG_SESSIONS_DIR}/{session}"), keep).await?).await?;
    }
    let graph = options.graph.clone();
    let marker = KnowledgeGraphExportMarker {
        format: KNOWLEDGE_GRAPH_EXPORT_FORMAT.to_owned(),
        version: KNOWLEDGE_GRAPH_EXPORT_VERSION,
        exported_at: options.now.to_iso_string()?,
        graph: KnowledgeGraphExportGraph {
            name: graph.name,
            description: graph.description,
            subject: graph.subject,
            prompts: graph.prompts.as_str().to_owned(),
            lineage_id: graph.lineage_id.filter(|id| !id.is_empty()),
            source_lineage_id: graph.source_lineage_id.filter(|id| !id.is_empty()),
            ..KnowledgeGraphExportGraph::default()
        },
        counts: KnowledgeGraphExportCounts {
            entries: contents.entries,
            collections: contents.collections,
            concepts: if session.is_some() { options.concepts } else { 0 },
            ..KnowledgeGraphExportCounts::default()
        },
        mykg: KnowledgeGraphExportMykg {
            version: session.and(options.mykg_version.clone()),
            session: session.map(str::to_owned),
            ..KnowledgeGraphExportMykg::default()
        },
        ..KnowledgeGraphExportMarker::default()
    };
    zip.add(KNOWLEDGE_GRAPH_EXPORT_MARKER_FILE, format!("{}\n", json::stringify_pretty(&marker, 2)).as_bytes()).await?;
    let bytes = zip.finish().await?;
    Ok(WrittenGraphFile { bytes, entries: contents.entries, collections: contents.collections })
}

/// The graph's entries and collections, into the zip.
async fn write_contents(zip: Rc<ZipFileWriter>, entries_dir: String, collections_path: String) -> Result<GraphFileContents> {
    let mut names = readdir(&entries_dir).await.unwrap_or_default();
    rt::sort::sort(&mut names);
    names.retain(|name| entry_id_of(name).is_some());
    // Read several at a time (one turn of the event loop each would take long on a busy daemon), packed at once.
    let mut items = Vec::new();
    for batch in names.chunks(ENTRY_READ_BATCH) {
        let texts = promise::all(batch.iter().map(|name| {
            let path = join(&[&entries_dir, name]);
            async move { read_text_or_null(&path).await }
        }));
        for (name, text) in batch.iter().zip(texts.await?) {
            let (Some(id), Some(text)) = (entry_id_of(name), text) else { continue };
            // A file this build cannot read is not the store's entry either (it lists none for it).
            if let Ok(entry) = portable_entry(&text, id, None) {
                items.push(ZipItem::Data { name: format!("{ENTRIES_DIR}/{name}"), data: entry.into_bytes() });
            }
        }
    }
    let entries = items.len() as i64;
    zip.add_many(items).await?;
    let mut collections = 0;
    if let Some(text) = read_text_or_null(&collections_path).await? {
        collections = parse_knowledge_collections_config(&json::parse(&text)?)?.collections.len() as i64;
        zip.add(COLLECTIONS_FILE, text.as_bytes()).await?;
    }
    Ok(GraphFileContents { entries, collections })
}

/// The state on disk; a missing one is the empty state, a newer Orquester's or an unreadable one refuses the export.
async fn read_state(path: &str) -> Result<KnowledgeLinkingStateRecord> {
    let invalid = |message: &str| Err(KnowledgeError::new(KnowledgeErrorCode::Invalid, message).into());
    let Some(text) = read_text_or_null(path).await? else { return Ok(empty_knowledge_linking_state()) };
    match json::parse(&text).and_then(|raw| read_knowledge_linking_state(&raw)) {
        Ok(KnowledgeLinkingStateRead::Current { state }) => Ok(state),
        Ok(KnowledgeLinkingStateRead::Newer { .. }) => {
            invalid("This graph's linking state was written by a newer Orquester. Update Orquester to export it.")
        }
        Err(_) => invalid("This graph's linking state does not read, so it cannot be exported."),
    }
}

/// The session the state names when it holds a completed concept graph (its nodes and edges).
async fn completed_session<'a>(mykg_dir: &str, session: Option<&'a str>) -> Option<&'a str> {
    let session = session.filter(|session| is_mykg_session_name(session))?;
    let paths = mykg_session_paths(mykg_dir, session);
    (is_file(&paths.nodes).await && is_file(&paths.edges).await).then_some(session)
}

/// What an import changes in an entry: its collections' ids, and the link state it found ([`imported_link_state`]).
struct ImportedEntry<'a> {
    collection_ids: &'a HashMap<String, String>,
    link_state: KnowledgeLinkState,
}

/// The entry file without the chat that saved it: `savedFrom` keeps `by` only.
fn portable_entry(text: &str, id: &str, imported: Option<ImportedEntry<'_>>) -> Result<String> {
    let parsed = parse_entry_file(text, id)?;
    let mut extra = parsed.extra;
    // A `by` a newer build wrote is kept as written; nothing else of the stored mapping is.
    match extra.get("savedFrom").and_then(|stored| stored.as_object()?.get("by")).filter(|by| by.as_str().is_some()).cloned() {
        Some(by) => {
            extra.insert("savedFrom".to_owned(), Object::from_iter([("by".to_owned(), by)]).into());
        }
        None => {
            extra.shift_remove("savedFrom");
        }
    }
    let mut meta = KnowledgeEntryMeta { saved_from: KnowledgeEntrySource { by: parsed.meta.saved_from.by, session_id: None }, ..parsed.meta };
    if let Some(ImportedEntry { collection_ids, link_state }) = imported {
        // A collection the file does not hold keeps the id it had: it names nothing here either.
        for collection in &mut meta.collections {
            if let Some(id) = collection_ids.get(collection) {
                collection.clone_from(id);
            }
        }
        meta.link_state = link_state;
    }
    serialize_entry_file(&meta, &extra, &parsed.body)
}

/// The regular files under `root` that `keep` takes, as zip items named `<prefix>/<path>`, sorted (no temp files, no symlinks).
async fn list_tree(root: &str, prefix: &str, keep: impl Fn(&str) -> bool) -> Result<Vec<ZipItem>> {
    let mut items = Vec::new();
    // What is still to visit, last first: a directory is read when its turn comes.
    let mut waiting = vec![(root.to_owned(), String::new(), true)];
    while let Some((path, rel, directory)) = waiting.pop() {
        if !directory {
            items.push(ZipItem::Path { name: format!("{prefix}/{rel}"), path });
            continue;
        }
        let mut children = readdir_types(&path).await?;
        children.sort_by(|a, b| str16::compare(&b.name, &a.name));
        for child in children {
            let child_rel = if rel.is_empty() { child.name.clone() } else { format!("{rel}/{}", child.name) };
            if child.is_directory() || (child.is_file() && !is_temp_name(&child.name) && keep(&child_rel)) {
                waiting.push((join(&[&path, &child.name]), child_rel, child.is_directory()));
            }
        }
    }
    Ok(items)
}

// Import

/// The most a marker may weigh for [`peek_graph_file`] (an export writes well under 2 KB).
const PEEK_MARKER_MAX_BYTES: usize = 64 * 1024;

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
    let options = zip_js::Options { auto_close: false, decode_strings: true, validate_entry_sizes: true, strict_file_names: false };
    let zip = zip_js::open(file, options).await.ok()?;
    let peeked = peek(&zip).await;
    zip.close();
    peeked.ok().flatten()
}

async fn peek(zip: &ZipFile) -> Result<Option<PeekedGraphFile>> {
    if zip.entry_count() > GRAPH_FILE_LIMITS.max_entries as u64 {
        return Ok(None);
    }
    let mut entry_ids: Vec<String> = Vec::new();
    let mut marker: Option<Vec<u8>> = None;
    let mut entries = zip.each_entry()?;
    while let Some(entry) = entries.next().await? {
        let name = &entry.file_name;
        // `extract_zip`'s rules: no NUL or backslash, nothing absolute, no `.` or `..` segment.
        if name.contains(['\0', '\\']) || name.starts_with('/') || re!("^[A-Za-z]:").test(name) {
            return Ok(None);
        }
        let segments: Vec<&str> = name.split('/').filter(|segment| !segment.is_empty()).collect();
        if segments.iter().any(|segment| *segment == ".." || *segment == ".") {
            return Ok(None);
        }
        if name.ends_with('/') {
            continue;
        }
        match segments[..] {
            [ENTRIES_DIR, file] if file.ends_with(".md") => entry_ids.extend(entry_id_of(file).map(str::to_owned)),
            [KNOWLEDGE_GRAPH_EXPORT_MARKER_FILE] => {
                if marker.is_some() || entry.is_encrypted() || entry.uncompressed_size > PEEK_MARKER_MAX_BYTES as u64 {
                    return Ok(None);
                }
                let mut bytes = Vec::new();
                let mut stream = zip.open_read_stream(&entry, ReadStreamOptions::default()).await?;
                while let Some(chunk) = stream.next().await {
                    bytes.extend_from_slice(&chunk?);
                    if bytes.len() > PEEK_MARKER_MAX_BYTES {
                        return Ok(None);
                    }
                }
                marker = Some(bytes);
            }
            _ => {}
        }
    }
    let Some(marker) = marker else { return Ok(None) };
    let KnowledgeGraphExportMarkerRead::Marker { marker } = read_knowledge_graph_export_marker(&json::parse(&String::from_utf8_lossy(&marker))?) else {
        return Ok(None);
    };
    rt::sort::sort(&mut entry_ids);
    Ok(Some(PeekedGraphFile { lineage_id: marker.graph.lineage_id, source_lineage_id: marker.graph.source_lineage_id, entry_ids }))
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
    // To its end even when the caller stops waiting: it removes what it could not finish.
    rt::spawn(unpack_or_remove(options)).await
}

async fn unpack_or_remove(options: UnpackGraphFileOptions) -> Result<UnpackedGraphFile> {
    mkdir(&options.dir, MkdirOptions { recursive: false, mode: 0o700 }).await?;
    let unpacked = unpack(&options).await;
    if unpacked.is_err() {
        let _ = rm(&options.dir, RmOptions::RECURSIVE_FORCE).await;
    }
    unpacked
}

async fn unpack(options: &UnpackGraphFileOptions) -> Result<UnpackedGraphFile> {
    let dir = options.dir.as_str();
    extract(options).await?;
    for name in readdir(dir).await? {
        if !is_top_level(&name) {
            return Err(refused(format!("it holds \"{}\", which is not part of a graph file.", str16::slice(&name, 0, 80))));
        }
    }
    let marker = read_marker(dir).await?;
    let entries = check_entries(&join(&[dir, ENTRIES_DIR])).await?;
    let renamed = rename_collections(&join(&[dir, COLLECTIONS_FILE]), options).await?;
    let collection_ids: Rc<HashMap<String, String>> =
        Rc::new(renamed.iter().map(|collection| (collection.source_id.clone(), collection.id.clone())).collect());
    for (name, _) in DERIVED_FILES {
        check_json(&join(&[dir, name]), name).await?;
    }
    let state = check_state(&join(&[dir, STATE_FILE])).await?;
    let mykg_dir = join(&[dir, MYKG_DIR]);
    let session = check_concept_graph(&mykg_dir, state.session.as_deref()).await?;
    let mut reduced = reduced_state(&state, session);
    let listed: HashSet<&str> = state.pending_entry_ids.iter().map(String::as_str).collect();
    let held = match session {
        Some(session) => concept_graph_entries(&mykg_session_paths(&mykg_dir, session)).await,
        None => None,
    };
    let mut pending = Vec::new();
    for batch in entries.chunks(ENTRY_READ_BATCH) {
        // Several at a time: one by one, each takes turns of a busy daemon's event loop.
        let writes = batch.iter().map(|entry| {
            let link_state = imported_link_state(entry, listed.contains(entry.id.as_str()), held.as_ref());
            // Without a concept graph every entry is still to be linked.
            if session.is_none() || link_state == KnowledgeLinkState::Pending {
                pending.push(entry.id.clone());
            }
            let (id, path) = (entry.id.clone(), join(&[dir, ENTRIES_DIR, &format!("{}.md", entry.id)]));
            let collection_ids = collection_ids.clone();
            async move {
                let text = read_file_to_string(&path).await?;
                write_private(&path, portable_entry(&text, &id, Some(ImportedEntry { collection_ids: &collection_ids, link_state }))?).await
            }
        });
        promise::all(writes).await?;
    }
    reduced.pending_since = if pending.is_empty() { None } else { Some(reduced.pending_since.map_or_else(|| options.now.to_iso_string(), Ok)?) };
    reduced.pending_entry_ids = pending;
    write_private(&join(&[dir, STATE_FILE]), serialize_knowledge_linking_state(&reduced, None)).await?;
    rm(&join(&[dir, KNOWLEDGE_GRAPH_EXPORT_MARKER_FILE]), RmOptions::FORCE).await?;
    in_worker(UnpackJob::Private { root: dir.to_owned() }).await?;
    Ok(UnpackedGraphFile {
        graph: graph_of(&marker),
        counts: UnpackedGraphCounts {
            entries: entries.len() as i64,
            collections: collection_ids.len() as i64,
            concepts: if session.is_some() { marker.counts.concepts } else { 0 },
        },
        entry_ids: entries.into_iter().map(|entry| entry.id).collect(),
        lineage_id: marker.graph.lineage_id,
        source_lineage_id: marker.graph.source_lineage_id,
        exported_at: Some(marker.exported_at).filter(|at| !at.is_empty()),
        collections: renamed,
    })
}

/// Extracts the zip. A refusal of the zip itself is the import's refusal; a failure of this server (no space, no permission) is said as that,
/// never as a bad file and never with a path.
async fn extract(options: &UnpackGraphFileOptions) -> Result<()> {
    let job = UnpackJob::Extract { file: options.file.clone(), dir: options.dir.clone(), limits: GRAPH_FILE_LIMITS };
    let Err(error) = in_worker(job).await else { return Ok(()) };
    if !error.is::<AgentProfileError>() {
        return Err(error);
    }
    // `extract_zip` wraps whatever stopped it: `… could not be extracted (<the error's message>)`.
    let wrapped = re!(r"could not be extracted \((.*)\)\.?$", "s").exec(error.message());
    let Some(inner) = wrapped.as_ref().map(|found| found.str(1)) else {
        if error.message().contains("not a readable zip file") {
            return Err(refused("it is not a readable zip file."));
        }
        return Err(refused(error.message().strip_prefix("The zip file was refused: ").unwrap_or(error.message())));
    };
    let Some(code) = re!("^([A-Z][A-Z0-9]{2,}): ").exec(inner) else { return Err(refused("it is damaged: it could not be unpacked.")) };
    if let Some(logger) = &options.logger {
        logger.error(&format!("knowledge: a graph file could not be unpacked ({inner})"));
    }
    let message = match code.str(1) {
        "ENOSPC" | "EDQUOT" => "This server has no space left to unpack the graph file.",
        _ => "This server could not unpack the graph file. See the daemon log.",
    };
    Err(KnowledgeError::new(KnowledgeErrorCode::Error, message).into())
}

/// An entry of the file: its id and link state there.
struct FileEntry {
    id: String,
    link_state: KnowledgeLinkState,
}

/// The entries the concept graph holds, and those myKG gave up on.
struct HeldEntries {
    linked: HashSet<String>,
    failed: HashSet<String>,
}

/// The link state an imported entry starts with (see the header). `listed`: the file's state says it waits. `held`: `None` when there is no
/// concept graph, or its record of its entries does not read (the entry then keeps its state).
fn imported_link_state(entry: &FileEntry, listed: bool, held: Option<&HeldEntries>) -> KnowledgeLinkState {
    if listed || entry.link_state == KnowledgeLinkState::Pending {
        return KnowledgeLinkState::Pending;
    }
    match held {
        Some(held) if entry.link_state == KnowledgeLinkState::Failed => {
            if held.failed.contains(&entry.id) {
                KnowledgeLinkState::Failed
            } else if held.linked.contains(&entry.id) {
                KnowledgeLinkState::Linked
            } else {
                KnowledgeLinkState::Pending
            }
        }
        _ => entry.link_state,
    }
}

/// The entries the concept graph was last built from (the last good run's manifest) and those myKG gave up on; `None` when no manifest reads.
async fn concept_graph_entries(paths: &MykgSessionPaths) -> Option<HeldEntries> {
    for path in [join(&[&paths.root, COMMITTED_MANIFEST_FILE]), join(&[&paths.intermediate, MYKG_MANIFEST_FILE])] {
        let Ok(Value::Object(manifest)) = read_file_to_string(&path).await.and_then(|text| json::parse(&text)) else { continue };
        let linked = manifest.keys().filter_map(|key| basename(key).strip_suffix(".md").map(str::to_owned)).collect();
        return Some(HeldEntries { linked, failed: read_failed_entry_ids(&paths.intermediate).await.into_iter().collect() });
    }
    None
}

async fn read_marker(dir: &str) -> Result<KnowledgeGraphExportMarker> {
    let text = read_text_or_null(&join(&[dir, KNOWLEDGE_GRAPH_EXPORT_MARKER_FILE])).await.ok().flatten();
    let raw = text.and_then(|text| json::parse(&text).ok()).ok_or_else(|| refused(NOT_AN_EXPORT))?;
    match read_knowledge_graph_export_marker(&raw) {
        KnowledgeGraphExportMarkerRead::Marker { marker } => Ok(marker),
        KnowledgeGraphExportMarkerRead::Newer { .. } => Err(refused(NEWER_ORQUESTER)),
        KnowledgeGraphExportMarkerRead::Foreign => Err(refused(NOT_AN_EXPORT)),
    }
}

/// `text`'s first `max` characters, trimmed.
fn cut(text: &str, max: usize) -> String {
    str16::trim(&str16::slice(text, 0, max as i64)).to_owned()
}

fn one_line(text: &str) -> String {
    str16::trim(&re!(r"\s+", "g").replace(text, " ")).to_owned()
}

/// The record fields, cut to this build's limits (the registry numbers a name that is taken).
fn graph_of(marker: &KnowledgeGraphExportMarker) -> UnpackedGraphRecord {
    let mut name = cut(&one_line(&marker.graph.name), KNOWLEDGE_GRAPH_NAME_MAX);
    if name.is_empty() || KNOWLEDGE_GRAPH_ID_PATTERN.test(&name) {
        name = "Imported graph".to_owned();
    }
    let original = marker.graph.prompts == KNOWLEDGE_GRAPH_ORIGINAL_PROMPTS;
    let subject = marker.graph.subject.replace("\r\n", "\n").replace('\r', "\n");
    UnpackedGraphRecord {
        name,
        description: cut(&one_line(&marker.graph.description), KNOWLEDGE_GRAPH_DESCRIPTION_MAX),
        // The original prompts take no subject.
        subject: if original { String::new() } else { cut(str16::trim(&subject), KNOWLEDGE_GRAPH_SUBJECT_MAX) },
        prompts: if original { KnowledgeGraphPrompts::Original } else { KnowledgeGraphPrompts::Neutral },
    }
}

/// `names` of a directory; `None` when it is not there. A file in its place refuses the graph file.
async fn check_dir(path: &str, name: &str) -> Result<Option<Vec<String>>> {
    match readdir(path).await {
        Ok(names) => Ok(Some(names)),
        Err(error) if error.code() == Some("ENOENT") => Ok(None),
        Err(error) if error.code() == Some("ENOTDIR") => Err(refused(format!("\"{name}\" is not a folder."))),
        Err(error) => Err(error),
    }
}

/// Every file among the entries is an entry that reads; answers each one's id and link state.
async fn check_entries(dir: &str) -> Result<Vec<FileEntry>> {
    let mut names = check_dir(dir, ENTRIES_DIR).await?.unwrap_or_default();
    rt::sort::sort(&mut names);
    let mut entries = Vec::with_capacity(names.len());
    for name in names {
        let path = join(&[dir, &name]);
        let id = match entry_id_of(&name) {
            Some(id) if is_file(&path).await => id,
            _ => return Err(refused(format!("\"{ENTRIES_DIR}/{}\" is not an entry.", str16::slice(&name, 0, 80)))),
        };
        match read_file_to_string(&path).await.and_then(|text| parse_entry_file(&text, id)) {
            Ok(parsed) => entries.push(FileEntry { id: id.to_owned(), link_state: parsed.meta.link_state }),
            Err(error) => return Err(refused(format!("the entry {id} does not read ({}).", error.message()))),
        }
    }
    Ok(entries)
}

/// The collections file is rewritten with a new id for every collection (see the header); answers old id → new id. Records this build cannot
/// read are kept as they are: they name no collection here.
async fn rename_collections(path: &str, options: &UnpackGraphFileOptions) -> Result<Vec<UnpackedGraphCollection>> {
    let Some(raw) = check_json(path, COLLECTIONS_FILE).await? else { return Ok(Vec::new()) };
    let mut file = parse_knowledge_collections_config(&raw).map_err(|error| refused(format!("{COLLECTIONS_FILE} does not read ({}).", error.message())))?;
    let mut ids: HashMap<String, String> = HashMap::new();
    let mut minted: HashSet<String> = HashSet::new();
    // Ids the copy keeps first, so a minted one never takes one of them.
    if let Some(id_for) = &options.collection_id_for {
        for collection in &file.collections {
            let kept = id_for(&GraphFileCollectionName { id: collection.id.clone(), name: collection.name.clone() });
            if let Some(kept) = kept.filter(|kept| re!("^kc_[a-z0-9]{10}$").test(kept) && !minted.contains(kept)) {
                minted.insert(kept.clone());
                ids.insert(collection.id.clone(), kept);
            }
        }
    }
    let mut renamed = Vec::with_capacity(file.collections.len());
    for collection in &mut file.collections {
        let id = ids.get(&collection.id).cloned().unwrap_or_else(|| {
            let mut id = new_knowledge_collection_id();
            while minted.contains(&id) || options.id_taken.as_ref().is_some_and(|taken| taken(&id)) {
                id = new_knowledge_collection_id();
            }
            id
        });
        minted.insert(id.clone());
        let source_id = std::mem::replace(&mut collection.id, id.clone());
        ids.insert(source_id.clone(), id.clone());
        renamed.push(UnpackedGraphCollection { source_id, id, name: collection.name.clone() });
    }
    write_private(path, format!("{}\n", json::stringify_pretty(&serialize_knowledge_collections_file(&file), 2))).await?;
    Ok(renamed)
}

/// The file's JSON value; `None` when the file is not there.
async fn check_json(path: &str, name: &str) -> Result<Option<Value>> {
    match read_file_to_string(path).await {
        Ok(text) => json::parse(&text).map(Some).map_err(|_| refused(format!("{name} does not read."))),
        Err(error) if error.code() == Some("ENOENT") => Ok(None),
        Err(_) => Err(refused(format!("\"{name}\" is not a file."))),
    }
}

async fn check_state(path: &str) -> Result<KnowledgeLinkingStateRecord> {
    let Some(raw) = check_json(path, STATE_FILE).await? else { return Ok(empty_knowledge_linking_state()) };
    match read_knowledge_linking_state(&raw) {
        Ok(KnowledgeLinkingStateRead::Current { state }) => Ok(state),
        Ok(KnowledgeLinkingStateRead::Newer { .. }) => Err(refused(NEWER_ORQUESTER)),
        Err(_) => Err(refused(format!("{STATE_FILE} does not read."))),
    }
}

/// The concept graph is exactly the session the state names, with its nodes and edges, and nothing else under `mykg/`; without a session there
/// is no `mykg/` at all. What would tie it to the exporting server is removed. Answers the session.
async fn check_concept_graph<'a>(mykg_dir: &str, session: Option<&'a str>) -> Result<Option<&'a str>> {
    let names = check_dir(mykg_dir, MYKG_DIR).await?;
    let Some(session) = session else {
        return if names.is_some() { Err(refused(UNNAMED_CONCEPT_GRAPH)) } else { Ok(None) };
    };
    if !is_mykg_session_name(session) {
        return Err(refused("its linking state names a concept graph this Orquester cannot read."));
    }
    let names = names.ok_or_else(|| refused("its concept graph is missing."))?;
    if names.iter().any(|name| name != MYKG_SESSIONS_DIR) {
        return Err(refused(format!("\"{MYKG_DIR}\" holds more than the concept graph.")));
    }
    if readdir(&join(&[mykg_dir, MYKG_SESSIONS_DIR])).await.unwrap_or_default() != [session] {
        return Err(refused(UNNAMED_CONCEPT_GRAPH));
    }
    let paths = mykg_session_paths(mykg_dir, session);
    if !is_file(&paths.nodes).await || !is_file(&paths.edges).await {
        return Err(refused("its concept graph is incomplete (no nodes or no edges)."));
    }
    for name in SESSION_PATH_FILES {
        rm(&join(&[&paths.intermediate, name]), RmOptions::RECURSIVE_FORCE).await?;
    }
    rm(&join(&[&paths.root, SESSION_LOG_FILE]), RmOptions::RECURSIVE_FORCE).await?;
    Ok(Some(session))
}

/// Runs one unpack job in a worker thread (`unpack_worker.rs`), off the event loop; its error comes back as thrown (an `AgentProfileError` with
/// its status and code, an errno error with its code).
async fn in_worker(job: UnpackJob) -> Result<()> {
    match ask_worker(start_ts_worker(unpack_worker), job, "unpack").await? {
        UnpackReply::Done => Ok(()),
        UnpackReply::Failed { message, profile: Some(profile), .. } => Err(AgentProfileError::new(profile.status, profile.code, message).into()),
        UnpackReply::Failed { message, errno, .. } => {
            let error = Error::new(message);
            Err(errno.into_iter().filter(|code| !code.is_empty()).fold(error, Error::with_code))
        }
    }
}

#[cfg(test)]
#[path = "graph_file_test.rs"]
mod graph_file_test;
