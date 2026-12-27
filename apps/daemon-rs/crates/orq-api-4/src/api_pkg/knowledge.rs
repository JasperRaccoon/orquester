//! Port of packages/api/src/knowledge.ts
//!
//! Knowledge Graph: the built-in "Knowledge Graph" plugin (spec docs/superpowers/specs/2026-10-23-knowledge-graph-plugin-design.md).
//!
//! One server-wide knowledge base of **entries** (saved posts, threads, articles, notes), labelled with **collections**. myKG extracts
//! **concepts** and the edges between them from the entries; the daemon serves search and traversal itself, scoped to the collections
//! the calling chat can see (its Agent Profile's `knowledgeCollections`; a chat with no profile sees all).
//!
//! Indexing ("linking") runs myKG in its `agent-claude-code` inbox mode; the daemon answers the inbox with ordinary Claude Code
//! agent-chat sessions it owns ([`KnowledgeSessionOwner`]), which work through the two worker tools.
//!
//! Every plain object here has a `Default` and reads a missing field as it: these shapes are only ever cast in TS. In
//! an answer (a chat's agent host may be older or newer than the daemon it asks) a field of an odd shape reads as its default too, and a list
//! item that cannot be read is left out. Where TS writes `extends`, the base is a flattened field the struct derefs to, so its fields read
//! as the struct's own.

use indexmap::IndexMap;
use orq_config_1::config_pkg::workflows::{AccountPolicy, AccountPolicyStrategy};
use rt::str16;
use serde::{Deserialize, Serialize};
use std::ops::{Deref, DerefMut};
use std::sync::LazyLock;

/// `Default` of a string union: what a missing field reads as.
macro_rules! default_is {
    ($($name:ident::$variant:ident),+ $(,)?) => {
        $(impl Default for $name {
            fn default() -> Self {
                $name::$variant
            }
        })+
    };
}
/// TS `interface A extends B`: `A` derefs to its flattened `B` field.
macro_rules! extends {
    ($($name:ident.$field:ident: $base:ident),+ $(,)?) => {
        $(impl Deref for $name {
            type Target = $base;
            fn deref(&self) -> &$base {
                &self.$field
            }
        }
        impl DerefMut for $name {
            fn deref_mut(&mut self) -> &mut $base {
                &mut self.$field
            }
        })+
    };
}

// Limits (enforced by the daemon; the UI mirrors them)

/// One entry's body, in UTF-8 bytes.
pub const KNOWLEDGE_ENTRY_MAX_BYTES: usize = 200_000;
/// Items in one save request (a bulk import is split by the agent).
pub const KNOWLEDGE_SAVE_MAX_ENTRIES: usize = 100;
/// Entries one merge combines: 2..KNOWLEDGE_MERGE_MAX_ENTRIES.
pub const KNOWLEDGE_MERGE_MAX_ENTRIES: usize = 10;
pub const KNOWLEDGE_TITLE_MAX: usize = 200;
pub const KNOWLEDGE_COLLECTIONS_MAX: usize = 100;
pub const KNOWLEDGE_COLLECTION_NAME_MAX: usize = 60;
pub const KNOWLEDGE_COLLECTION_DESCRIPTION_MAX: usize = 200;
pub const KNOWLEDGE_SEARCH_DEFAULT_LIMIT: usize = 8;
pub const KNOWLEDGE_SEARCH_MAX_LIMIT: usize = 25;
/// Entries one search can page through (all pages together).
pub const KNOWLEDGE_SEARCH_MAX_RESULTS: usize = 200;
/// Example entries in `similar_to` / `unlike`.
pub const KNOWLEDGE_SIMILAR_MAX_EXAMPLES: usize = 10;
/// Values in one filter list (`kinds`, `authors`).
pub const KNOWLEDGE_FILTER_MAX_VALUES: usize = 20;
/// Values per facet (the most frequent first).
pub const KNOWLEDGE_FACET_MAX_VALUES: usize = 30;
/// Entries in one similarity graph before it is truncated to the most recent.
pub const KNOWLEDGE_SIMILARITY_GRAPH_MAX_NODES: usize = 2_000;
pub const KNOWLEDGE_SIMILARITY_GRAPH_DEFAULT_NODES: usize = 1_000;
/// Nearest neighbours drawn per entry in the similarity graph (1..KNOWLEDGE_SIMILARITY_GRAPH_MAX_K).
pub const KNOWLEDGE_SIMILARITY_GRAPH_DEFAULT_K: usize = 3;
pub const KNOWLEDGE_SIMILARITY_GRAPH_MAX_K: usize = 8;
/// Concepts returned by one graph request before it is truncated to the most connected.
pub const KNOWLEDGE_GRAPH_MAX_NODES: usize = 2_000;
/// Worker chats at once: at least this many, and no upper bound (the accounts' usage limits are the ceiling).
pub const KNOWLEDGE_CONCURRENCY_MIN: i64 = 1;
pub const KNOWLEDGE_CONCURRENCY_DEFAULT: i64 = 4;
/// Saves are coalesced: a run starts this long after the last save…
pub const KNOWLEDGE_LINK_DEBOUNCE_MS: i64 = 20_000;
/// …and never later than this after the first pending one.
pub const KNOWLEDGE_LINK_MAX_WAIT_MS: i64 = 120_000;

rt::string_enum! {
    /// Collection colours are palette keys, not CSS: the UI maps them to chart tokens so they follow the theme.
    pub enum KnowledgeColor {
        Chart1 = "chart-1",
        Chart2 = "chart-2",
        Chart3 = "chart-3",
        Chart4 = "chart-4",
        Chart5 = "chart-5",
        Chart6 = "chart-6",
    }
}
/// Every [`KnowledgeColor`].
pub const KNOWLEDGE_COLORS: &[KnowledgeColor] = KnowledgeColor::ALL;
default_is!(KnowledgeColor::Chart1);

// Graphs (docs/superpowers/specs/2026-12-03-knowledge-multiple-graphs-design.md)

pub const KNOWLEDGE_GRAPHS_MAX: usize = 20;
pub const KNOWLEDGE_GRAPH_NAME_MAX: usize = 60;
pub const KNOWLEDGE_GRAPH_DESCRIPTION_MAX: usize = 200;
pub const KNOWLEDGE_GRAPH_SUBJECT_MAX: usize = 600;
/// TS mirrors these two between the api and config packages; here they are one.
pub use orq_config_3::config_pkg::knowledge_graphs::{KNOWLEDGE_GRAPH_ID_PATTERN, KNOWLEDGE_ROOT_GRAPH_ID};

rt::string_enum! {
    /// [`KnowledgeGraphInfo::prompts`].
    pub enum KnowledgeGraphPrompts { Original = "original", Neutral = "neutral" }
}

/// Whether a graph is linked with the original prompts, which take no subject (a daemon that does not say: the root graph only).
pub fn knowledge_graph_has_no_subject(graph: &KnowledgeGraphInfo) -> bool {
    graph.prompts.map_or(graph.root, |prompts| prompts == KnowledgeGraphPrompts::Original)
}

/// One independent knowledge base: its own entries, collections, concept graph, search index, insights and linking state. Nothing crosses
/// between two graphs.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeGraphInfo {
    /// `kg_…`; stable across renames.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub id: String,
    /// Unique (case-insensitive), trimmed, 1..KNOWLEDGE_GRAPH_NAME_MAX.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub name: String,
    /// One line, ≤ KNOWLEDGE_GRAPH_DESCRIPTION_MAX. May be "".
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub description: String,
    /// "Visible to chats without a profile": an open graph behaves as the single knowledge base always did; a private one (false) is known
    /// only to chats whose Agent Profile selects it.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub global_chats: bool,
    /// What the material is and what is worth modelling in it (≤ KNOWLEDGE_GRAPH_SUBJECT_MAX; may be ""): the subject of the graph's
    /// indexing prompts. Always "" for a graph with the original prompts (`prompts`), the root graph included.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub subject: String,
    /// The root graph ([`KNOWLEDGE_ROOT_GRAPH_ID`]).
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub root: bool,
    /// The indexing prompts the graph is linked with: `original`, the prompts written for the first knowledge base (the root graph's, and an
    /// imported graph's that was built with them), which take no subject; `neutral`, the subject-neutral ones with `subject`. Fixed for the
    /// graph's life. Absent from a daemon that predates it: the root graph's are original, every other graph's neutral.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub prompts: Option<KnowledgeGraphPrompts>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub created_at: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub updated_at: String,
}

/// An Agent Profile, by id and name.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeProfileRef {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub id: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub name: String,
}

/// A graph with its counts and state.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeGraphView {
    #[serde(flatten)]
    pub info: KnowledgeGraphInfo,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub entries: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub concepts: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub collections: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub failed_entries: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub linking: KnowledgeLinkingState,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub tokens: KnowledgeTokens,
    /// Agent Profiles that select the whole graph (`knowledgeGraphs`).
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub profiles: Vec<KnowledgeProfileRef>,
    /// Whether the caller can search something in it (always true for the user).
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub searchable: bool,
    /// Why the graph could not be opened; null while it is open.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub error: Option<String>,
}

/// GET /api/knowledge/graphs: for the user, every graph, the default graph first; for a chat (`sessionId`, or an in-chat agent's
/// principal), only the graphs it knows.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeGraphsResponse {
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub graphs: Vec<KnowledgeGraphView>,
    /// The graph a request that names none is answered from; null when the caller knows none.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub default_graph_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CreateKnowledgeGraphRequest {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    /// Default false: a new graph is private.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub global_chats: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UpdateKnowledgeGraphRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub global_chats: Option<bool>,
}

/// A graph file's name ends with this (docs/superpowers/specs/2026-12-03-knowledge-graph-export-import-design.md).
pub const KNOWLEDGE_GRAPH_FILE_SUFFIX: &str = ".orquester-graph.zip";

/// The file name a graph is exported under: its name without the characters a file system refuses, then the suffix.
pub fn knowledge_graph_file_name(graph_name: &str) -> String {
    let stem = rt::re!(r#"[\u0000-\u001f\u007f<>:"/\\|?*]+"#, "g").replace(graph_name, " ");
    let stem = rt::re!(r"\s+", "g").replace(&stem, " ");
    let stem = str16::trim(&stem).trim_start_matches('.');
    let stem = str16::slice(stem, 0, 80);
    let stem = str16::trim(&stem);
    format!("{}{KNOWLEDGE_GRAPH_FILE_SUFFIX}", if stem.is_empty() { "graph" } else { stem })
}

/// What an import brought.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeGraphImported {
    pub entries: i64,
    pub collections: i64,
    pub concepts: i64,
}

/// POST `knowledge_routes::GRAPH_IMPORT` (a graph file as the raw `application/octet-stream` body), 201: the new graph, always private and in
/// no Agent Profile, and what the file brought.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ImportKnowledgeGraphResponse {
    pub graph: KnowledgeGraphView,
    pub imported: KnowledgeGraphImported,
}

// Updating a copy from a newer graph file (docs/superpowers/specs/2026-12-12-knowledge-graph-update-from-file-design.md)

/// The query flag a client sends on `knowledge_routes::GRAPH_IMPORT` when it can show an update: a file whose graph is a copy here then
/// answers 200 [`KnowledgeGraphUpdateOffer`] instead of the 409 `KNOWLEDGE_GRAPH_EXISTS` an older client gets.
pub const KNOWLEDGE_GRAPH_IMPORT_OFFER_UPDATE_QUERY: &str = "offerUpdate";

rt::string_enum! {
    /// How an update treats what was changed in the copy.
    pub enum KnowledgeGraphUpdateMode { KeepOwn = "keep-own", Mirror = "mirror" }
}
/// Every [`KnowledgeGraphUpdateMode`].
pub const KNOWLEDGE_GRAPH_UPDATE_MODES: &[KnowledgeGraphUpdateMode] = KnowledgeGraphUpdateMode::ALL;

/// How long a preview is kept for its update (the upload is not kept past it).
pub const KNOWLEDGE_GRAPH_UPDATE_PREVIEW_TTL_MS: i64 = 30 * 60_000;
/// The most items a preview list carries (its `count` is the whole).
pub const KNOWLEDGE_GRAPH_UPDATE_LIST_MAX: usize = 200;
/// The most characters of paragraphs a document's body diff carries (its `truncated` says when it was cut).
pub const KNOWLEDGE_GRAPH_UPDATE_DIFF_MAX_CHARS: usize = 6_000;

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeGraphUpdateDoc {
    pub id: String,
    pub title: String,
}

/// One run of a document body diff: paragraphs the same in both (collapsed to a count), or removed / added text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum KnowledgeTextDiffPart {
    Same { paragraphs: i64 },
    Removed { text: String },
    Added { text: String },
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeTextDiff {
    pub parts: Vec<KnowledgeTextDiffPart>,
    /// Cut at [`KNOWLEDGE_GRAPH_UPDATE_DIFF_MAX_CHARS`].
    pub truncated: bool,
}

rt::string_enum! {
    /// A field of a document a person edits, as a preview names it.
    pub enum KnowledgeGraphUpdateField {
        Title = "title",
        Kind = "kind",
        Author = "author",
        Handle = "handle",
        Url = "url",
        PostedAt = "postedAt",
        Collections = "collections",
        Body = "body",
    }
}

rt::string_enum! {
    /// [`KnowledgeGraphUpdateChangedDoc::changed_in`]: who changed it since the last update.
    pub enum KnowledgeGraphUpdateChangedIn {
        /// The source.
        File = "file",
        Here = "here",
        Both = "both",
        /// A copy without a baseline (imported before updates), which cannot tell.
        Unknown = "unknown",
    }
}
default_is!(KnowledgeGraphUpdateChangedIn::Unknown);

/// A document of the file that differs from the copy's: what differs, and the body's diff from the copy's text to the file's (null when the
/// body is the same).
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeGraphUpdateChangedDoc {
    #[serde(flatten)]
    pub doc: KnowledgeGraphUpdateDoc,
    pub changed_in: KnowledgeGraphUpdateChangedIn,
    pub fields: Vec<KnowledgeGraphUpdateField>,
    /// The title the copy has, when it differs from the file's.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title_here: Option<String>,
    pub body: Option<KnowledgeTextDiff>,
}

/// A capped list with its whole count.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeGraphUpdateList<T> {
    pub count: i64,
    /// At most [`KNOWLEDGE_GRAPH_UPDATE_LIST_MAX`], by title.
    pub items: Vec<T>,
}
impl<T> Default for KnowledgeGraphUpdateList<T> {
    fn default() -> Self {
        KnowledgeGraphUpdateList { count: 0, items: Vec::new() }
    }
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeGraphUpdateCollection {
    /// The copy's collection id; null for one the file adds.
    pub id: Option<String>,
    pub name: String,
    /// A rename in the file: the name the copy has.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name_here: Option<String>,
    /// Agent Profiles here that select it (named when it is to go).
    pub profiles: Vec<KnowledgeProfileRef>,
}

/// A count before and after an update.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeGraphUpdateCounts {
    pub before: i64,
    pub after: i64,
}

/// Linking an update asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeGraphUpdateLinking {
    pub entries: i64,
    pub tasks: i64,
}

/// What one choice would leave.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeGraphUpdateOutcome {
    pub entries: KnowledgeGraphUpdateCounts,
    /// After: the file's concepts (the copy's own documents add theirs once linked).
    pub concepts: KnowledgeGraphUpdateCounts,
    /// Linking it asks for here: the copy's own documents and their estimated myKG tasks (0 and 0 for Mirror).
    pub linking: KnowledgeGraphUpdateLinking,
    /// Collections of the copy that go, with the Agent Profiles that select them.
    pub collections_removed: Vec<KnowledgeGraphUpdateCollection>,
    /// Documents of the copy that go: removed in the file, and (Mirror) the copy's own.
    pub entries_removed: i64,
}

/// TS `Record<KnowledgeGraphUpdateMode, KnowledgeGraphUpdateOutcome>`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", default)]
pub struct KnowledgeGraphUpdateOutcomes {
    pub keep_own: KnowledgeGraphUpdateOutcome,
    pub mirror: KnowledgeGraphUpdateOutcome,
}
impl KnowledgeGraphUpdateOutcomes {
    /// `outcomes[mode]`.
    pub const fn get(&self, mode: KnowledgeGraphUpdateMode) -> &KnowledgeGraphUpdateOutcome {
        match mode {
            KnowledgeGraphUpdateMode::KeepOwn => &self.keep_own,
            KnowledgeGraphUpdateMode::Mirror => &self.mirror,
        }
    }
}

/// What the file says of itself (the name the user picked is the client's).
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeGraphUpdateFile {
    pub graph_name: String,
    pub exported_at: Option<String>,
}

/// The copy's last import or update from its source.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeGraphUpdateReceived {
    pub exported_at: Option<String>,
    pub at: String,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeGraphUpdateCollectionChanges {
    pub added: Vec<KnowledgeGraphUpdateCollection>,
    pub renamed: Vec<KnowledgeGraphUpdateCollection>,
    pub removed: Vec<KnowledgeGraphUpdateCollection>,
}

/// What the file brings.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeGraphUpdateFileChanges {
    pub added: KnowledgeGraphUpdateList<KnowledgeGraphUpdateDoc>,
    /// Changed in the file (`file`, `both`), or differing without a baseline (`unknown`).
    pub updated: KnowledgeGraphUpdateList<KnowledgeGraphUpdateChangedDoc>,
    pub removed: KnowledgeGraphUpdateList<KnowledgeGraphUpdateDoc>,
    pub collections: KnowledgeGraphUpdateCollectionChanges,
}

/// What was changed in the copy.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeGraphUpdateLocalChanges {
    /// Documents saved here (not from the file).
    pub own: KnowledgeGraphUpdateList<KnowledgeGraphUpdateDoc>,
    /// The file's documents edited here only (`here`); the file's version replaces them.
    pub edited: KnowledgeGraphUpdateList<KnowledgeGraphUpdateChangedDoc>,
    /// The file's documents deleted here; they come back. Always empty when not `exact`.
    pub deleted: KnowledgeGraphUpdateList<KnowledgeGraphUpdateDoc>,
    /// Collections created here.
    pub collections: Vec<KnowledgeGraphUpdateCollection>,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeGraphUpdatePreview {
    pub file: KnowledgeGraphUpdateFile,
    /// Null for a copy without a baseline.
    pub last_received: Option<KnowledgeGraphUpdateReceived>,
    /// False for a copy without a baseline: `changed_in` is `unknown`, and deleted-here documents read as new.
    pub exact: bool,
    /// The file was exported before the version the copy last received.
    pub older: bool,
    /// Nothing in the file differs from the copy, and nothing was changed here.
    pub nothing_to_update: bool,
    pub file_changes: KnowledgeGraphUpdateFileChanges,
    pub local_changes: KnowledgeGraphUpdateLocalChanges,
    pub outcomes: KnowledgeGraphUpdateOutcomes,
    /// After what was compared: the key order the daemon answers in. Names this preview for [`ApplyKnowledgeGraphUpdateRequest`].
    pub preview_id: String,
    /// When the preview (and the upload behind it) is dropped. ISO.
    pub expires_at: String,
    /// The copy the file updates.
    pub graph: KnowledgeGraphView,
}

/// 200 from `knowledge_routes::GRAPH_IMPORT` (with the offer flag) when the file's graph is a copy here.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeGraphUpdateOffer {
    pub update: KnowledgeGraphUpdatePreview,
}

/// POST `knowledge_routes::graph_update`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplyKnowledgeGraphUpdateRequest {
    pub preview_id: String,
    pub mode: KnowledgeGraphUpdateMode,
}

/// What an update did.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeGraphUpdateApplied {
    pub added: i64,
    pub updated: i64,
    pub removed: i64,
    pub linking: i64,
}

/// 200: the copy as updated, and what was done.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplyKnowledgeGraphUpdateResponse {
    pub graph: KnowledgeGraphView,
    pub mode: KnowledgeGraphUpdateMode,
    pub applied: KnowledgeGraphUpdateApplied,
}

// Collections

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeCollection {
    /// `kc_` + 10 lowercase base32 chars; stable across renames.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub id: String,
    /// Unique (case-insensitive), trimmed, 1..KNOWLEDGE_COLLECTION_NAME_MAX.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub name: String,
    /// One line, ≤ KNOWLEDGE_COLLECTION_DESCRIPTION_MAX. May be "".
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub description: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub color: KnowledgeColor,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub created_at: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub updated_at: String,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeCollectionView {
    #[serde(flatten)]
    pub collection: KnowledgeCollection,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub entry_count: i64,
    /// Agent Profiles whose `knowledgeCollections` include this collection.
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub profiles: Vec<KnowledgeProfileRef>,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeCollectionsResponse {
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub collections: Vec<KnowledgeCollectionView>,
    /// Entries with no collection ("Unfiled"; only Global chats see them).
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub unfiled_count: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub total_entries: i64,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CreateKnowledgeCollectionRequest {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<KnowledgeColor>,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UpdateKnowledgeCollectionRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<KnowledgeColor>,
}

// Entries

rt::string_enum! {
    /// How far an entry is in the graph.
    pub enum KnowledgeLinkState {
        /// Saved and searchable by text and meaning; not linked yet.
        Pending = "pending",
        /// Its concepts are in the graph.
        Linked = "linked",
        /// The last run could not extract it (see the status's `last_error`).
        Failed = "failed",
    }
}
rt::string_enum! {
    /// [`KnowledgeEntrySource::by`].
    pub enum KnowledgeSavedBy { Agent = "agent", User = "user" }
}
default_is!(KnowledgeLinkState::Pending, KnowledgeSavedBy::User);

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeEntrySource {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub by: KnowledgeSavedBy,
    /// The chat that saved it (`by: "agent"`).
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeEntryMeta {
    /// `ke_` + 12 lowercase base32 chars. Also the myKG input file stem.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub id: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub title: String,
    /// Free-form: "post", "thread", "article", "note", "case study"… Default "note".
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub kind: String,
    /// Display name, e.g. "Om Patel".
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub author: Option<String>,
    /// Without the "@", e.g. "om_patel5".
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub handle: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub url: Option<String>,
    /// When the original was posted (ISO date or date-time), if known.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub posted_at: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub saved_at: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub updated_at: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub saved_from: KnowledgeEntrySource,
    /// Collection ids; may be empty (Unfiled).
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub collections: Vec<String>,
    /// sha256 hex of the normalized body (dedup and embedding cache key).
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub content_hash: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub link_state: KnowledgeLinkState,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeEntry {
    #[serde(flatten)]
    pub meta: KnowledgeEntryMeta,
    /// The verbatim text (site chrome stripped, never paraphrased).
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub body: String,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeEntrySummary {
    #[serde(flatten)]
    pub meta: KnowledgeEntryMeta,
    /// One or two lines from the body (the best-matching passage in search results).
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub snippet: String,
    /// Concepts linked to this entry that the caller can see.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub link_count: i64,
    /// Ready-made Markdown citation; see [`knowledge_citation`].
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub citation: String,
}

/// The entries route's query string.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeEntriesQuery {
    /// Collection id, or "unfiled", or absent for every visible entry.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collection: Option<String>,
    /// Newest first.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<i64>,
    /// [`KnowledgeSearchFilters`] lists (`kinds`, `authors`, `years`): comma-separated, or a JSON array of strings (a value starting with
    /// "[") when a value itself holds a comma; see [`encode_knowledge_filter_list`]. Plus ISO bounds (`postedAfter`, `postedBefore`,
    /// `savedAfter`, `savedBefore`); same meaning as in search.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kinds: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authors: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub years: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub posted_after: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub posted_before: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub saved_after: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub saved_before: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeEntriesResponse {
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub entries: Vec<KnowledgeEntrySummary>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub next_cursor: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UpdateKnowledgeEntryRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub author: Option<Option<String>>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub handle: Option<Option<String>>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub url: Option<Option<String>>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub posted_at: Option<Option<String>>,
    /// Collection ids or names. Changing only these never queues a linking run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collections: Option<Vec<String>>,
}

/// POST /api/knowledge/entries/merge: duplicates into one entry, in one step. The kept entry gets the union of every merged entry's
/// collections (its own first, then the others' in `ids` order), and `title`/`body` when given; the others are deleted. Every id must be
/// visible to the caller (else `KNOWLEDGE_NOT_FOUND`), and everything is checked before anything changes.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeMergeRequest {
    /// 2..KNOWLEDGE_MERGE_MAX_ENTRIES distinct entry ids.
    pub ids: Vec<String>,
    /// The entry kept, one of `ids`; absent: [`knowledge_merge_keep`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keep: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The combined text when the caller rewrote it; absent: the kept entry's text stays.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// The calling chat (set by the daemon for tool calls).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeMergeResponse {
    /// The kept entry, as an entry edit answers it.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub kept: KnowledgeEntryDetail,
    /// The other ids, all deleted.
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub deleted: Vec<String>,
}

/// TS `Pick<KnowledgeEntryMeta, "id" | "savedAt">`: what [`knowledge_merge_keep`] reads of an entry.
pub trait KnowledgeMergeCandidate {
    fn id(&self) -> &str;
    fn saved_at(&self) -> &str;
}
impl KnowledgeMergeCandidate for KnowledgeEntryMeta {
    fn id(&self) -> &str {
        &self.id
    }
    fn saved_at(&self) -> &str {
        &self.saved_at
    }
}
impl KnowledgeMergeCandidate for KnowledgeEntrySummary {
    fn id(&self) -> &str {
        &self.meta.id
    }
    fn saved_at(&self) -> &str {
        &self.meta.saved_at
    }
}
impl<T: KnowledgeMergeCandidate + ?Sized> KnowledgeMergeCandidate for &T {
    fn id(&self) -> &str {
        (**self).id()
    }
    fn saved_at(&self) -> &str {
        (**self).saved_at()
    }
}
impl<T: KnowledgeMergeCandidate + ?Sized> KnowledgeMergeCandidate for std::rc::Rc<T> {
    fn id(&self) -> &str {
        (**self).id()
    }
    fn saved_at(&self) -> &str {
        (**self).saved_at()
    }
}

/// The entry a merge keeps when the caller names none: the oldest by `saved_at` (an unreadable date counts as oldest), the same instant
/// keeping the smaller id. The daemon and the Knowledge tab's duplicate banner both use it, so the banner's confirmation names the entry
/// the daemon keeps.
pub fn knowledge_merge_keep<T: KnowledgeMergeCandidate>(entries: &[T]) -> Option<&T> {
    let time = |iso: &str| {
        let at = rt::date::parse(iso);
        if at.is_finite() { at } else { f64::NEG_INFINITY }
    };
    let mut entries = entries.iter();
    let mut keep = entries.next()?;
    for entry in entries {
        let a = time(entry.saved_at());
        let b = time(keep.saved_at());
        if a < b || (a == b && str16::compare(entry.id(), keep.id()).is_lt()) {
            keep = entry;
        }
    }
    Some(keep)
}

// Saving (agents; the UI edits through UpdateKnowledgeEntryRequest)

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeSaveItem {
    pub body: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub posted_at: Option<String>,
    /// At least one. Each is a collection id or an exact (case-insensitive) collection name.
    pub collections: Vec<String>,
}

/// A collection a save creates first.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeNewCollection {
    pub name: String,
    pub description: String,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeSaveRequest {
    pub entries: Vec<KnowledgeSaveItem>,
    /// Collections to create first; `entries[].collections` may then name them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_collections: Option<Vec<KnowledgeNewCollection>>,
    /// The calling chat (set by the daemon for tool calls).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

rt::string_enum! {
    /// [`KnowledgeSaveResult::status`].
    pub enum KnowledgeSaveStatus {
        /// A new entry.
        Saved = "saved",
        /// Same URL or near-identical text as `entry_id`, which was kept; any new collections were added to it.
        Duplicate = "duplicate",
    }
}
rt::string_enum! {
    /// [`KnowledgeSaveResponse::linking`]: whether a linking run is now queued or already running.
    pub enum KnowledgeSaveLinking { Queued = "queued", Running = "running", NotNeeded = "not-needed" }
}
default_is!(KnowledgeSaveStatus::Saved, KnowledgeSaveLinking::NotNeeded);

/// An entry close in meaning to a saved one.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeSaveSimilar {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub entry_id: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub title: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub similarity: f64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub citation: String,
}

/// A similarity cluster, by label and size.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeClusterRef {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub label: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub size: i64,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeSaveResult {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub entry_id: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub status: KnowledgeSaveStatus,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub title: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub collections: Vec<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub citation: String,
    /// A `saved` entry's possible duplicates already in the knowledge base (similar in meaning at or above the model's `duplicate` threshold,
    /// any collection the caller can see), closest first, up to 3. Empty when none, or when the entry could not be embedded within the save's
    /// wait. Absent from an older daemon.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub similar: Option<Vec<KnowledgeSaveSimilar>>,
    /// The similarity cluster a `saved` entry joins, by its nearest embedded neighbours (phase 2 spec, "Novelty"); null when none or not
    /// embedded within the save's wait. Absent from an older daemon.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub cluster: Option<Option<KnowledgeClusterRef>>,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeSaveResponse {
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub results: Vec<KnowledgeSaveResult>,
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub created_collections: Vec<KnowledgeCollection>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub linking: KnowledgeSaveLinking,
}

// Concepts and the graph

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeConceptRef {
    /// myKG's node id (`<type>-<slug>`).
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub id: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub name: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub r#type: String,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeConceptAttribute {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub value: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub confidence: f64,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeConcept {
    #[serde(flatten)]
    pub concept_ref: KnowledgeConceptRef,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub confidence: f64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub description: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub aliases: Vec<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub attributes: IndexMap<String, KnowledgeConceptAttribute>,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeEdge {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub id: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub r#type: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub from: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub to: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub confidence: f64,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeGraphNode {
    #[serde(flatten)]
    pub concept_ref: KnowledgeConceptRef,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub confidence: f64,
    /// Visible collections of the visible entries behind it (colouring).
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub collections: Vec<String>,
    /// Visible entries behind it.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub entry_count: i64,
    /// Visible edges touching it.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub degree: i64,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeGraphQuery {
    /// Comma-separated collection ids; absent = every visible collection.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collections: Option<String>,
    /// A concept or entry id: return its neighbourhood instead of the whole graph.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focus: Option<String>,
    /// Hops around `focus` (1..3, default 2).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub depth: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeGraphTotals {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub nodes: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub edges: i64,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeGraphResponse {
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub nodes: Vec<KnowledgeGraphNode>,
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub edges: Vec<KnowledgeEdge>,
    /// True when the visible graph had more than `limit` nodes and the most connected were kept.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub truncated: bool,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub totals: KnowledgeGraphTotals,
}

/// A concept one edge away.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeConceptNeighbor {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub edge: KnowledgeEdge,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub concept: KnowledgeConceptRef,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeSimilarConcept {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub concept: KnowledgeConceptRef,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub similarity: f64,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeConceptDetail {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub concept: KnowledgeConcept,
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub collections: Vec<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub entries: Vec<KnowledgeEntrySummary>,
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub neighbors: Vec<KnowledgeConceptNeighbor>,
    /// Concepts merged into this one as duplicates (phase 2 spec, "Concept merges"). Absent from an older daemon.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub merged_from: Option<Vec<KnowledgeConceptRef>>,
    /// Other concepts of the same type close in meaning but below the merge bar, closest first, up to 5. Absent from an older daemon.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub similar_concepts: Option<Vec<KnowledgeSimilarConcept>>,
    /// Every visible entry linked to it (ids, newest first, up to 2,000), where `entries` holds only the newest 50 in full; the graph's "show
    /// its entries" marks these. Absent from an older daemon.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub entry_ids: Option<Vec<String>>,
    /// A neutral summary written from every visible entry behind the concept (quality round 4): what the concept is, and each entry's own
    /// position on it, attributed. Absent from an older daemon, for a concept with one entry, or before it is written.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub summary: Option<KnowledgeConceptSummary>,
    /// The concept family this concept belongs to (quality round 5): concepts of one type that answer the same question in different ways
    /// ("Warm up for 48 hours", "… 5-7 days"), with one neutral summary of every member's positions. Absent from an older daemon or for a
    /// concept with no family.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub family: Option<KnowledgeConceptFamily>,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeConceptFamily {
    /// Stable id of the family.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub id: String,
    /// The question the members answer, e.g. "Warm-up length before the first post".
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub name: String,
    /// The visible member concepts, this one included.
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub concepts: Vec<KnowledgeConceptRef>,
    /// Every visible member entry's position, attributed; absent until written.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub summary: Option<KnowledgeConceptSummary>,
}

/// One visible entry's own claim about a concept (its numbers, conditions, verdict), in the entry's words.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeConceptPosition {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub entry_id: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub title: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub author: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub claim: String,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeConceptSummary {
    /// One or two neutral sentences: what the concept is, without any one entry's numbers or verdict.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub text: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub positions: Vec<KnowledgeConceptPosition>,
}

rt::string_enum! {
    /// [`KnowledgeConceptMerge::source`].
    pub enum KnowledgeConceptMergeSource { Checked = "checked" }
}

/// One automatic concept merge (phase 2 spec, "Concept merges").
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeConceptMerge {
    /// Stable id of the merge (undo with DELETE `knowledge_routes::concept_merge`).
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub id: String,
    /// The concept kept.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub into: KnowledgeConceptRef,
    /// The concepts folded into it.
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub merged: Vec<KnowledgeConceptRef>,
    /// Lowest pairwise similarity of the names that justified it.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub similarity: f64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub created_at: String,
    /// `checked`: an LLM check confirmed a pair the name guards refused; absent: the automatic rule (or an older daemon).
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub source: Option<KnowledgeConceptMergeSource>,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeConceptMergesResponse {
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub merges: Vec<KnowledgeConceptMerge>,
}

rt::string_enum! {
    /// Who found that two entries disagree (phase 2 spec, "Contradictions").
    pub enum KnowledgeContradictionSource {
        /// A concept of one contradicts a concept of the other in the concept graph.
        Graph = "graph",
        /// An LLM pair check said so.
        Checked = "checked",
    }
}
default_is!(KnowledgeContradictionSource::Graph);

/// Two concepts that contradict each other.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeConceptPair {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub from: KnowledgeConceptRef,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub to: KnowledgeConceptRef,
}

/// Why another entry is shown next to this one (labelled in the UI, spec "Similar entries").
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum KnowledgeRelatedReason {
    /// Close in meaning (embeddings).
    Meaning {
        #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
        similarity: f64,
    },
    /// Shares concepts from linking (up to 3 named).
    Concepts {
        #[serde(default, deserialize_with = "rt::serde_ext::lenient_vec")]
        concepts: Vec<KnowledgeConceptRef>,
        #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
        shared: i64,
        /// Those of them that few entries have (phase 2 spec, "Hybrid similarity"); absent from an older daemon.
        #[serde(default, deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
        distinctive: Option<Vec<KnowledgeConceptRef>>,
    },
    /// The two entries disagree.
    Contradicts {
        #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
        source: KnowledgeContradictionSource,
        #[serde(default, deserialize_with = "rt::serde_ext::lenient_vec")]
        pairs: Vec<KnowledgeConceptPair>,
        #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
        note: Option<String>,
    },
    /// Same author or handle.
    Author {
        #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
        value: String,
    },
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeSimilarEntry {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub entry: KnowledgeEntrySummary,
    /// Cosine similarity of the two entries' mean vectors; null when either has no vectors yet.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub similarity: Option<f64>,
    /// At least one reason; meaning first when present.
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub reasons: Vec<KnowledgeRelatedReason>,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeEntryDetail {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub entry: KnowledgeEntry,
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub concepts: Vec<KnowledgeConceptRef>,
    /// Other visible entries sharing concepts with this one, most shared first.
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub related: Vec<KnowledgeEntrySummary>,
    /// Visible entries related by meaning, shared concepts or author, best first, each with its reasons (up to 8). Absent from a daemon that
    /// predates the retrieval spec.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub similar: Option<Vec<KnowledgeSimilarEntry>>,
    /// Visible entries so close in meaning they may be the same content (similarity ≥ the model's `duplicate` threshold), closest first, up to
    /// 3. Absent from an older daemon.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub possible_duplicates: Option<Vec<KnowledgeSimilarEntry>>,
    /// What this entry adds (phase 2 spec, "Novelty"): its concepts no other visible entry has, and the similarity cluster it sits in. Absent
    /// from an older daemon, or before the entry has vectors.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub novelty: Option<KnowledgeNovelty>,
    /// Every visible entry this one disagrees with (graph or checked), checked first then closest, up to 20; independent of the `similar` cap,
    /// so none is hidden. Absent from an older daemon.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub disagreements: Option<Vec<KnowledgeDisagreement>>,
    /// How many disagreements there are in total, when more than `disagreements` holds.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub disagreements_total: Option<i64>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub citation: String,
}

/// One entry an entry disagrees with (phase 2 spec, "Contradictions").
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeDisagreement {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub entry: KnowledgeEntrySummary,
    /// Similarity of the two entries; null when either has no vectors.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub similarity: Option<f64>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub source: KnowledgeContradictionSource,
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub pairs: Vec<KnowledgeConceptPair>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub note: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeNovelty {
    /// Concepts linked only to this entry among visible entries (up to 8).
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub new_concepts: Vec<KnowledgeConceptRef>,
    /// The similarity-graph cluster the entry falls in (null: none yet, or a singleton).
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub cluster: Option<KnowledgeClusterRef>,
}

/// An entry or a concept, told apart by `kind`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum KnowledgeItem {
    Entry { entry: KnowledgeEntryDetail },
    Concept { concept: KnowledgeConceptDetail },
}

/// GET /api/knowledge/items/:id: an entry id (`ke_…`) or a concept id.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeItemResponse {
    #[serde(flatten)]
    pub item: KnowledgeItem,
    /// The graph the item is in (a citation opens the Knowledge tab on it). Absent from a daemon that predates graphs.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub graph_id: Option<String>,
}

// Search

/// Metadata filters, applied while ranking (like visibility). Every list matches any of its values (case-insensitive); different fields must
/// all match. Date bounds are inclusive ISO dates or date-times compared on the first 10 characters (YYYY-MM-DD) when either side is a bare
/// date; an entry with no `posted_at` never passes a `posted…` bound.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeSearchFilters {
    /// Entry kinds ("thread", "article", …).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kinds: Option<Vec<String>>,
    /// Author display names or handles (with or without "@").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authors: Option<Vec<String>>,
    /// Years ("2026") of `posted_at`, else `saved_at`: the same rule as the `years` facet.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub years: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub posted_after: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub posted_before: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub saved_after: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub saved_before: Option<String>,
}

rt::string_enum! {
    pub enum KnowledgeSearchSort {
        /// Best match first (the default).
        Relevance = "relevance",
        /// Best match first with a recency boost (newer `posted_at`, else `saved_at`, ranks higher).
        Recent = "recent",
        /// Every match, newest saved first.
        Newest = "newest",
    }
}
default_is!(KnowledgeSearchSort::Relevance);

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeSearchRequest {
    /// Words to search by meaning and keywords. At least one of `query` and `similar_to`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    /// Narrow to these (ids or names); always intersected with what the caller can see.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collections: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<i64>,
    /// The calling chat (set by the daemon for tool calls).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filters: Option<KnowledgeSearchFilters>,
    /// "More like these" entry ids (visible ones; ≤ KNOWLEDGE_SIMILAR_MAX_EXAMPLES). Never returned themselves.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub similar_to: Option<Vec<String>>,
    /// "Less like these" entry ids, with `similar_to` (≤ KNOWLEDGE_SIMILAR_MAX_EXAMPLES). Never returned themselves.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unlike: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sort: Option<KnowledgeSearchSort>,
    /// Spread near-identical results apart (maximal marginal relevance). Default true.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diverse: Option<bool>,
    /// The previous page's `next_cursor`; the rest of the request must be the same.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    /// Also count kinds, authors, collections and years over every match.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub facets: Option<bool>,
}

rt::string_enum! {
    /// Which signals found an entry.
    pub enum KnowledgeMatchSignal { Keyword = "keyword", Meaning = "meaning", Concept = "concept", Similar = "similar" }
}
rt::string_enum! {
    /// How strong a hit is, from the model's thresholds and keyword coverage (spec "Match bands").
    pub enum KnowledgeMatchBand { Strong = "strong", Good = "good", Weak = "weak" }
}
default_is!(KnowledgeMatchBand::Weak);

/// Character (UTF-16) offsets into a body, the chunk's index and the entry's chunk count.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeMatchPassage {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub start: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub end: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub chunk: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub chunks: i64,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeEntryMatch {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub band: KnowledgeMatchBand,
    /// At least one; in this order when several.
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub via: Vec<KnowledgeMatchSignal>,
    /// Query words found in the entry (lowercased as typed, for highlighting).
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub terms: Vec<String>,
    /// The best-matching chunk. Null when no chunk matched by meaning.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub passage: Option<KnowledgeMatchPassage>,
    /// Concepts through which the graph expansion found it (up to 3).
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub concepts: Vec<KnowledgeConceptRef>,
}

/// [`KnowledgeSearchHit::Entry`].
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeEntryHit {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub score: f64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub entry: KnowledgeEntrySummary,
    /// Absent from a daemon that predates the retrieval spec.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub r#match: Option<KnowledgeEntryMatch>,
}

/// TS `KnowledgeConceptRef & { description }`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeHitConcept {
    #[serde(flatten)]
    pub concept_ref: KnowledgeConceptRef,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub description: Option<String>,
}

/// An entry, by id and title.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeEntryTitle {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub id: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub title: String,
}

/// [`KnowledgeSearchHit::Concept`].
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeConceptHit {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub score: f64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub concept: KnowledgeHitConcept,
    /// Up to 3 visible entries behind it, best first.
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub entry_ids: Vec<String>,
    /// The same entries with their titles (absent from an older daemon).
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub entries: Option<Vec<KnowledgeEntryTitle>>,
}

/// One search result, told apart by `kind`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum KnowledgeSearchHit {
    Entry(KnowledgeEntryHit),
    Concept(KnowledgeConceptHit),
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeFacetCount {
    /// The value to filter by (a kind, an author's handle or name, a collection id, a year).
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub value: String,
    /// How to show it ("Om Patel (@om_patel5)", a collection's name, "2026").
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub label: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub count: i64,
}

/// Counts over a set of entries, most frequent first, up to KNOWLEDGE_FACET_MAX_VALUES each.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeFacets {
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub kinds: Vec<KnowledgeFacetCount>,
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub authors: Vec<KnowledgeFacetCount>,
    /// Visible collections only; Unfiled as value "unfiled" for callers that see it.
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub collections: Vec<KnowledgeFacetCount>,
    /// By `posted_at`, else `saved_at`, newest year first.
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub years: Vec<KnowledgeFacetCount>,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeSearchResponse {
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub hits: Vec<KnowledgeSearchHit>,
    /// The collection ids the search ran over.
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub searched: Vec<String>,
    /// Entries matching in all (every page; capped at KNOWLEDGE_SEARCH_MAX_RESULTS). Absent from an older daemon.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub total: Option<i64>,
    /// Pass as `cursor` for the next page; null on the last. Absent from an older daemon.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<Option<String>>,
    /// With `facets: true`.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub facets: Option<KnowledgeFacets>,
}

/// POST /api/knowledge/facets: counts over every visible entry the narrowing and filters keep.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeFacetsRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collections: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filters: Option<KnowledgeSearchFilters>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeFacetsResponse {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub facets: KnowledgeFacets,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub total: i64,
}

// Similarity graph (spec "Similarity layer")

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeSimilarityGraphQuery {
    /// Comma-separated collection ids; absent = every visible collection.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collections: Option<String>,
    /// Neighbours per entry, 1..KNOWLEDGE_SIMILARITY_GRAPH_MAX_K (default KNOWLEDGE_SIMILARITY_GRAPH_DEFAULT_K).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub k: Option<i64>,
    /// Most recent embedded entries kept, 1..KNOWLEDGE_SIMILARITY_GRAPH_MAX_NODES.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeSimilarityNode {
    /// The entry id.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub id: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub title: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub kind: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub author: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub handle: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub saved_at: String,
    /// Visible collections.
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub collections: Vec<String>,
    /// Index into `clusters`.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub cluster: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub degree: i64,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeSimilarityEdge {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub from: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub to: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub similarity: f64,
    /// Part of the maximum spanning forest (keeps every component connected); the rest are k-NN edges.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub tree: bool,
    /// Concepts the two entries share (phase 2 spec, "Hybrid similarity"). Absent from an older daemon.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub shared_concepts: Option<i64>,
    /// True when the two entries contradict each other (phase 2 spec, "Contradictions"). Absent from an older daemon.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub contradicts: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeSimilarityCluster {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub id: i64,
    /// Entries in it.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub size: i64,
    /// Its most distinctive topic concept (never a person or organization), else its most distinctive title words; null for singletons.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub label: Option<String>,
    /// Its most distinctive concepts, best first, up to 5 (phase 2 spec, "Cross navigation"). Absent from an older daemon.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub concepts: Option<Vec<KnowledgeConceptRef>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeSimilarityGraphTotals {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub entries: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub embedded: i64,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeSimilarityGraphResponse {
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub nodes: Vec<KnowledgeSimilarityNode>,
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub edges: Vec<KnowledgeSimilarityEdge>,
    /// Largest first; a cluster = a community of closely similar entries (modularity over each entry's nearest neighbours).
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub clusters: Vec<KnowledgeSimilarityCluster>,
    /// True when more embedded entries were visible than `limit` (the most recent were kept).
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub truncated: bool,
    /// Visible entries, and how many of them have vectors (only those can be drawn).
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub totals: KnowledgeSimilarityGraphTotals,
}

// Insights (phase 2 spec, "Insights")

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeInsightsQuery {
    /// Comma-separated collection ids or names (`unfiled` for entries in none); default every visible one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collections: Option<String>,
    /// Up to this many items per list (1–50, default 20).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<i64>,
}

/// [`KnowledgeContradiction::also`] by the side each entry joins.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeContradictionJoins {
    /// Those making `a`'s point against `b`.
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub a: Vec<KnowledgeEntrySummary>,
    /// Those making `b`'s point against `a`.
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub b: Vec<KnowledgeEntrySummary>,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeContradiction {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub a: KnowledgeEntrySummary,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub b: KnowledgeEntrySummary,
    /// Similarity of the two entries; null when either has no vectors.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub similarity: Option<f64>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub source: KnowledgeContradictionSource,
    /// The contradicting concept pairs (graph), possibly empty for `checked`.
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub pairs: Vec<KnowledgeConceptPair>,
    /// The checker's one-line explanation, or the graph edge's context; null when none.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub note: Option<String>,
    /// Other entries that make the same point against the same side (insights fold them into this one: a very similar note, or a concept pair in
    /// common), each once; absent when none.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub also: Option<Vec<KnowledgeEntrySummary>>,
    /// One entry can join each side on a different point. Absent when there is no `also`, and from an older daemon.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub also_joins: Option<KnowledgeContradictionJoins>,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeBridge {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub entry: KnowledgeEntrySummary,
    /// The similarity clusters it links (its own first).
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub clusters: Vec<KnowledgeClusterRef>,
    /// The concepts that tie it to the other clusters.
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub concepts: Vec<KnowledgeConceptRef>,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeSingleSource {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub concept: KnowledgeConceptRef,
    /// The only visible entry behind it.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub entry: KnowledgeEntrySummary,
    /// The entry's cluster, when it has one.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub cluster: Option<KnowledgeClusterRef>,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeLinkGap {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub a: KnowledgeEntrySummary,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub b: KnowledgeEntrySummary,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub similarity: f64,
    /// True when both are queued for re-linking.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub queued: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeInsightsTotals {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub contradictions: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub bridges: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub single_source: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub gaps: i64,
}

/// GET /api/knowledge/insights
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeInsightsResponse {
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub contradictions: Vec<KnowledgeContradiction>,
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub bridges: Vec<KnowledgeBridge>,
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub single_source: Vec<KnowledgeSingleSource>,
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub gaps: Vec<KnowledgeLinkGap>,
    /// Totals before `limit`.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub totals: KnowledgeInsightsTotals,
}

// Visibility

/// What a caller sees. `All`: a chat with no profile, or the user in the UI (includes Unfiled). Otherwise exactly these collection ids (no
/// Unfiled).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum KnowledgeVisibility {
    All,
    Collections { ids: Vec<String> },
}

// Linking (status, runs, workers)

rt::string_enum! {
    pub enum KnowledgeRunMode { Full = "full", Update = "update", GrowSchema = "grow-schema", Rebuild = "rebuild" }
}
rt::string_enum! {
    pub enum KnowledgePauseReason {
        UsageLimit = "usage-limit",
        NoAccount = "no-account",
        NotInstalled = "not-installed",
        PluginOff = "plugin-off",
        Error = "error",
    }
}
default_is!(KnowledgeRunMode::Update);

/// The graph a queued linking waits for.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeLinkingBehind {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub graph_id: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeLinkingProgress {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub done: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub total: i64,
}

/// What a graph's linking does now, told apart by `state`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum KnowledgeLinkingState {
    #[default]
    Idle,
    Queued {
        pending_entries: i64,
        starts_at: String,
        /// The graph whose linking it waits for (one graph does LLM work at a time); absent: its own timer.
        #[serde(skip_serializing_if = "Option::is_none")]
        behind: Option<KnowledgeLinkingBehind>,
    },
    Running {
        run_id: String,
        mode: KnowledgeRunMode,
        /// myKG step name, e.g. "pass2".
        step: String,
        /// Tasks answered / created so far in this run, when known.
        progress: Option<KnowledgeLinkingProgress>,
        /// Entries saved since the run started (they go in the next run).
        pending_entries: i64,
    },
    Paused { reason: KnowledgePauseReason, message: String, resumes_at: Option<String>, pending_entries: i64 },
}

rt::string_enum! {
    /// [`KnowledgeRunSummary::outcome`].
    pub enum KnowledgeRunOutcome { Running = "running", Ok = "ok", Failed = "failed", Cancelled = "cancelled" }
}
rt::string_enum! {
    /// [`KnowledgeWorkerView::state`].
    pub enum KnowledgeWorkerState { Running = "running", Done = "done", Failed = "failed" }
}
default_is!(KnowledgeRunOutcome::Running, KnowledgeWorkerState::Running);

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeRunSummary {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub id: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub mode: KnowledgeRunMode,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub started_at: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub finished_at: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub duration_ms: Option<i64>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub entries: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub tasks: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub tokens_in: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub tokens_out: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub outcome: KnowledgeRunOutcome,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeWorkerView {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub session_id: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub account_id: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub run_id: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub state: KnowledgeWorkerState,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub tasks: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub started_at: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub finished_at: Option<String>,
}

/// Tokens in and out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeTokenCount {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub r#in: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub out: i64,
}

/// TS `KnowledgeStatus["tokens"]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeTokens {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub week: KnowledgeTokenCount,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub total: KnowledgeTokenCount,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeLastError {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub message: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub at: String,
}

/// Automatic re-linking progress.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeRelinkProgress {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub pending: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub done: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub total: i64,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeStatus {
    /// The graph these counts and this linking state are of. Absent from a daemon that predates graphs.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub graph_id: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub enabled: bool,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub installed: bool,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub entries: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub concepts: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub edges: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub collections: i64,
    /// Entries whose last run could not link them (`link_state: "failed"`); see `last_error`. 0 from a daemon that predates it.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub failed_entries: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub linking: KnowledgeLinkingState,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub last_run: Option<KnowledgeRunSummary>,
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub recent_runs: Vec<KnowledgeRunSummary>,
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub workers: Vec<KnowledgeWorkerView>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub tokens: KnowledgeTokens,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub last_error: Option<KnowledgeLastError>,
    /// Whether the embedding model is installed and loadable: false while an install still has to fetch it (search then ranks on text only, and
    /// nothing gets embedded). Absent from a daemon that predates it.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub embedding_model_ready: Option<bool>,
    /// Automatic concept merges in effect (phase 2 spec). Absent from an older daemon.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub concept_merges: Option<i64>,
    /// Automatic re-linking (phase 2 spec, "Re-linking"): entries still to re-link with neighbour context or as link gaps; null when nothing is
    /// left. Absent from an older daemon.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub relink: Option<Option<KnowledgeRelinkProgress>>,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeRebuildEstimate {
    pub entries: i64,
    /// Expected myKG tasks (LLM calls) for a full re-extraction: an approximation (`KnowledgeLinkingService::rebuild_estimate`).
    pub tasks: i64,
}

// Settings (stored on the plugin's plugins.json record)

/// The plugin's settings. `Default` is [`KNOWLEDGE_DEFAULT_SETTINGS`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeSettings {
    /// Which Claude accounts the indexing sessions use, chosen like a workflow Agent block's chain entry (strategy, allow-list or fixed order, the
    /// System login, usage caps, unknown usage), with the same failover and shared cooldowns. A record with no policy (written before policies
    /// existed) answers the policy its legacy `account_id` meant ([`knowledge_legacy_account_policy`]).
    pub account_policy: AccountPolicy,
    /// Legacy, for older clients: the account a fixed policy tries first, else null (automatic): [`knowledge_legacy_account_id`] of
    /// `account_policy`.
    pub account_id: Option<String>,
    /// Model for worker sessions; null = the default (a Sonnet-class model).
    pub model: Option<String>,
    /// Worker sessions at once, a whole number from KNOWLEDGE_CONCURRENCY_MIN (no upper bound).
    pub concurrency: i64,
    /// Re-link entries with neighbour context (outdated ones and link gaps): each re-link extracts the entry again. Off: only an entry a run
    /// failed to extract is retried; concept merge checks still align names across entries between runs.
    pub relink: bool,
}

impl Default for KnowledgeSettings {
    fn default() -> Self {
        KnowledgeSettings {
            account_policy: KNOWLEDGE_DEFAULT_ACCOUNT_POLICY.clone(),
            account_id: None,
            model: None,
            concurrency: KNOWLEDGE_CONCURRENCY_DEFAULT,
            relink: true,
        }
    }
}

/// `SYSTEM_ACCOUNT_ID`, restated.
const SYSTEM_ACCOUNT: &str = "system";

/// Automatic on a host with Claude accounts: the least used of them (the policy schema's defaults).
pub static KNOWLEDGE_DEFAULT_ACCOUNT_POLICY: LazyLock<AccountPolicy> = LazyLock::new(AccountPolicy::default);

pub static KNOWLEDGE_DEFAULT_SETTINGS: LazyLock<KnowledgeSettings> = LazyLock::new(KnowledgeSettings::default);

/// A partial update. `account_policy` is validated with the workflow policy schema, and no account it lists may be another agent's (an id no
/// account has is kept and skipped at run time, as in a workflow; `SYSTEM_ACCOUNT_ID` is the System login). `account_id` is the legacy field an
/// older client sends: ignored when `account_policy` is sent too, else it replaces the stored policy with the one it means (null, or a Claude
/// account id).
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UpdateKnowledgeSettingsRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_policy: Option<AccountPolicy>,
    /// Deprecated: send `account_policy`.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub account_id: Option<Option<String>>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub model: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub concurrency: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relink: Option<bool>,
}

/// The policy a legacy `account_id` means, over the host's Claude account ids in their order, exactly as the plugin chose before policies
/// existed: `None` (automatic) is the least used Claude account, with the System login only while there is no Claude account; an id is a fixed
/// order with that account first and every other Claude account after it.
pub fn knowledge_legacy_account_policy<S: AsRef<str>>(account_id: Option<&str>, claude_account_ids: &[S]) -> AccountPolicy {
    let base = KNOWLEDGE_DEFAULT_ACCOUNT_POLICY.clone();
    let Some(account_id) = account_id else { return AccountPolicy { include_system: claude_account_ids.is_empty(), ..base } };
    let others = claude_account_ids.iter().map(AsRef::as_ref).filter(|id| *id != account_id);
    AccountPolicy {
        strategy: AccountPolicyStrategy::Fixed,
        accounts: Some(std::iter::once(account_id).chain(others).map(str::to_owned).collect()),
        include_system: account_id == SYSTEM_ACCOUNT,
        ..base
    }
}

/// The legacy `account_id` written beside a policy, so a build that predates policies still runs sensibly: a fixed order's first account (that
/// build tries it first, then every other Claude account), else `None` (automatic: the least used Claude account). A reader also compares it with
/// the stored `account_id` to tell that an older build changed the account after the policy was saved.
pub fn knowledge_legacy_account_id(policy: &AccountPolicy) -> Option<&str> {
    if policy.strategy != AccountPolicyStrategy::Fixed {
        return None;
    }
    policy.accounts.as_ref()?.first().map(String::as_str)
}

// Worker protocol (only sessions owned by the plugin)

/// `owner` of a worker agent-chat session the plugin started. Its JSON has `kind: "knowledge-indexer"`, which reading ignores.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename = "knowledge-indexer", rename_all = "camelCase")]
pub struct KnowledgeSessionOwner {
    pub run_id: String,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeWorkerTask {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub task_id: String,
    /// myKG step, e.g. "pass1", "pass2", "normalize_names".
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub step: String,
    /// The task's instructions (myKG's system prompt). Null when identical to the instructions of `same_instructions_as`, which this session
    /// already received.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub instructions: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub same_instructions_as: Option<String>,
    /// The task's input (myKG's user prompt).
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub input: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub max_tokens: i64,
    /// Tasks still waiting after this one (a hint; more may arrive).
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub remaining: i64,
}

rt::string_enum! {
    /// [`KnowledgeWorkerNextResponse::Done`]'s `reason`.
    pub enum KnowledgeWorkerDoneReason { RunFinished = "run-finished", SessionBudget = "session-budget", RunCancelled = "run-cancelled" }
}
default_is!(KnowledgeWorkerDoneReason::RunFinished);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum KnowledgeWorkerNextResponse {
    Task { task: KnowledgeWorkerTask },
    /// No task now and the run is finishing, or this session reached its budget: end the turn.
    Done {
        #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
        reason: KnowledgeWorkerDoneReason,
    },
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeWorkerNextRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// The task this session holds, read again without waiting, leasing or counting anything (a later part of a task shown in parts); a task it
    /// does not hold is refused with `KNOWLEDGE_INVALID`. Absent: the session's next task (its held one first), long-polling.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
}

/// The most a worker tool result (`knowledge_worker_next_task`, `knowledge_worker_submit`) may serialize to ([`knowledge_worker_text_size`]).
/// Claude Code (CLI 2.1.307) returns a tool result above about 49.5 KB of serialized text not inline but as a file path and a 2 KB preview, and a
/// worker chat has no tool to read that file: it never sees the task. A larger task is shown in parts under this size, with room left for the
/// JSON envelope around the text.
pub const KNOWLEDGE_WORKER_RESULT_MAX: usize = 40_000;
/// What a part's frame (task header, part line, the instruction after it) may take of [`KNOWLEDGE_WORKER_RESULT_MAX`].
pub const KNOWLEDGE_WORKER_FRAME_MAX: usize = 2_000;
/// The most a task's instructions and input (one part of them) may take in one worker tool result.
pub const KNOWLEDGE_WORKER_PART_MAX: usize = KNOWLEDGE_WORKER_RESULT_MAX - KNOWLEDGE_WORKER_FRAME_MAX;

/// The size `text` adds to a serialized tool result: its UTF-8 bytes once JSON-escaped (the enclosing quotes not counted, so sizes add up). `"`,
/// `\` and the short-escape controls take 2, other controls 6 (`\uXXXX`).
pub fn knowledge_worker_text_size(text: &str) -> usize {
    let size = |c: char| match c {
        '"' | '\\' | '\u{8}' | '\t' | '\n' | '\u{c}' | '\r' => 2,
        '\0'..='\u{1f}' => 6,
        c => c.len_utf8(),
    };
    text.chars().map(size).sum()
}

/// The size of the UTF-16 unit at `i` of a text's `units` (`rt::str16::units`: walk a text once, not from its start per index): an astral
/// character takes 4 on its high half and 0 on its low half, a lone surrogate 6. 0 past the end.
pub fn knowledge_worker_char_size(units: &[u16], i: usize) -> usize {
    let Some(&code) = units.get(i) else { return 0 };
    match code {
        0x22 | 0x5c | 0x08 | 0x09 | 0x0a | 0x0c | 0x0d => 2,
        0..0x20 => 6,
        0x20..0x80 => 1,
        0x80..0x800 => 2,
        0xd800..=0xdbff => match units.get(i + 1) {
            Some(0xdc00..=0xdfff) => 4,
            _ => 6,
        },
        0xdc00..=0xdfff => match i.checked_sub(1).and_then(|before| units.get(before)) {
            Some(0xd800..=0xdbff) => 0,
            _ => 6,
        },
        _ => 3,
    }
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KnowledgeWorkerSubmitRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub task_id: String,
    /// The raw answer: the JSON text myKG expects.
    pub answer: String,
}

/// Told apart by `accepted`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "KnowledgeWorkerSubmitWire", into = "KnowledgeWorkerSubmitWire")]
pub enum KnowledgeWorkerSubmitResponse {
    /// `accepted: true`.
    Accepted { next: KnowledgeWorkerNextResponse },
    /// `accepted: false`.
    Refused { error: String },
}

#[derive(Serialize, Deserialize)]
struct KnowledgeWorkerSubmitWire {
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    accepted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    next: Option<KnowledgeWorkerNextResponse>,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}
impl From<KnowledgeWorkerSubmitResponse> for KnowledgeWorkerSubmitWire {
    fn from(response: KnowledgeWorkerSubmitResponse) -> Self {
        match response {
            KnowledgeWorkerSubmitResponse::Accepted { next } => KnowledgeWorkerSubmitWire { accepted: true, next: Some(next), error: None },
            KnowledgeWorkerSubmitResponse::Refused { error } => KnowledgeWorkerSubmitWire { accepted: false, next: None, error: Some(error) },
        }
    }
}
impl TryFrom<KnowledgeWorkerSubmitWire> for KnowledgeWorkerSubmitResponse {
    type Error = &'static str;
    fn try_from(wire: KnowledgeWorkerSubmitWire) -> Result<Self, Self::Error> {
        match wire {
            KnowledgeWorkerSubmitWire { accepted: true, next: Some(next), .. } => Ok(Self::Accepted { next }),
            KnowledgeWorkerSubmitWire { accepted: true, .. } => Err("missing field `next`"),
            KnowledgeWorkerSubmitWire { error, .. } => Ok(Self::Refused { error: error.unwrap_or_default() }),
        }
    }
}

// Citations

/// Link scheme of an entry citation: `[Title · @handle](orquester-knowledge:entry/<id>)`.
pub const KNOWLEDGE_CITATION_SCHEME: &str = "orquester-knowledge:";

/// In UTF-16 units.
const CITATION_LABEL_MAX: usize = 80;

/// TS `Pick<KnowledgeEntryMeta, "id" | "title" | "author" | "handle">`. A `&KnowledgeEntryMeta` converts into it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct KnowledgeCitationEntry<'a> {
    pub id: &'a str,
    pub title: &'a str,
    pub author: Option<&'a str>,
    pub handle: Option<&'a str>,
}
impl<'a> From<&'a KnowledgeEntryMeta> for KnowledgeCitationEntry<'a> {
    fn from(meta: &'a KnowledgeEntryMeta) -> Self {
        KnowledgeCitationEntry { id: &meta.id, title: &meta.title, author: meta.author.as_deref(), handle: meta.handle.as_deref() }
    }
}

/// The Markdown citation agents paste verbatim. Readable as plain text.
pub fn knowledge_citation<'a>(entry: impl Into<KnowledgeCitationEntry<'a>>) -> String {
    let entry: KnowledgeCitationEntry<'a> = entry.into();
    let who = match rt::json::non_empty(entry.handle) {
        Some(handle) => Some(format!("@{handle}")),
        None => rt::json::non_empty(entry.author).map(str::to_owned),
    };
    let title = rt::re!(r"\s+", "g").replace(entry.title, " ");
    let title = str16::trim(&title);
    let mut label = if title.is_empty() { entry.id } else { title }.to_owned();
    if str16::len(&label) > CITATION_LABEL_MAX {
        label = format!("{}…", str16::slice(&label, 0, CITATION_LABEL_MAX as i64 - 1));
    }
    if let Some(who) = who {
        label = format!("{label} · {who}");
    }
    let label = rt::re!(r"[[\]\\]", "g").replace_with(&label, |found| format!("\\{}", found.text()));
    format!("[{label}]({KNOWLEDGE_CITATION_SCHEME}entry/{})", entry.id)
}

/// The entry id of a citation href, or `None` if it is not one. TS answers `{ kind: "entry", id }`; only entries can be cited.
pub fn parse_knowledge_citation_href(href: &str) -> Option<String> {
    let path = href.strip_prefix(KNOWLEDGE_CITATION_SCHEME)?;
    Some(rt::re!(r"^entry\/(ke_[a-z0-9]{12})$").exec(path)?.str(1).to_owned())
}

// Routes and events

/// A knowledge route for one graph: every data route, the status and the rebuild routes take `?graph=<id or name>`. Left out (`None` or ""), the
/// daemon answers from the graph of the entry the path names, else from the caller's default graph (the user's: the first graph; a chat's: the
/// one it searches).
pub fn with_knowledge_graph(path: &str, graph_id: Option<&str>) -> String {
    let Some(graph_id) = rt::json::non_empty(graph_id) else { return path.to_owned() };
    format!("{path}{}graph={}", if path.contains('?') { "&" } else { "?" }, rt::uri::encode_uri_component(graph_id))
}

/// TS `knowledgeRoutes`: ids are percent-encoded.
pub mod knowledge_routes {
    use rt::uri::encode_uri_component as enc;

    pub const GRAPHS: &str = "/api/knowledge/graphs";
    pub fn graph_item(id: &str) -> String {
        format!("/api/knowledge/graphs/{}", enc(id))
    }
    /// GET: the graph as one graph file (`application/zip`, an attachment). The user's only.
    pub fn graph_export(id: &str) -> String {
        format!("/api/knowledge/graphs/{}/export", enc(id))
    }
    /// POST: a NEW graph from a graph file (the raw body). Static, so it never reaches `graphs/:id`. The user's only.
    pub const GRAPH_IMPORT: &str = "/api/knowledge/graphs/import";
    /// POST `ApplyKnowledgeGraphUpdateRequest`: apply a preview to its copy. The user's only.
    pub fn graph_update(id: &str) -> String {
        format!("/api/knowledge/graphs/{}/update", enc(id))
    }
    /// DELETE: drop a preview (and its upload) without updating. The user's only.
    pub fn graph_update_preview(id: &str, preview_id: &str) -> String {
        format!("/api/knowledge/graphs/{}/update/{}", enc(id), enc(preview_id))
    }
    pub const STATUS: &str = "/api/knowledge/status";
    pub const SETTINGS: &str = "/api/knowledge/settings";
    pub const COLLECTIONS: &str = "/api/knowledge/collections";
    pub fn collection(id: &str) -> String {
        format!("/api/knowledge/collections/{}", enc(id))
    }
    pub const ENTRIES: &str = "/api/knowledge/entries";
    pub fn entry(id: &str) -> String {
        format!("/api/knowledge/entries/{}", enc(id))
    }
    /// POST; static, so it never reaches `entries/:id` (entry ids are `ke_…`).
    pub const ENTRIES_MERGE: &str = "/api/knowledge/entries/merge";
    pub fn item(id: &str) -> String {
        format!("/api/knowledge/items/{}", enc(id))
    }
    pub const GRAPH: &str = "/api/knowledge/graph";
    pub const SIMILARITY_GRAPH: &str = "/api/knowledge/similarity-graph";
    pub const INSIGHTS: &str = "/api/knowledge/insights";
    pub const CONCEPT_MERGES: &str = "/api/knowledge/concepts/merges";
    pub fn concept_merge(id: &str) -> String {
        format!("/api/knowledge/concepts/merges/{}", enc(id))
    }
    pub const SEARCH: &str = "/api/knowledge/search";
    pub const FACETS: &str = "/api/knowledge/facets";
    pub const SAVE: &str = "/api/knowledge/save";
    pub const REBUILD: &str = "/api/knowledge/rebuild";
    pub const REBUILD_ESTIMATE: &str = "/api/knowledge/rebuild/estimate";
    pub const WORKER_NEXT: &str = "/api/knowledge/worker/next";
    pub const WORKER_SUBMIT: &str = "/api/knowledge/worker/submit";
}

/// The `/events` channel.
pub const KNOWLEDGE_CHANNEL: &str = "knowledge";
/// Payload: [`KnowledgeStatus`].
pub const KNOWLEDGE_STATUS_EVENT: &str = "knowledge.status";
/// Payload: [`KnowledgeChangedEvent`]; refetch what it names.
pub const KNOWLEDGE_CHANGED_EVENT: &str = "knowledge.changed";
/// The two events above are sent for the DEFAULT graph only, so a client from before graphs existed never takes another graph's status or changes
/// for its own. Every other graph's are sent as these (same payloads, `graph_id` set).
pub const KNOWLEDGE_GRAPH_STATUS_EVENT: &str = "knowledge.graph-status";
pub const KNOWLEDGE_GRAPH_CHANGED_EVENT: &str = "knowledge.graph-changed";
/// A graph was created, changed or deleted: refetch the list (`knowledge_routes::GRAPHS`). No payload.
pub const KNOWLEDGE_GRAPHS_EVENT: &str = "knowledge.graphs";

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default, remote = "Self")]
pub struct KnowledgeChangedEvent {
    /// The graph that changed. Absent from a daemon that predates graphs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub graph_id: Option<String>,
    /// Entries added, edited, relabelled or deleted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entry_ids: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collections: Option<bool>,
    /// The graph was reloaded after a run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub graph: Option<bool>,
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(KnowledgeChangedEvent);

rt::string_enum! {
    /// Error codes the knowledge routes answer with (`{ code, message }`).
    pub enum KnowledgeErrorCode {
        Disabled = "KNOWLEDGE_DISABLED",
        NotInstalled = "KNOWLEDGE_NOT_INSTALLED",
        NotFound = "KNOWLEDGE_NOT_FOUND",
        Invalid = "KNOWLEDGE_INVALID",
        CollectionExists = "KNOWLEDGE_COLLECTION_EXISTS",
        GraphExists = "KNOWLEDGE_GRAPH_EXISTS",
        UnknownCollection = "KNOWLEDGE_UNKNOWN_COLLECTION",
        /// Settings: the indexing policy lists another agent's account, or a legacy `account_id` is no Claude account.
        UnknownAccount = "KNOWLEDGE_UNKNOWN_ACCOUNT",
        TooLarge = "KNOWLEDGE_TOO_LARGE",
        NotAWorker = "KNOWLEDGE_NOT_A_WORKER",
        Busy = "KNOWLEDGE_BUSY",
        /// An unexpected failure (500).
        Error = "KNOWLEDGE_ERROR",
    }
}

/// A filter list as sent on the entries route's query string: comma-separated, or a JSON array when a value holds a comma (so "Smith, John" stays
/// one author). `None` for an empty list (TS's undefined list too).
pub fn encode_knowledge_filter_list<S: AsRef<str>>(values: &[S]) -> Option<String> {
    if values.is_empty() {
        return None;
    }
    let values: Vec<&str> = values.iter().map(AsRef::as_ref).collect();
    let as_json = values.iter().any(|value| value.contains(',') || str16::trim_start(value).starts_with('['));
    Some(if as_json { rt::json::stringify(&values) } else { values.join(",") })
}

extends! {
    KnowledgeGraphView.info: KnowledgeGraphInfo,
    KnowledgeGraphUpdateChangedDoc.doc: KnowledgeGraphUpdateDoc,
    KnowledgeCollectionView.collection: KnowledgeCollection,
    KnowledgeEntry.meta: KnowledgeEntryMeta,
    KnowledgeEntrySummary.meta: KnowledgeEntryMeta,
    KnowledgeConcept.concept_ref: KnowledgeConceptRef,
    KnowledgeGraphNode.concept_ref: KnowledgeConceptRef,
    KnowledgeHitConcept.concept_ref: KnowledgeConceptRef,
}

#[cfg(test)]
#[path = "knowledge_test.rs"]
mod knowledge_test;
