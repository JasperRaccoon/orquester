//! Port of apps/daemon/src/knowledge/ports.ts
//!
//! Knowledge Graph plugin: the seams between its daemon modules (spec docs/superpowers/specs/2026-10-23-knowledge-graph-plugin-design.md).
//!
//! - `install/`: the runtime (uv, the pinned myKG venv with its prompt overlay, the embedding model) and the plugin's settings.
//! - `store/`: entries, collections, the myKG input mirror.
//! - `search/`: embeddings, BM25, the in-memory graph, visibility-scoped queries.
//! - `linking/`: the coalesced run queue, the myKG child, the inbox, worker sessions.
//! - `visibility`: which collections a calling chat can see (its profile).
//! - `service.rs` composes them; `routes*.rs` serve them.
//!
//! Each module implements its port and receives the others through these traits only (`Rc<dyn …>`), so they can be built and tested apart.
//! Every `on_change` answers a [`Subscription`]: `off()` unsubscribes, dropping it does not.
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    KnowledgeEntry, KnowledgeEntryMeta, KnowledgeGraphTotals, KnowledgeLinkState, KnowledgeLinkingState, KnowledgeSettings, KnowledgeVisibility,
};
use rt::Result;
use rt::events::Subscription;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::rc::Rc;

pub use orq_config_3::config_pkg::KnowledgePairCheckVerdict;

// install/

/// An installed, smoke-tested runtime.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct KnowledgeRuntime {
    /// The pinned myKG version, e.g. "0.4.10".
    pub mykg_version: String,
    /// Absolute path of the `mykg` entry point inside the venv.
    pub mykg_bin: String,
    /// The venv's python (for the rare helper that needs it).
    pub python_bin: String,
    /// Directory holding the embedding model files (local, hash-checked).
    pub embedding_model_dir: String,
    /// e.g. "Xenova/all-MiniLM-L6-v2".
    pub embedding_model_id: String,
    /// Embedding vector length.
    pub embedding_dimensions: i64,
    /// False while myKG runs but the model's files are not in place (a runtime installed with an older model, until the next update check
    /// fetches this one): no embeddings, search runs on text and the graph. `None`: ready.
    pub embedding_model_ready: Option<bool>,
    /// Put before a query when embedded (e5: "query: "); `None`: none.
    pub embedding_query_prefix: Option<String>,
    /// Put before a stored chunk when embedded (e5: "passage: "); `None`: none.
    pub embedding_passage_prefix: Option<String>,
    /// Tokens per input, special tokens included; `None`: 256.
    pub embedding_max_tokens: Option<i64>,
    /// The model's cosine cut-offs; `None`: all-MiniLM-L6-v2's.
    pub embedding_thresholds: Option<KnowledgeVectorThresholds>,
    /// tiktoken's cache dir (`TIKTOKEN_CACHE_DIR` of every myKG child), filled with the encodings myKG loads at install time, so a linking run
    /// never fetches one.
    pub tiktoken_cache_dir: String,
}

/// The active runtime.
pub trait KnowledgeRuntimePort {
    /// The active runtime, or `None` while not installed.
    fn current(&self) -> Option<KnowledgeRuntime>;
    fn on_change(&self, listener: Rc<dyn Fn(Option<&KnowledgeRuntime>)>) -> Subscription;
}

/// The plugin's switch and settings.
pub trait KnowledgeSettingsPort {
    /// Whether the plugin is enabled on this server.
    fn enabled(&self) -> bool;
    fn get(&self) -> KnowledgeSettings;
    fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription;
}

// store/

rt::string_enum! {
    /// [`KnowledgeEntryChange`]'s `kind`.
    pub enum KnowledgeEntryChangeKind {
        /// Entries created.
        Added = "added",
        /// Fields that reach the myKG input file changed (body, title, kind, author, handle, posted_at): the entry needs re-linking.
        Edited = "edited",
        /// Entries removed.
        Deleted = "deleted",
        /// Only collections changed: never re-linked.
        Relabelled = "relabelled",
    }
}

/// Entries that changed in the store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KnowledgeEntryChange {
    pub kind: KnowledgeEntryChangeKind,
    pub entry_ids: Vec<String>,
}

/// TS `Pick<KnowledgeStorePort, "listMeta" | "mykgInputDir">`: the entries and the files myKG reads of them. An `Rc<dyn KnowledgeStorePort>`
/// coerces to an `Rc` of it.
pub trait KnowledgeEntryMirror {
    /// Every entry's metadata (no bodies), from memory, in stored order. The same `Rc` until an entry changes.
    fn list_meta(&self) -> Rc<[Rc<KnowledgeEntryMeta>]>;
    /// The directory myKG reads; the store keeps one `<entryId>.md` per entry in sync.
    fn mykg_input_dir(&self) -> &str;
}

/// The entries.
#[async_trait(?Send)]
pub trait KnowledgeStorePort: KnowledgeEntryMirror {
    fn get_meta(&self, id: &str) -> Option<Rc<KnowledgeEntryMeta>>;
    async fn get_entry(&self, id: &str) -> Result<Option<KnowledgeEntry>>;
    async fn set_link_state(&self, ids: &[String], state: KnowledgeLinkState) -> Result<()>;
    /// The linking-context version an entry was last linked with (phase 2 spec, "Context version"; frontmatter `linkContext`); `None` when none
    /// is recorded (linked before neighbour context).
    fn link_context(&self, id: &str) -> Option<i64>;
    /// Records the linking-context version of linked entries (no change event: nothing to re-link).
    async fn set_link_context(&self, ids: &[String], version: i64) -> Result<()>;
    fn on_change(&self, listener: Rc<dyn Fn(&KnowledgeEntryChange)>) -> Subscription;
}

// search/

/// The concept graph, as linking drives it.
#[async_trait(?Send)]
pub trait KnowledgeGraphPort {
    /// Load myKG's `nodes.jsonl` / `edges.jsonl` from a session's output dir and swap them in atomically (in-flight queries keep the old graph).
    async fn load(&self, output_dir: &str) -> Result<KnowledgeGraphTotals>;
    fn counts(&self) -> KnowledgeGraphTotals;
    /// The whole graph's concept types → how many concepts each has (the rebuild estimate reads it).
    fn concept_types(&self) -> IndexMap<String, i64>;
}

/// Model-specific cosine cut-offs shared by embedders and vector indexes; e5 and MiniLM have different score distributions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct KnowledgeVectorThresholds {
    pub minimum: f64,
    pub good: f64,
    pub strong: f64,
    pub duplicate: f64,
}

/// A character range (UTF-16 units) in an entry body.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KnowledgeVectorSpan {
    pub start: usize,
    pub end: usize,
}

/// One chunk of [`KnowledgeVectorHit::chunk_scores`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct KnowledgeChunkScore {
    pub score: f64,
    pub span: KnowledgeVectorSpan,
}

/// One entry's best-matching chunk for a query vector.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct KnowledgeVectorHit {
    pub entry_id: String,
    /// Cosine similarity of the best chunk (vectors are L2-normalized).
    pub score: f64,
    /// Index of the best chunk.
    pub chunk: usize,
    /// How many chunks the entry has.
    pub chunks: usize,
    /// The best chunk's character range in the entry body.
    pub span: KnowledgeVectorSpan,
    /// Every chunk's cosine and character range, in body order (search picks the passage to show from them with the query's words); `None`: only
    /// the best chunk is known.
    pub chunk_scores: Option<Rc<[KnowledgeChunkScore]>>,
}

/// Vector storage and nearest-neighbour search over entry chunks (retrieval spec
/// docs/superpowers/specs/2026-10-27-knowledge-retrieval-phase0-1-design.md, "The vector index port"). The in-process implementation
/// (`search/vector_index.rs`) is the only one today. Every call is synchronous except embedding a query, so a caller can scope with a predicate
/// while ranking (spec goal: visibility inside search).
#[async_trait(?Send)]
pub trait KnowledgeVectorIndex {
    /// The model the current vectors come from; `None` while no embedder is usable.
    fn model_id(&self) -> Option<String>;
    /// That model's cut-offs; `None` while no embedder is usable.
    fn thresholds(&self) -> Option<KnowledgeVectorThresholds>;
    /// Embed search text as a query; `None` when embeddings are unavailable (callers fall back to text).
    async fn embed_query(&self, text: &str) -> Result<Option<Rc<[f32]>>>;
    /// Best chunk per entry, cosine ≥ `minimum` (default: the model's `minimum`), best first, at most `limit`; only entries `accept` passes are
    /// scored.
    fn search(&self, query: &[f32], accept: &dyn Fn(&str) -> bool, limit: usize, minimum: Option<f64>) -> Vec<KnowledgeVectorHit>;
    /// The L2-normalized mean of an entry's chunk vectors; `None` when it has none (yet).
    fn entry_vector(&self, entry_id: &str) -> Option<Rc<[f32]>>;
    /// Entries that have vectors from the current model. Read once per entry by callers that compare all of them: keep the list until it changes.
    fn embedded_ids(&self) -> Rc<[String]>;
    /// Bumped whenever any entry's vectors change: a cache key for derived views (similarity graph).
    fn generation(&self) -> i64;
}

// linking/

/// Linking, as the store and the routes see it.
pub trait KnowledgeLinkingPort {
    fn status(&self) -> KnowledgeLinkingState;
    /// A store change; schedules a coalesced run when it needs linking.
    fn entries_changed(&self, change: &KnowledgeEntryChange);
}

/// An LLM pair check of two entries (phase 2 spec, "Contradictions"): written by the linking side (`linking/pair_checks.rs`), read by insights
/// and similar entries. `a` < `b` (sorted ids).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgePairCheck {
    pub a: String,
    pub b: String,
    pub verdict: KnowledgePairCheckVerdict,
    /// One line from the checker: what they disagree on (or why not).
    pub note: Option<String>,
    pub checked_at: String,
}

/// The pair checks.
pub trait KnowledgePairChecksPort {
    /// The latest check of every pair still current (both entries unchanged since).
    fn all(&self) -> Vec<KnowledgePairCheck>;
    fn get(&self, a: &str, b: &str) -> Option<KnowledgePairCheck>;
    /// Called after checks are added or dropped.
    fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription;
}

/// One LLM task a [`KnowledgeRoundTaskSource`] asks for: written into the pair checks' inbox (`linking/pair_checks.rs` `write_round_task`) and
/// answered by the same worker chats, in the same idle rounds, as a pair check. `payload` (JSON) comes back with the answer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct KnowledgeRoundTask {
    /// Unique per item, e.g. `concept-check <a> <b>`; part of the task id.
    pub label: String,
    pub system: String,
    pub user: String,
    pub payload: Value,
}

/// Options of [`KnowledgeRoundTaskSource::tasks`].
#[derive(Clone, Default)]
pub struct KnowledgeRoundTaskOptions {
    /// Whether rounds gave up on this exact task (no acceptable answer in several rounds).
    pub skip: Option<Rc<dyn Fn(&KnowledgeRoundTask) -> bool>>,
}

/// LLM work beside the pair checks (concept merge checks, cluster names): linking writes a source's tasks in its idle rounds (never while a
/// linking run is active, paused with linking's pause reasons, its tokens counted with linking's) and hands each validated answer back. A source
/// asks for each item at most once per input: it leaves out of `tasks` what it has an answer for. Linking counts the rounds that handed an item
/// out and got no acceptable answer for it (by its exact input: the task's id); after a few it is given up on, and `skip` says so.
#[async_trait(?Send)]
pub trait KnowledgeRoundTaskSource {
    /// The inbox step of its tasks (unique among the sources).
    fn step(&self) -> &str;
    /// New tasks for one round, at most the source's own cap; none when there is nothing to ask. A task `skip` answers true for (rounds gave up
    /// on it) is left out and does not count against the cap: the source offers its next item instead.
    async fn tasks(&self, options: KnowledgeRoundTaskOptions) -> Result<Vec<KnowledgeRoundTask>>;
    /// `None` when `value` (the parsed answer) is acceptable for this task, else why not (the worker answers again).
    fn validate(&self, value: &Value, payload: &Value) -> Option<String>;
    /// A validated answer (JSON text) of a task with this payload.
    async fn record(&self, payload: &Value, answer: &str) -> Result<()>;
    /// The source has new work: linking considers a round once it is idle. `None`: the source never says so (TS leaves the method out).
    fn on_work(&self, _listener: Rc<dyn Fn()>) -> Option<Subscription> {
        None
    }
}

// visibility

/// Which collections a chat sees.
#[async_trait(?Send)]
pub trait KnowledgeVisibilityPort {
    /// What the calling chat can see: `All` with no session (the user in the UI) or a session without a profile; else its profile's
    /// `knowledgeCollections`.
    async fn for_session(&self, session_id: Option<&str>) -> Result<KnowledgeVisibility>;
}
