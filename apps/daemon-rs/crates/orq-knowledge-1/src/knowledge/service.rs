//! Port of apps/daemon/src/knowledge/service.ts
//!
//! The Knowledge Graph plugin's daemon service: it composes the
//! modules behind `ports.rs` and owns their lifetimes.
//!
//! - **Always** (cheap): the settings over the plugin record, the runtime tracker, chat visibility, the session-tools manifest read, the status, and the Agent
//!   Profile cache the collection views read.
//! - **From the first time the plugin is on** (the "opening", kept until the daemon stops): the store, the in-memory graph, search (BM25, the embedder, the
//!   vector cache) and linking (`linking/service.rs`, built by the `linking` factory with the opening's store and graph; its store changes are forwarded to it).
//!   With the plugin off since boot nothing of it is read. When the plugin is switched off later the data routes answer 409 `KNOWLEDGE_DISABLED`, linking pauses
//!   itself (a run in flight is cancelled), and the embedder is released: nothing indexes, embeds or links; the entries stay in memory for the next switch-on.
//! - **Failures never crash the daemon**: a store that cannot be opened leaves the data routes answering 500 `KNOWLEDGE_ERROR` (retried on the next request) and
//!   the status naming the error; a linking module that cannot be built or started leaves linking paused with the error.
//!
//! Routes ([`KnowledgeService::register_routes`]): settings, the data routes, and linking's status, rebuild and worker routes (`routes_linking.rs`; the worker is
//! only ever the stamped agent principal).
//!
//! Updating a copy from a graph file: an import whose file's graph is a copy here is unpacked and compared with it, and the
//! preview is held (one per copy, for `KNOWLEDGE_GRAPH_UPDATE_PREVIEW_TTL_MS`, dropped at stop) until it is applied or cancelled.
//! Applying refuses a preview whose copy changed since: the preview records the copy's store and a fingerprint of its entries'
//! metadata without their link state and of its collections; any save, edit, delete or collection change moves the fingerprint,
//! and another update (or any reopening) replaces the store. Linking marking entries linked or failed moves neither.
use super::graphs::{KNOWLEDGE_ROOT_GRAPH_NAME, KnowledgeGraphEntry, KnowledgeGraphRegistry, KnowledgeGraphRegistryOptions, KnowledgeGraphReplacePatch};
use super::routes_data::{
    KnowledgeDataRoutesDeps, KnowledgeGraphRequest, KnowledgeProfilesByCollection, KnowledgeRequestContext, register_knowledge_data_routes,
};
use super::routes_linking::{
    KnowledgeLinkingRoutePort, KnowledgeLinkingRouteService, KnowledgeLinkingRoutesDeps, KnowledgeStatusCounts, build_knowledge_status,
    register_knowledge_linking_routes,
};
use super::settings::{KnowledgeSettingsAccounts, KnowledgeSettingsPlugins, KnowledgeSettingsService, KnowledgeSettingsServiceOptions};
use super::settings_routes::{KnowledgeSettingsRoutesDeps, register_knowledge_settings_routes};
use super::visibility::{
    KnowledgeChatAccess, KnowledgeForSession, KnowledgeForSessionDeps, KnowledgeGraphAccess, KnowledgeManifestCollection, KnowledgeManifestGraph,
    KnowledgeSessionRecord, KnowledgeSessionVisibility, KnowledgeVisibilityDeps, create_knowledge_for_session, knowledge_graph_access,
};
use async_trait::async_trait;
use fastify::Fastify;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    ApplyKnowledgeGraphUpdateRequest, ApplyKnowledgeGraphUpdateResponse, CreateKnowledgeGraphRequest, ImportKnowledgeGraphResponse, KNOWLEDGE_CHANGED_EVENT,
    KNOWLEDGE_CHANNEL, KNOWLEDGE_GRAPH_CHANGED_EVENT, KNOWLEDGE_GRAPH_STATUS_EVENT, KNOWLEDGE_GRAPH_UPDATE_PREVIEW_TTL_MS, KNOWLEDGE_GRAPHS_EVENT,
    KNOWLEDGE_GRAPHS_MAX, KNOWLEDGE_STATUS_EVENT, KnowledgeChangedEvent, KnowledgeCollection, KnowledgeConceptRef, KnowledgeErrorCode, KnowledgeGraphImported,
    KnowledgeGraphPrompts, KnowledgeGraphUpdateApplied, KnowledgeGraphUpdateOffer, KnowledgeGraphUpdatePreview, KnowledgeGraphView, KnowledgeGraphsResponse,
    KnowledgeLastError, KnowledgeLinkState, KnowledgeLinkingState, KnowledgePauseReason, KnowledgeRebuildEstimate, KnowledgeStatus, KnowledgeVisibility,
    KnowledgeWorkerDoneReason, KnowledgeWorkerNextResponse, KnowledgeWorkerSubmitResponse, MAX_UPLOAD_BYTES, SessionOwner, UpdateKnowledgeGraphRequest,
    knowledge_graph_file_name,
};
use orq_config_3::config_pkg::{
    KNOWLEDGE_ROOT_GRAPH_ID, knowledge_cluster_labels_path, knowledge_collections_path, knowledge_concept_families_path, knowledge_concept_merges_path,
    knowledge_concept_summaries_path, knowledge_entries_dir, knowledge_graph_baseline_path, knowledge_graph_dir, knowledge_graph_record_path,
    knowledge_graph_transfer_path, knowledge_index_dir, knowledge_state_path, parse_knowledge_collections_config, read_knowledge_linking_state,
};
use orq_knowledge_linking_1::knowledge::install::runtime::{KnowledgeRuntimePlugins, KnowledgeRuntimeTracker, KnowledgeRuntimeTrackerOptions};
use orq_knowledge_linking_1::knowledge::linking::context::KnowledgeLinkGraphView;
use orq_knowledge_linking_1::knowledge::linking::inbox::InboxSystemPromptFor;
use orq_knowledge_linking_1::knowledge::ports::{
    KnowledgeEntryChange, KnowledgeEntryMirror, KnowledgeLinkingPort, KnowledgePairCheck, KnowledgePairChecksPort, KnowledgeRoundTaskSource, KnowledgeRuntime,
    KnowledgeRuntimePort, KnowledgeSettingsPort, KnowledgeStorePort, KnowledgeVectorIndex,
};
use orq_knowledge_linking_1::knowledge::routes_graphs::{
    KnowledgeGraphExportFile, KnowledgeGraphImportResult, KnowledgeGraphRoutesDeps, register_knowledge_graph_routes,
};
use orq_knowledge_linking_1::knowledge::store::errors::{KnowledgeError, KnowledgeLogger};
use orq_knowledge_linking_2::knowledge::linking::prompts::graph_system_prompt;
use orq_knowledge_linking_2::knowledge::linking::service::{
    KnowledgeLinkingEvents, KnowledgeLinkingService, KnowledgeLinkingSharedTurn, KnowledgeLinkingSnapshot,
};
use orq_knowledge_linking_2::knowledge::linking::turn::KnowledgeLinkingTurn;
use orq_knowledge_search_1::knowledge::search::concept_attribution::{ConceptAttribution, ConceptAttributionInput, concept_attributions};
use orq_knowledge_search_1::knowledge::search::concept_families::{KnowledgeConceptFamilies, KnowledgeConceptFamiliesOptions};
use orq_knowledge_search_1::knowledge::search::concept_merge_checks::{ConceptEntryText, ConceptMergeCheckSource, ConceptMergeCheckSourceOptions};
use orq_knowledge_search_1::knowledge::search::concept_merges::{KnowledgeConceptMerges, KnowledgeConceptMergesOptions, concept_thresholds_for};
use orq_knowledge_search_1::knowledge::search::concept_vectors::ConceptVectors;
use orq_knowledge_search_1::knowledge::search::contradictions::{FindContradictionsOptions, find_contradictions};
use orq_knowledge_search_1::knowledge::search::graph::{KnowledgeGraph, KnowledgeGraphOptions};
use orq_knowledge_search_1::knowledge::search::visibility::{KnowledgeScope, knowledge_scope};
use orq_knowledge_search_2::knowledge::search::cluster_labels::{
    ClusterDescription, ClusterDescriptionConcept, KnowledgeClusterLabels, KnowledgeClusterLabelsOptions,
};
use orq_knowledge_search_2::knowledge::search::similarity::{KnowledgeSimilarityGraphOptions, KnowledgeSimilarityStore};
use orq_knowledge_search_3::knowledge::search::concept_family_summaries::{KnowledgeConceptFamilySummaries, KnowledgeConceptFamilySummariesOptions};
use orq_knowledge_search_3::knowledge::search::concept_summaries::{KnowledgeConceptSummaries, KnowledgeConceptSummariesOptions};
use orq_knowledge_search_3::knowledge::search::search::{KnowledgeLinkingConnection, KnowledgeSearch, KnowledgeSearchOptions, KnowledgeSearchStore};
use orq_knowledge_transfer_1::knowledge::search::embedder::{KnowledgeEmbedderSource, runtime_embedder_source};
use orq_knowledge_linking_1::knowledge::store::fs::read_text_or_null;
use orq_knowledge_transfer_1::knowledge::store::store::{KnowledgeStore, KnowledgeStoreOptions};
use orq_knowledge_transfer_1::knowledge::transfer::baseline::{BaselineOfOptions, baseline_of, entry_file_names, read_graph_baseline, write_graph_baseline};
use orq_knowledge_transfer_1::knowledge::transfer::graph_file::{
    GraphFileCollectionName, UnpackGraphFileOptions, UnpackedGraphFile, WriteGraphFileGraph, WriteGraphFileOptions, peek_graph_file, unpack_graph_file,
    write_graph_file,
};
use orq_knowledge_transfer_1::knowledge::transfer::update_build::{BuildUpdatedGraphOptions, build_updated_graph};
use orq_knowledge_transfer_1::knowledge::transfer::update_plan::HeldKnowledgeGraphUpdate;
use orq_knowledge_transfer_1::knowledge::transfer::update_preview::{
    ComputeUpdatePreviewOptions, ComputedUpdatePreview, collection_id_for_copy, compute_update_preview,
};
use orq_session_profiles_1::session_profiles::knowledge::{ProfileKnowledgeSelection, profile_knowledge_selection, profiles_for_collection};
use orq_session_profiles_1::session_profiles::store::SessionProfileReader;
use rt::abort::AbortSignal;
use rt::console::console;
use rt::date::{self, Date};
use rt::events::Subscription;
use rt::fs::{MkdirOptions, RmOptions, exists, mkdir, readdir, rm};
use rt::path::{dirname, join};
use rt::time::{Timer, now_ms, set_timeout};
use rt::{Error, LocalBoxFuture, Promise, Result, crypto, intl, json, re, sort, str16};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::rc::{Rc, Weak};

/// The `/events` broadcaster (`Broadcaster` satisfies it).
pub use orq_root_3::broadcaster::EventPublisher as KnowledgePublisher;

/// How long the Agent Profile read behind the collection views is reused (profile events clear it at once).
pub const KNOWLEDGE_PROFILES_CACHE_MS: i64 = 60_000;

/// What [`KnowledgeLinking::without_runs`] runs; it keeps its own result (TS's `T`).
pub type KnowledgeWithoutRunsTask = Box<dyn FnOnce() -> LocalBoxFuture<'static, Result<()>>>;

/// What the service runs of the linking module ([`KnowledgeLinkingService`] is it). `pair_checks` and `gap_queued` are phase 2's seams for insights.
/// `status` and `entries_changed` are its [`KnowledgeLinkingPort`].
#[async_trait(?Send)]
pub trait KnowledgeLinking: KnowledgeLinkingRouteService + KnowledgeLinkingPort {
    async fn start(&self) -> Result<()>;
    async fn stop(&self) -> Result<()>;
    /// `status` is emitted when the linking status, last run, workers or tokens moved.
    fn events(&self) -> &KnowledgeLinkingEvents;
    fn gap_queued(&self) -> IndexSet<String>;
    fn pair_checks(&self) -> Rc<dyn KnowledgePairChecksPort>;
    /// Runs a task while no linking run starts on the graph, refusing while one is recorded (an export). By default (TS: absent) nothing links: it just runs.
    async fn without_runs(&self, task: KnowledgeWithoutRunsTask) -> Result<()> {
        task().await
    }
    /// The graph is being deleted: cancel the run or round in flight and end their chats, then stop. By default (TS: absent) [`stop`](Self::stop).
    async fn discard(&self) -> Result<()> {
        self.stop().await
    }
}
#[async_trait(?Send)]
impl KnowledgeLinking for KnowledgeLinkingService {
    async fn start(&self) -> Result<()> {
        KnowledgeLinkingService::start(self).await
    }
    async fn stop(&self) -> Result<()> {
        KnowledgeLinkingService::stop(self).await;
        Ok(())
    }
    fn events(&self) -> &KnowledgeLinkingEvents {
        &self.events
    }
    fn gap_queued(&self) -> IndexSet<String> {
        KnowledgeLinkingService::gap_queued(self)
    }
    fn pair_checks(&self) -> Rc<dyn KnowledgePairChecksPort> {
        self.pair_checks.clone()
    }
    async fn without_runs(&self, task: KnowledgeWithoutRunsTask) -> Result<()> {
        KnowledgeLinkingService::without_runs(self, task).await
    }
    async fn discard(&self) -> Result<()> {
        KnowledgeLinkingService::discard(self).await;
        Ok(())
    }
}

/// What a [`KnowledgeLinkingFactory`] is given: one graph's store, concept graph and seams (`KnowledgeLinkingOptions`).
#[derive(Clone)]
pub struct KnowledgeLinkingFactoryPorts {
    pub graph_id: String,
    /// The graph's own directory (`KnowledgeLinkingOptions::graph_dir`).
    pub graph_dir: String,
    /// The turn the graphs' linking modules share (`KnowledgeLinkingOptions::turn`).
    pub turn: KnowledgeLinkingSharedTurn,
    /// The prompt worker chats are shown for this graph's myKG tasks (`KnowledgeLinkingOptions::system_prompt_for`); `None`: myKG's own.
    pub system_prompt_for: Option<InboxSystemPromptFor>,
    pub store: Rc<KnowledgeStore>,
    pub graph: Rc<KnowledgeGraph>,
    pub runtime: Rc<dyn KnowledgeRuntimePort>,
    pub settings: Rc<dyn KnowledgeSettingsPort>,
    /// Search and the concept graph as phase 2 linking reads them ([`link_graph_view`]).
    pub graph_view: Rc<dyn KnowledgeLinkGraphView>,
    /// LLM work for linking's idle rounds: concept merge checks, cluster names and concept summaries (`KnowledgeLinkingOptions::round_tasks`).
    pub round_tasks: Vec<Rc<dyn KnowledgeRoundTaskSource>>,
}

/// Builds one graph's linking module, with that graph's store and concept graph. An error leaves that graph's linking paused with it.
pub type KnowledgeLinkingFactory = Rc<dyn Fn(KnowledgeLinkingFactoryPorts) -> Result<Rc<dyn KnowledgeLinking>>>;

/// An embedder source over a runtime (the gated one: `None` while the plugin is off).
pub type KnowledgeEmbedderSourceFactory = Rc<dyn Fn(Rc<dyn KnowledgeRuntimePort>) -> Rc<dyn KnowledgeEmbedderSource>>;

/// What the daemon records about one session now.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct KnowledgeSessionInfo {
    /// Its Agent Profile; `None` = Global (what a chat whose profile was deleted becomes at its next start).
    pub profile_id: Option<String>,
    /// `SessionSummary::owner`: a workflow's, or the plugin's own indexer chats' `{kind: "knowledge-indexer", runId}`.
    pub owner: Option<SessionOwner>,
}

/// `KnowledgeSettingsPlugins & KnowledgeRuntimeTrackerOptions["plugins"]`: anything that is both (`PluginsService`, `FakeKnowledgePlugins`).
pub trait KnowledgeServicePlugins: KnowledgeSettingsPlugins + KnowledgeRuntimePlugins {}
impl<T: KnowledgeSettingsPlugins + KnowledgeRuntimePlugins> KnowledgeServicePlugins for T {}

/// Options of [`KnowledgeService::new`].
#[derive(Clone)]
pub struct KnowledgeServiceOptions {
    /// The appdir base; every path comes from the config helpers.
    pub appdir: String,
    /// `PluginsService`: the plugin record (switch, settings, runtime version) and its `"changed"` events.
    pub plugins: Rc<dyn KnowledgeServicePlugins>,
    /// `AgentAccountsService`: the indexing policy's accounts are checked to be Claude accounts.
    pub accounts: Rc<dyn KnowledgeSettingsAccounts>,
    /// The session's record now (its tab), or `None` for a session the daemon does not know (it sees nothing).
    pub session: Rc<dyn Fn(&str) -> Option<KnowledgeSessionInfo>>,
    /// The Agent Profiles' store: each chat's ticked collections, and the profiles per collection.
    pub profiles: Rc<dyn SessionProfileReader>,
    /// Subscribe to Agent Profile changes and deletions (by profile id); answers the unsubscribe.
    pub on_profile_change: Option<Rc<dyn Fn(Rc<dyn Fn(&str)>) -> Subscription>>,
    /// The `/events` broadcaster.
    pub publisher: Rc<dyn KnowledgePublisher>,
    /// The knowledge tools a chat is advertised may have changed (the plugin was switched, a collection was created, renamed or deleted, a profile's collections
    /// changed): push every open chat's manifest.
    pub tools_changed: Option<Rc<dyn Fn()>>,
    /// Linking. `None` (tests of the rest): linking stays paused ("not built") and ignores changes.
    pub linking: Option<KnowledgeLinkingFactory>,
    /// Overrides the runtime tracker (tests).
    pub runtime: Option<Rc<dyn KnowledgeRuntimePort>>,
    /// Overrides the ONNX embedder over the runtime (tests pass a fake).
    pub embedders: Option<KnowledgeEmbedderSourceFactory>,
    /// `console` when `None`.
    pub logger: Option<Rc<dyn KnowledgeLogger>>,
}
impl KnowledgeServiceOptions {
    /// The required options; the others absent.
    pub fn new(
        appdir: impl Into<String>,
        plugins: Rc<dyn KnowledgeServicePlugins>,
        accounts: Rc<dyn KnowledgeSettingsAccounts>,
        session: Rc<dyn Fn(&str) -> Option<KnowledgeSessionInfo>>,
        profiles: Rc<dyn SessionProfileReader>,
        publisher: Rc<dyn KnowledgePublisher>,
    ) -> Self {
        Self {
            appdir: appdir.into(),
            plugins,
            accounts,
            session,
            profiles,
            on_profile_change: None,
            publisher,
            tools_changed: None,
            linking: None,
            runtime: None,
            embedders: None,
            logger: None,
        }
    }
}

/// `Pick<KnowledgeSearch, "vectorIndex" | "vectorsIdle">`: what [`link_graph_view`] reads of search.
#[async_trait(?Send)]
pub trait KnowledgeLinkSearch {
    /// The vector index of the moment (a model change swaps it).
    fn vector_index(&self) -> Rc<dyn KnowledgeVectorIndex>;
    /// Resolves once the index has loaded its cache and finished embedding.
    async fn vectors_idle(&self);
}
#[async_trait(?Send)]
impl KnowledgeLinkSearch for KnowledgeSearch {
    fn vector_index(&self) -> Rc<dyn KnowledgeVectorIndex> {
        KnowledgeSearch::vector_index(self)
    }
    async fn vectors_idle(&self) {
        KnowledgeSearch::vectors_idle(self).await;
    }
}

/// What phase 2 linking reads of search and the concept graph (`linking/context.rs`): the vector index of the moment, an entry's concepts, and the concepts a
/// `contradicts` edge joins (unscoped: linking sees every entry). `concepts`: concept merges' `vectors`; `None`: no concept vector.
pub fn link_graph_view(
    store: Rc<dyn KnowledgeSearchStore>,
    graph: Rc<KnowledgeGraph>,
    search: Rc<dyn KnowledgeLinkSearch>,
    concepts: Option<Rc<ConceptVectors>>,
) -> Rc<dyn KnowledgeLinkGraphView> {
    Rc::new(LinkGraphView { store, graph, search, concepts })
}

struct LinkGraphView {
    store: Rc<dyn KnowledgeSearchStore>,
    graph: Rc<KnowledgeGraph>,
    search: Rc<dyn KnowledgeLinkSearch>,
    concepts: Option<Rc<ConceptVectors>>,
}
impl KnowledgeLinkGraphView for LinkGraphView {
    fn vectors(&self) -> Rc<dyn KnowledgeVectorIndex> {
        self.search.vector_index()
    }
    fn vectors_settled(&self) -> Option<LocalBoxFuture<'static, Result<()>>> {
        let search = self.search.clone();
        Some(Box::pin(async move {
            search.vectors_idle().await;
            Ok(())
        }))
    }
    fn graph_revision(&self) -> Option<i64> {
        Some(self.graph.content_revision())
    }
    /// Concept vectors of a calibrated model only (what their closeness means is known).
    fn concept_vector(&self, concept_id: &str) -> Option<Rc<[f32]>> {
        let set = self.concepts.as_ref()?.current()?;
        concept_thresholds_for(&set.model_id)?;
        set.vectors.get(concept_id).cloned()
    }
    fn concepts_of(&self, entry_id: &str) -> Rc<[KnowledgeConceptRef]> {
        self.graph.concepts_of_entry(entry_id, &everything(self.store.list_collections())).into()
    }
    fn same_question(&self, a: &KnowledgeConceptRef, b: &KnowledgeConceptRef) -> bool {
        self.graph.same_question(a, b)
    }
    /// The graph's adjacency, not a concept detail (which also ranks similar concepts): read per concept of every linked entry.
    fn contradicting(&self, concept_id: &str) -> Vec<String> {
        let scope = everything(self.store.list_collections());
        let own = self.graph.canonical_concept_id(concept_id);
        let mut out = IndexSet::new();
        for edge in self.graph.visible_edges_of_type("contradicts", &scope, Some(&IndexSet::from([own.clone()]))) {
            let other = if edge.from == own { &edge.to } else { &edge.from };
            if let Some(other) = self.graph.concept_ref(other, &scope) {
                out.insert(other.concept_ref.id);
            }
        }
        out.into_iter().collect()
    }
}

/// The scope that sees every entry of a graph with these collections.
fn everything(collections: Vec<KnowledgeCollection>) -> KnowledgeScope {
    knowledge_scope(&KnowledgeVisibility::All, collections.into_iter().map(|collection| collection.id), None)
}

/// Concept types that name a thing rather than a topic: a cluster name must not be one of them alone.
const ENTITY_CONCEPT_TYPES: &[&str] = &[
    "person",
    "organization",
    "company",
    "product",
    "tool",
    "app",
    "platform",
    "platformapi",
    "aiservice",
    "channel",
    "agentskill",
    "storefront",
];
/// Concept types left out of a cluster's shown concepts (who wrote it, not what it is about).
const AUTHOR_CONCEPT_TYPES: &[&str] = &["person", "organization", "company"];

/// A similarity cluster as its naming task shows it (`cluster_labels.rs`): member titles in the order given (most central first) with syntheses last (hub notes that
/// cite every topic), the concepts at least two members share (by count; authors left out), and the names the label must not be alone (authors, handles, entity
/// concepts). `None` when no member exists.
pub fn describe_cluster(
    store: &dyn KnowledgeSimilarityStore,
    graph: &KnowledgeGraph,
    member_ids: &[String],
    scope: &KnowledgeScope,
) -> Option<ClusterDescription> {
    let mut titles = Vec::new();
    let mut later = Vec::new();
    let mut forbidden = IndexSet::new();
    let mut counts: IndexMap<String, (ClusterDescriptionConcept, usize)> = IndexMap::new();
    for id in member_ids {
        let Some(meta) = store.get_meta(id) else { continue };
        if meta.kind == "synthesis" { &mut later } else { &mut titles }.push(meta.title.clone());
        forbidden.extend([&meta.author, &meta.handle].into_iter().flatten().filter(|name| !name.is_empty()).cloned());
        for concept in graph.concepts_of_entry(id, scope) {
            let concept_type = concept.r#type.to_lowercase();
            if ENTITY_CONCEPT_TYPES.contains(&concept_type.as_str()) {
                forbidden.insert(concept.name.clone());
            }
            if AUTHOR_CONCEPT_TYPES.contains(&concept_type.as_str()) {
                continue;
            }
            let shown = ClusterDescriptionConcept { name: concept.name, r#type: concept.r#type };
            counts.entry(concept.id).or_insert((shown, 0)).1 += 1;
        }
    }
    titles.append(&mut later);
    if titles.is_empty() {
        return None;
    }
    let mut concepts: Vec<_> = counts.into_values().filter(|(_, count)| *count >= 2).collect();
    sort::sort_by(&mut concepts, |a, b| b.1.cmp(&a.1).then_with(|| str16::compare(&a.0.name, &b.0.name)));
    Some(ClusterDescription { titles, concepts: concepts.into_iter().map(|(concept, _)| concept).collect(), forbidden: forbidden.into_iter().collect() })
}

const DISABLED_MESSAGE: &str = "The Knowledge Graph plugin is off. Turn it on in Settings → Plugins.";
const UPDATE_GONE_MESSAGE: &str = "This update is no longer available. Import the file again.";

fn refused(code: KnowledgeErrorCode, message: impl Into<String>) -> Error {
    KnowledgeError::new(code, message).into()
}

fn no_such_graph() -> Error {
    refused(KnowledgeErrorCode::NotFound, "No such graph.")
}

/// Whether `error` is the `KNOWLEDGE_BUSY` refusal.
fn is_busy(error: &Error) -> bool {
    error.downcast_ref::<KnowledgeError>().is_some_and(|error| error.code == KnowledgeErrorCode::Busy)
}

/// An entry id (`ke_…`) or a collection id (`kc_…`): ids that name their graph, being unique across graphs.
fn is_entry_or_collection_id(id: &str) -> bool {
    re!(r"^k[ec]_[a-z0-9]+$").test(id)
}

/// The first failure of a graph (or of reading them all): its message, and when.
fn failure(error: &Error) -> KnowledgeLastError {
    KnowledgeLastError { message: error.message().to_owned(), at: date::now_iso() }
}

/// What a preview must still find in its copy: every entry's metadata but its link state (a save or delete changes the set, an edit its fields, `updatedAt` and
/// hash) and every collection record. Read from memory, where a change lands once it is written.
fn copy_fingerprint(store: &KnowledgeStore) -> String {
    let mut hash = crypto::sha256();
    let mut metas = KnowledgeEntryMirror::list_meta(store).to_vec();
    sort::sort_by(&mut metas, |a, b| str16::compare(&a.id, &b.id));
    for meta in metas {
        let mut meta = (*meta).clone();
        meta.link_state = KnowledgeLinkState::Pending;
        hash.push(json::stringify(&meta));
        hash.push("\n");
    }
    hash.push(json::stringify(&store.list_collections()));
    hash.digest_hex()
}

/// The refusal of a graph file whose graph is already here (and the one a client that cannot show an update gets).
fn already_here(holder: &KnowledgeGraphEntry) -> Error {
    let message =
        format!("This graph is already on this server: its documents are in the graph \"{}\". A graph file is imported once.", holder.info.name);
    refused(KnowledgeErrorCode::GraphExists, message)
}

/// Refused when the copy holds documents or collection records this build cannot read: an update would replace the copy's directory, and what it cannot read it could
/// neither keep nor show.
async fn assert_copy_readable(appdir: &str, copy: &KnowledgeGraphEntry, readable: usize) -> Result<()> {
    let names = readdir(&knowledge_entries_dir(appdir, Some(&copy.dir))).await.unwrap_or_default();
    let entries = names.iter().filter(|name| re!(r"^ke_[a-z0-9]{12}\.md$").test(name)).count();
    let text = read_text_or_null(&knowledge_collections_path(appdir, Some(&copy.dir))).await.ok().flatten();
    let rejected = text.map_or(0, |text| {
        let parsed = json::parse(&text).and_then(|raw| parse_knowledge_collections_config(&raw));
        parsed.map_or(1, |file| file.rejected.len())
    });
    if entries > readable || rejected > 0 {
        let message = format!(
            "The graph \"{}\" holds documents or collections this Orquester cannot read (written by a newer one?), so it cannot be updated from a file. Update Orquester first.",
            copy.info.name
        );
        return Err(refused(KnowledgeErrorCode::Invalid, message));
    }
    Ok(())
}

/// The unpacked file of a held update still holds every entry the plan names (nothing dropped it meanwhile).
async fn assert_unpacked_whole(appdir: &str, held: &HeldKnowledgeGraphUpdate) -> Result<()> {
    let names: IndexSet<String> = readdir(&knowledge_entries_dir(appdir, Some(&held.dir))).await.unwrap_or_default().into_iter().collect();
    if held.plan.file_entry_ids.iter().all(|id| names.contains(&format!("{id}.md"))) {
        return Ok(());
    }
    Err(refused(KnowledgeErrorCode::NotFound, UPDATE_GONE_MESSAGE))
}

/// Whether a graph's state on disk records a linking run (one a linking module that is not running would resume).
/// Refused when the file cannot be read: it may record one.
async fn run_recorded(state_path: &str) -> Result<bool> {
    let text = read_text_or_null(state_path).await.map_err(|error| {
        let code = error.code().unwrap_or("unknown error");
        refused(KnowledgeErrorCode::Busy, format!("Whether this graph is being linked could not be read ({code}), so it was not updated. Try again."))
    })?;
    let Some(text) = text else { return Ok(false) };
    Ok(json::parse(&text).and_then(|raw| read_knowledge_linking_state(&raw)).is_ok_and(|read| read.state().current_run.is_some()))
}

/// Makes the directory a scratch file or directory goes in.
async fn make_parent_dir(path: &str) -> Result<()> {
    mkdir(&dirname(path), MkdirOptions::RECURSIVE.mode(0o700)).await.map(drop)
}

/// Runs `task` while no linking run starts on the graph, and answers what it answers; the hold's own refusal comes back in `Err(Err)`.
async fn hold_runs<T: 'static>(linking: &dyn KnowledgeLinking, task: impl Future<Output = Result<T>> + 'static) -> std::result::Result<Result<T>, Error> {
    let slot = Rc::new(Cell::new(None));
    let out = slot.clone();
    let task: KnowledgeWithoutRunsTask = Box::new(move || {
        Box::pin(async move {
            out.set(Some(task.await));
            Ok(())
        })
    });
    linking.without_runs(task).await?;
    slot.take().ok_or_else(|| Error::new("the task held against linking runs was cut short"))
}

/// Pair checks while no linking module checks pairs: none, and never a change.
struct NoPairChecks;
impl KnowledgePairChecksPort for NoPairChecks {
    fn all(&self) -> Vec<KnowledgePairCheck> {
        Vec::new()
    }
    fn get(&self, _a: &str, _b: &str) -> Option<KnowledgePairCheck> {
        None
    }
    fn on_change(&self, _listener: Rc<dyn Fn()>) -> Subscription {
        Subscription::new(|| {})
    }
}

/// Linking when none is built (tests) or building it failed: paused, with the reason; ignores changes.
struct NoLinking {
    settings: Rc<KnowledgeSettingsService>,
    message: String,
    events: KnowledgeLinkingEvents,
}
impl NoLinking {
    fn new(settings: &Rc<KnowledgeSettingsService>, message: impl Into<String>) -> Rc<Self> {
        Rc::new(Self { settings: settings.clone(), message: message.into(), events: KnowledgeLinkingEvents::default() })
    }
}
fn paused(reason: KnowledgePauseReason, message: impl Into<String>) -> KnowledgeLinkingState {
    KnowledgeLinkingState::Paused { reason, message: message.into(), resumes_at: None, pending_entries: 0 }
}
impl KnowledgeLinkingPort for NoLinking {
    fn status(&self) -> KnowledgeLinkingState {
        if !self.settings.enabled() {
            return paused(KnowledgePauseReason::PluginOff, "The Knowledge Graph plugin is off.");
        }
        paused(KnowledgePauseReason::Error, &self.message)
    }
    fn entries_changed(&self, _change: &KnowledgeEntryChange) {}
}
#[async_trait(?Send)]
impl KnowledgeLinkingRouteService for NoLinking {
    fn snapshot(&self) -> KnowledgeLinkingSnapshot {
        KnowledgeLinkingSnapshot { linking: self.status(), ..KnowledgeLinkingSnapshot::default() }
    }
    async fn rebuild(&self) -> Result<()> {
        // The runtime is there (the route checked): linking itself failed, an unexpected error.
        Err(refused(KnowledgeErrorCode::Error, &self.message))
    }
    async fn rebuild_estimate(&self) -> Result<KnowledgeRebuildEstimate> {
        Ok(KnowledgeRebuildEstimate::default())
    }
    fn is_active_worker(&self, _owner: Option<&SessionOwner>) -> bool {
        false
    }
    async fn worker_next(&self, _session_id: &str, _signal: Option<AbortSignal>, _task_id: Option<&str>) -> Result<KnowledgeWorkerNextResponse> {
        Ok(KnowledgeWorkerNextResponse::Done { reason: KnowledgeWorkerDoneReason::RunCancelled })
    }
    async fn worker_submit(
        &self,
        _session_id: &str,
        _task_id: &str,
        _answer: &str,
        _signal: Option<AbortSignal>,
    ) -> Result<KnowledgeWorkerSubmitResponse> {
        Ok(KnowledgeWorkerSubmitResponse::Refused { error: "No linking run is in flight; end your turn.".to_owned() })
    }
}
#[async_trait(?Send)]
impl KnowledgeLinking for NoLinking {
    async fn start(&self) -> Result<()> {
        Ok(())
    }
    async fn stop(&self) -> Result<()> {
        Ok(())
    }
    fn events(&self) -> &KnowledgeLinkingEvents {
        &self.events
    }
    fn gap_queued(&self) -> IndexSet<String> {
        IndexSet::new()
    }
    fn pair_checks(&self) -> Rc<dyn KnowledgePairChecksPort> {
        Rc::new(NoPairChecks)
    }
}

/// The runtime as the embedder sees it: none while the plugin is off, so the model is released.
struct EmbedderRuntime {
    settings: Rc<KnowledgeSettingsService>,
    runtime: Rc<dyn KnowledgeRuntimePort>,
}
impl KnowledgeRuntimePort for EmbedderRuntime {
    fn current(&self) -> Option<KnowledgeRuntime> {
        if self.settings.enabled() { self.runtime.current() } else { None }
    }
    fn on_change(&self, listener: Rc<dyn Fn(Option<&KnowledgeRuntime>)>) -> Subscription {
        let seen = Rc::new(EmbedderRuntime { settings: self.settings.clone(), runtime: self.runtime.clone() });
        let tell: Rc<dyn Fn()> = Rc::new(move || listener(seen.current().as_ref()));
        let told = tell.clone();
        let off_runtime = self.runtime.on_change(Rc::new(move |_| told()));
        let off_settings = self.settings.on_change(tell);
        Subscription::new(move || {
            off_runtime.off();
            off_settings.off();
        })
    }
}

/// The records visibility reads: the service's options.
struct VisibilityRecords {
    session: Rc<dyn Fn(&str) -> Option<KnowledgeSessionInfo>>,
    profiles: Rc<dyn SessionProfileReader>,
    logger: Rc<dyn KnowledgeLogger>,
}
#[async_trait(?Send)]
impl KnowledgeVisibilityDeps for VisibilityRecords {
    async fn session(&self, session_id: &str) -> Result<Option<KnowledgeSessionRecord>> {
        let session = (self.session)(session_id);
        Ok(session.map(|session| KnowledgeSessionRecord {
            profile_id: session.profile_id,
            owner_kind: session.owner.map(|owner| owner.kind().to_owned()),
        }))
    }
    async fn profile_selection(&self, profile_id: &str) -> Result<Option<ProfileKnowledgeSelection>> {
        profile_knowledge_selection(&*self.profiles, profile_id).await
    }
    fn logger(&self) -> Option<Rc<dyn KnowledgeLogger>> {
        Some(self.logger.clone())
    }
}

/// One graph's modules, open from the first switch-on (or the graph's creation) until the daemon stops or the graph is deleted.
struct Opening {
    graph_id: String,
    /// The graph's own directory.
    dir: String,
    store: Rc<KnowledgeStore>,
    graph: Rc<KnowledgeGraph>,
    search: Rc<KnowledgeSearch>,
    linking: RefCell<Rc<dyn KnowledgeLinking>>,
    /// The concept graph's revision last announced (`knowledge.changed {graph: true}` when it moves).
    graph_revision: Cell<i64>,
    /// The contradicting entry pairs (graph and pair checks, every entry) as last announced: a pair check that changes them announces `knowledge.changed {graph: true}`
    /// (insights, edges, panels). `None` until linking started.
    contradictions_key: RefCell<Option<String>>,
    /// Automatic concept merges over the graph.
    concept_merges: Rc<KnowledgeConceptMerges>,
    unsubscribe: RefCell<Vec<Box<dyn FnOnce()>>>,
}
impl Opening {
    fn linking(&self) -> Rc<dyn KnowledgeLinking> {
        self.linking.borrow().clone()
    }
    fn on_close(&self, undo: impl FnOnce() + 'static) {
        self.unsubscribe.borrow_mut().push(Box::new(undo));
    }
    fn off_on_close(&self, subscription: Subscription) {
        self.on_close(move || subscription.off());
    }
    /// Insights and similar entries read linking's pair checks and queued link gaps; the gap set is read on each use, so a linking
    /// swapped for [`NoLinking`] counts.
    fn connect_search(self: &Rc<Self>) {
        let opening = Rc::downgrade(self);
        let link_gap_queued = move |a: &str, b: &str| {
            let Some(opening) = opening.upgrade() else { return false };
            let queued = opening.linking().gap_queued();
            queued.contains(a) && queued.contains(b)
        };
        self.search.connect_linking(KnowledgeLinkingConnection { pair_checks: Some(self.linking().pair_checks()), link_gap_queued: Some(Rc::new(link_gap_queued)) });
    }
    /// Every contradicting entry pair of the graph now (the concept graph's and the pair checks'), as a comparable key.
    fn contradictions_now(&self) -> String {
        let pair_checks = self.linking().pair_checks();
        let found = find_contradictions(FindContradictionsOptions {
            graph: &*self.graph,
            scope: &everything(self.store.list_collections()),
            pair_checks: Some(&*pair_checks),
            accept: &|_| true,
            entry_id: None,
            entry_meta: Some(&|id| KnowledgeStorePort::get_meta(&*self.store, id)),
        });
        let mut keys: Vec<String> = found.into_keys().collect();
        sort::sort(&mut keys);
        keys.join("\n")
    }
    /// `knowledge.changed {graph: true}` goes out for this concept graph revision: later pair checks compare with its contradictions.
    fn graph_announced(&self, revision: i64) {
        self.graph_revision.set(revision);
        let known = self.contradictions_key.borrow().is_some();
        if known {
            self.contradictions_key.replace(Some(self.contradictions_now()));
        }
    }
}

/// An update preview held for its update (see the header).
struct HeldPreview {
    held: HeldKnowledgeGraphUpdate,
    /// What the copy's record takes from the file.
    record: KnowledgeGraphReplacePatch,
    /// The copy's store when the preview was made: another update, or any reopening, replaces it.
    store: Rc<KnowledgeStore>,
    /// [`copy_fingerprint`] of that store when the preview was made.
    fingerprint: String,
    timer: RefCell<Timer>,
}

rt::string_enum! {
    /// The app [`KnowledgeService::register_routes`] declares its routes on.
    pub enum KnowledgeRoutesMode {
        /// The unix-socket app (TS's default): the worker routes too.
        Local = "local",
        Remote = "remote",
    }
}

/// The plugin's service: one instance both transports share. A graph argument is a graph id, `None` the default graph.
pub struct KnowledgeService {
    pub settings: Rc<KnowledgeSettingsService>,
    pub runtime: Rc<dyn KnowledgeRuntimePort>,
    pub visibility: Rc<KnowledgeSessionVisibility>,
    /// `SessionToolsRefreshDeps.knowledgeForSession`. It holds the service weakly.
    pub knowledge_for_session: KnowledgeForSession,
    /// Itself, for the closures it hands out.
    this: Weak<KnowledgeService>,
    options: KnowledgeServiceOptions,
    logger: Rc<dyn KnowledgeLogger>,
    tracker: Option<Rc<KnowledgeRuntimeTracker>>,
    embedder_runtime: Rc<EmbedderRuntime>,
    /// The graphs; `None` until the plugin was first on.
    registry: RefCell<Option<Rc<KnowledgeGraphRegistry>>>,
    /// Each open graph's modules, by graph id.
    openings: RefCell<IndexMap<String, Rc<Opening>>>,
    /// Why a graph's modules could not be opened, by graph id (retried on the next request for it).
    opening_errors: RefCell<IndexMap<String, KnowledgeLastError>>,
    /// One embedder for every graph, so the model is loaded once.
    embedders: RefCell<Option<Rc<dyn KnowledgeEmbedderSource>>>,
    /// One graph does LLM work at a time (`linking/turn.rs`).
    turn: Rc<KnowledgeLinkingTurn>,
    /// Why the graphs could not be read at all.
    open_error: RefCell<Option<KnowledgeLastError>>,
    /// Openings (and the closing at stop), one at a time.
    chain: RefCell<Promise<()>>,
    unsubscribers: RefCell<Vec<Subscription>>,
    started: Cell<bool>,
    stopped: Cell<bool>,
    stopping: RefCell<Option<Promise<()>>>,
    /// The graphs (or "" for none yet) whose status is about to be published.
    status_queued: RefCell<IndexSet<String>>,
    /// The plugin switch the chats' manifests were last pushed for.
    tools_enabled: Cell<bool>,
    /// The graphs and their collections (ids, names, switches, in order) the chats' manifests were last pushed for.
    manifest_key: RefCell<Option<String>>,
    profiles: RefCell<Option<(i64, Rc<KnowledgeProfilesByCollection>)>>,
    /// The profile read in flight, and the generation it was started in.
    profiles_read: RefCell<Option<(u64, ProfilesRead)>>,
    /// Bumped by every profile event: a read started before it is not cached.
    profile_generation: Cell<u64>,
    profile_chain: RefCell<Promise<()>>,
    /// Update previews held for their update, by preview id: at most one per copy.
    previews: RefCell<IndexMap<String, Rc<HeldPreview>>>,
    /// Graphs being exported or updated now: an export and an update of one graph never overlap.
    transfers_of: RefCell<IndexSet<String>>,
}
type ProfilesRead = Promise<Result<Rc<KnowledgeProfilesByCollection>>>;

/// The graph a request is for, its modules, and what the caller sees of it.
type GraphFor = (Rc<Opening>, KnowledgeGraphAccess);

impl KnowledgeService {
    pub fn new(options: KnowledgeServiceOptions) -> Rc<Self> {
        let logger = options.logger.clone().unwrap_or_else(console);
        let settings = KnowledgeSettingsService::new(KnowledgeSettingsServiceOptions {
            plugins: options.plugins.clone(),
            accounts: options.accounts.clone(),
        });
        let tracker = match &options.runtime {
            Some(_) => None,
            None => Some(KnowledgeRuntimeTracker::new(KnowledgeRuntimeTrackerOptions {
                base_dir: options.appdir.clone(),
                plugins: options.plugins.clone(),
                model: None,
                logger: Some(logger.clone()),
            })),
        };
        let runtime: Rc<dyn KnowledgeRuntimePort> = match (&options.runtime, &tracker) {
            (None, Some(tracker)) => tracker.clone(),
            (Some(runtime), _) => runtime.clone(),
            (None, None) => unreachable!("a service without a runtime has a tracker"),
        };
        let visibility = KnowledgeSessionVisibility::new(Rc::new(VisibilityRecords {
            session: options.session.clone(),
            profiles: options.profiles.clone(),
            logger: logger.clone(),
        }));
        Rc::new_cyclic(|this: &Weak<Self>| {
            let (service, switch) = (this.clone(), settings.clone());
            let knowledge_for_session = create_knowledge_for_session(KnowledgeForSessionDeps {
                enabled: Rc::new(move || switch.enabled()),
                visibility: visibility.clone(),
                graphs: Rc::new(move || {
                    let service = service.upgrade();
                    Box::pin(async move {
                        Ok(match service {
                            Some(service) => service.manifest_graphs().await,
                            None => Vec::new(),
                        })
                    })
                }),
            });
            Self {
                embedder_runtime: Rc::new(EmbedderRuntime { settings: settings.clone(), runtime: runtime.clone() }),
                tools_enabled: Cell::new(settings.enabled()),
                settings,
                runtime,
                visibility,
                knowledge_for_session,
                this: this.clone(),
                options,
                logger,
                tracker,
                registry: RefCell::default(),
                openings: RefCell::default(),
                opening_errors: RefCell::default(),
                embedders: RefCell::default(),
                turn: Rc::new(KnowledgeLinkingTurn::new()),
                open_error: RefCell::default(),
                chain: RefCell::new(Promise::resolved(())),
                unsubscribers: RefCell::default(),
                started: Cell::new(false),
                stopped: Cell::new(false),
                stopping: RefCell::default(),
                status_queued: RefCell::default(),
                manifest_key: RefCell::default(),
                profiles: RefCell::default(),
                profiles_read: RefCell::default(),
                profile_generation: Cell::new(0),
                profile_chain: RefCell::new(Promise::resolved(())),
                previews: RefCell::default(),
                transfers_of: RefCell::default(),
            }
        })
    }

    /// The open graphs as a chat's manifest reads them, in order, each with its collections in the store's order; none while they cannot open.
    async fn manifest_graphs(self: &Rc<Self>) -> Vec<KnowledgeManifestGraph> {
        // Why it is not open is the status's to tell.
        let _ = self.ready(None).await;
        // Asked before the graphs were read (the daemon is still starting): one open graph with no collection named yet, which is what every chat was told then. Tool
        // calls resolve the real graphs when they are made.
        if self.registry().is_none() {
            return vec![KnowledgeManifestGraph {
                id: KNOWLEDGE_ROOT_GRAPH_ID.to_owned(),
                name: KNOWLEDGE_ROOT_GRAPH_NAME.to_owned(),
                global_chats: true,
                collections: Vec::new(),
            }];
        }
        let collection = |collection: KnowledgeCollection| KnowledgeManifestCollection { id: collection.id, name: collection.name };
        let graph = |(entry, opening): (KnowledgeGraphEntry, Rc<Opening>)| KnowledgeManifestGraph {
            id: entry.info.id,
            name: entry.info.name,
            global_chats: entry.info.global_chats,
            collections: opening.store.list_collections().into_iter().map(collection).collect(),
        };
        self.open_graphs().into_iter().map(graph).collect()
    }

    // Lifecycle

    /// Follow the plugin record, the runtime and the Agent Profiles, and open the graphs when the plugin is on (each graph's linking then loads its concept graph and
    /// resumes). Call after `PluginsService::start` and once the daemon's in-process API exists (linking's worker chats use it). Never fails.
    pub async fn start(self: &Rc<Self>) {
        if self.started.get() || self.stopped.get() {
            return;
        }
        self.started.set(true);
        let service = self.this.clone();
        let on_settings = self.settings.on_change(Rc::new(move || {
            if let Some(service) = service.upgrade() {
                service.settings_changed();
            }
        }));
        let service = self.this.clone();
        let on_runtime = self.runtime.on_change(Rc::new(move |_| {
            if let Some(service) = service.upgrade() {
                service.publish_every_status();
            }
        }));
        self.unsubscribers.borrow_mut().extend([on_settings, on_runtime]);
        if let Some(on_profile_change) = &self.options.on_profile_change {
            let service = self.this.clone();
            let subscription = on_profile_change(Rc::new(move |profile_id| {
                if let Some(service) = service.upgrade() {
                    service.profile_changed(profile_id);
                }
            }));
            self.unsubscribers.borrow_mut().push(subscription);
        }
        if let Some(tracker) = &self.tracker {
            tracker.start().await;
        }
        self.open_if_enabled().await;
    }
    /// Stop following everything; per graph, linking stops first (its child is stopped, its chats left running), then search and the store; the embedder last.
    /// Starts at once, awaited or not. Idempotent (the same promise); never fails.
    pub fn stop(self: &Rc<Self>) -> Promise<()> {
        if let Some(stopping) = &*self.stopping.borrow() {
            return stopping.clone();
        }
        let service = self.clone();
        let stopping = rt::spawn(async move {
            service.stopped.set(true);
            for subscription in service.unsubscribers.take() {
                subscription.off();
            }
            if let Some(tracker) = &service.tracker {
                tracker.stop();
            }
            service.settings.dispose();
            let closing = service.clone();
            service.enqueue(async move { closing.close().await }).await;
            let previews: Vec<String> = service.previews.borrow().keys().cloned().collect();
            service.drop_previews(previews).await;
            let profiles = service.profile_chain.borrow().clone();
            profiles.await;
        });
        self.stopping.replace(Some(stopping.clone()));
        stopping
    }
    /// Every opening and profile event queued so far has been handled, and search is idle (tests).
    pub async fn settled(&self) {
        let chain = self.chain.borrow().clone();
        chain.await;
        let profiles = self.profile_chain.borrow().clone();
        profiles.await;
        for opening in self.every_opening() {
            opening.search.idle().await;
            opening.concept_merges.idle().await;
        }
    }
    /// The graphs as the registry lists them (the default graph first); none until the plugin was first on.
    pub fn graphs(&self) -> Vec<KnowledgeGraphEntry> {
        self.registry().map(|registry| registry.list()).unwrap_or_default()
    }
    /// The graph a request that names none is answered from; `None` until the plugin was first on.
    pub fn default_graph_id(&self) -> Option<String> {
        self.registry().map(|registry| registry.default_id())
    }
    fn registry(&self) -> Option<Rc<KnowledgeGraphRegistry>> {
        self.registry.borrow().clone()
    }
    /// Whether `registry` is still the one in use.
    fn is_registry(&self, registry: &Rc<KnowledgeGraphRegistry>) -> bool {
        self.registry.borrow().as_ref().is_some_and(|current| Rc::ptr_eq(current, registry))
    }
    /// A graph's modules by its id; `None` while it is not open.
    fn opening_of(&self, graph_id: &str) -> Option<Rc<Opening>> {
        self.openings.borrow().get(graph_id).cloned()
    }
    fn every_opening(&self) -> Vec<Rc<Opening>> {
        self.openings.borrow().values().cloned().collect()
    }
    /// One graph's modules (the default graph's for `None`); `None` while it is not open.
    fn opening(&self, graph_id: Option<&str>) -> Option<Rc<Opening>> {
        match graph_id {
            Some(id) => self.opening_of(id),
            None => self.opening_of(&self.default_graph_id()?),
        }
    }
    /// The open graphs with their records, in the registry's order.
    fn open_graphs(&self) -> Vec<(KnowledgeGraphEntry, Rc<Opening>)> {
        self.graphs()
            .into_iter()
            .filter_map(|entry| {
                let opening = self.opening_of(&entry.info.id)?;
                Some((entry, opening))
            })
            .collect()
    }
    /// A graph's linking module; `None` until it opened.
    pub fn linking(&self, graph_id: Option<&str>) -> Option<Rc<dyn KnowledgeLinking>> {
        self.opening(graph_id).map(|opening| opening.linking())
    }
    /// The LLM pair checks a graph's linking recorded, for insights: none until the graph opened or without linking. Read it per use: an
    /// opening's linking can be replaced.
    pub fn pair_checks(&self, graph_id: Option<&str>) -> Rc<dyn KnowledgePairChecksPort> {
        self.linking(graph_id).map_or_else(|| Rc::new(NoPairChecks) as Rc<dyn KnowledgePairChecksPort>, |linking| linking.pair_checks())
    }
    /// Entries link gaps queued for re-linking (an insights gap's `queued`): none until the graph opened.
    pub fn gap_queued(&self, graph_id: Option<&str>) -> IndexSet<String> {
        self.linking(graph_id).map(|linking| linking.gap_queued()).unwrap_or_default()
    }

    /// Why the graphs are not read: the refusal the routes answer.
    fn not_ready(&self) -> Error {
        if !self.settings.enabled() || self.stopped.get() {
            return refused(KnowledgeErrorCode::Disabled, DISABLED_MESSAGE);
        }
        if !self.started.get() {
            return refused(KnowledgeErrorCode::Busy, "The Knowledge Graph plugin is still starting. Try again in a moment.");
        }
        could_not_open(self.open_error.borrow().as_ref())
    }
    /// The graphs, read first if the plugin is on. An error is the refusal the routes answer. No graph has to be open for it: one that cannot be opened must not keep
    /// the user from the others, nor from deleting it.
    async fn ready_graphs(self: &Rc<Self>) -> Result<Rc<KnowledgeGraphRegistry>> {
        if self.registry().is_none() {
            self.open_if_enabled().await;
        }
        self.registry().ok_or_else(|| self.not_ready())
    }
    /// One graph's open modules (the default graph's for `None`), opening the graphs first if the plugin is on. An error is the refusal the routes answer.
    async fn ready(self: &Rc<Self>, graph_id: Option<&str>) -> Result<Rc<Opening>> {
        let registry = self.ready_graphs().await?;
        let id = graph_id.map_or_else(|| registry.default_id(), str::to_owned);
        if registry.get(&id).is_none() {
            return Err(no_such_graph());
        }
        // A graph that could not be opened is tried again by the next request for it.
        if self.opening_of(&id).is_none() {
            self.enqueue_opening(&id).await;
        }
        if let Some(opening) = self.opening_of(&id) {
            return Ok(opening);
        }
        if registry.get(&id).is_none() {
            return Err(no_such_graph());
        }
        Err(could_not_open(self.opening_errors.borrow().get(&id)))
    }

    /// Runs `task` after everything queued before it, and to its end; its error is logged.
    fn enqueue(&self, task: impl Future<Output = Result<()>> + 'static) -> Promise<()> {
        let (before, logger) = (self.chain.borrow().clone(), self.logger.clone());
        let run = rt::spawn(async move {
            before.await;
            // As in JS, a turn never starts on the caller's stack.
            rt::promise::after_microtasks(1).await;
            if let Err(error) = task.await {
                logger.error(&format!("knowledge: opening or closing the knowledge base failed {error:?}"));
            }
            // TS's `chain.then(task)` takes the task's promise, and its `.catch(…)` is what callers await: two microtasks. What the task left queued (linking's
            // look once the vectors settled) publishes before the caller goes on.
            rt::promise::after_microtasks(2).await;
        });
        self.chain.replace(run.clone());
        run
    }
    /// Runs `task` on the queue graphs open and close on, and answers what it answers.
    async fn on_queue<T: 'static>(&self, task: impl Future<Output = Result<T>> + 'static) -> Result<T> {
        let slot = Rc::new(Cell::new(None));
        let out = slot.clone();
        let run = self.enqueue(async move {
            out.set(Some(task.await));
            Ok(())
        });
        run.await;
        slot.take().unwrap_or_else(|| Err(refused(KnowledgeErrorCode::Error, "The knowledge base could not do this. See the daemon log.")))
    }
    fn enqueue_opening(self: &Rc<Self>, graph_id: &str) -> Promise<()> {
        let (service, id) = (self.clone(), graph_id.to_owned());
        self.enqueue(async move {
            service.open_graph(&id).await;
            Ok(())
        })
    }
    fn open_if_enabled(self: &Rc<Self>) -> Promise<()> {
        let service = self.clone();
        self.enqueue(async move {
            if service.started.get() && !service.stopped.get() && service.registry().is_none() && service.settings.enabled() {
                service.open().await;
            }
            Ok(())
        })
    }
    /// Read the graphs and open each one's modules.
    async fn open(self: &Rc<Self>) {
        let options = KnowledgeGraphRegistryOptions { appdir: self.options.appdir.clone(), now: None, logger: Some(self.logger.clone()) };
        let registry = match KnowledgeGraphRegistry::open(options).await {
            Ok(registry) => registry,
            Err(error) => {
                let again = self.open_error.borrow().as_ref().is_some_and(|known| known.message == error.message());
                if !again {
                    self.logger.error(&format!("knowledge: the knowledge base could not be opened ({})", error.message()));
                }
                self.open_error.replace(Some(failure(&error)));
                self.publish_status("");
                return;
            }
        };
        self.registry.replace(Some(registry.clone()));
        self.open_error.replace(None);
        let runtime = self.embedder_runtime.clone();
        let embedders = match &self.options.embedders {
            Some(embedders) => embedders(runtime),
            None => runtime_embedder_source(runtime, None),
        };
        self.embedders.replace(Some(embedders));
        for entry in registry.list() {
            self.open_graph(&entry.info.id).await;
        }
        self.manifest_key.replace(Some(self.manifest_key_now()));
        // The collection and graph views read it; profile events then keep it current.
        self.read_profiles().detach();
    }
    /// Open one graph's modules (no-op when open, gone, or the service stopped); a failure is kept as its error.
    async fn open_graph(self: &Rc<Self>, graph_id: &str) {
        let Some(entry) = self.registry().and_then(|registry| registry.get(graph_id)) else { return };
        let embedders = self.embedders.borrow().clone();
        let Some(embedders) = embedders.filter(|_| !self.stopped.get() && self.opening_of(graph_id).is_none()) else { return };
        let opened = self.open_stack(&entry, embedders).await;
        // As in JS, the status an opening ends with is out before anything follows it.
        rt::promise::after_microtasks(1).await;
        match opened {
            Ok(()) => {
                self.opening_errors.borrow_mut().shift_remove(graph_id);
            }
            Err(error) => {
                let again = self.opening_errors.borrow().get(graph_id).is_some_and(|known| known.message == error.message());
                if !again {
                    self.logger.error(&format!("knowledge: the graph \"{}\" could not be opened ({})", entry.info.name, error.message()));
                }
                self.opening_errors.borrow_mut().insert(graph_id.to_owned(), failure(&error));
                self.publish_status(graph_id);
            }
        }
    }
    /// Whether an open graph (but `except`) holds this entry or collection id: ids are unique across every graph.
    fn id_taken(&self, except: Option<&str>) -> Rc<dyn Fn(&str) -> bool> {
        let (service, except) = (self.this.clone(), except.map(str::to_owned));
        Rc::new(move |id| {
            let openings = service.upgrade().map(|service| service.every_opening()).unwrap_or_default();
            openings.iter().any(|other| Some(&other.graph_id) != except.as_ref() && other.store.uses_id(id))
        })
    }
    async fn open_stack(self: &Rc<Self>, entry: &KnowledgeGraphEntry, embedders: Rc<dyn KnowledgeEmbedderSource>) -> Result<()> {
        let appdir = self.options.appdir.as_str();
        let (graph_id, dir) = (entry.info.id.as_str(), entry.dir.as_str());
        let logger = Some(self.logger.clone());
        let store = KnowledgeStore::open(KnowledgeStoreOptions {
            appdir: appdir.to_owned(),
            graph_dir: Some(dir.to_owned()),
            id_taken: Some(self.id_taken(Some(graph_id))),
            logger: logger.clone(),
        })
        .await?;
        let entries = store.clone();
        let meta: Rc<dyn Fn(&str) -> Option<Rc<orq_api_5::api_pkg::KnowledgeEntryMeta>>> = Rc::new(move |id| KnowledgeStorePort::get_meta(&*entries, id));
        let graph = KnowledgeGraph::new(KnowledgeGraphOptions { entries: meta.clone(), logger: logger.clone() });
        let index_dir = knowledge_index_dir(appdir, Some(dir));
        let search = KnowledgeSearch::new(KnowledgeSearchOptions {
            store: store.clone(),
            graph: graph.clone(),
            embedders: embedders.clone(),
            index_dir: index_dir.clone(),
            logger: logger.clone(),
        });
        // Text indexing runs in the background; queries wait for it.
        search.start().detach();
        // The merge overlay is read and applied before linking loads the graph; concept vectors and merge planning follow every load in the background.
        let concept_merges = KnowledgeConceptMerges::new(KnowledgeConceptMergesOptions {
            graph: graph.clone(),
            embedders,
            path: knowledge_concept_merges_path(appdir, Some(dir)),
            vectors_dir: join(&[&index_dir, "concepts"]),
            logger: logger.clone(),
            now: None,
            thresholds: None,
            pause: None,
        });
        // Concept families (concepts of one type answering one question), after every planning pass over complete vectors; read through the graph (novelty,
        // single-source claims, contradictions, search).
        let of_graph = graph.clone();
        let concepts: Rc<dyn Fn() -> Rc<[Rc<orq_knowledge_search_1::knowledge::search::graph::GraphConcept>]>> = Rc::new(move || of_graph.current_concepts());
        let (canonical, revision, vectors) = (graph.clone(), graph.clone(), concept_merges.vectors.clone());
        let concept_families = KnowledgeConceptFamilies::new(KnowledgeConceptFamiliesOptions {
            concepts: concepts.clone(),
            canonical: Rc::new(move |id| canonical.canonical_concept_id(id)),
            revision: Some(Rc::new(move || revision.revision())),
            vectors: Rc::new(move || vectors.current()),
            pause: None,
        });
        graph.set_concept_families(Some(concept_families.clone()));
        // LLM quality work answered in linking's idle rounds: concept pairs the name guards refused, and topic names for the similarity clusters (read by the similarity
        // graph).
        let (described, of_store, refreshed) = (graph.clone(), store.clone(), store.clone());
        let similarity = search.similarity.clone();
        let cluster_labels = KnowledgeClusterLabels::new(KnowledgeClusterLabelsOptions {
            path: knowledge_cluster_labels_path(appdir, Some(dir)),
            describe: Rc::new(move |member_ids| describe_cluster(&*of_store, &described, member_ids, &everything(of_store.list_collections()))),
            refresh: Some(Rc::new(move || {
                let (similarity, scope) = (similarity.clone(), everything(refreshed.list_collections()));
                Box::pin(async move {
                    similarity.graph(KnowledgeSimilarityGraphOptions::default(), &scope).await;
                    Ok(())
                })
            })),
            limit: None,
            now: None,
            logger: logger.clone(),
        });
        cluster_labels.load().await;
        search.similarity.connect_cluster_labels(Some(cluster_labels.clone()));
        let read = store.clone();
        let concept_checks = ConceptMergeCheckSource::new(ConceptMergeCheckSourceOptions {
            merges: concept_merges.clone(),
            entry: Rc::new(move |id| {
                let (store, id) = (read.clone(), id.to_owned());
                Box::pin(async move {
                    let entry = KnowledgeStorePort::get_entry(&*store, &id).await?;
                    Ok(entry.map(|entry| ConceptEntryText { title: entry.meta.title, body: entry.body }))
                })
            }),
            bars: None,
            limit: None,
            now: None,
            pause: None,
        });
        let read = store.clone();
        let body: Rc<dyn Fn(&str) -> LocalBoxFuture<'static, Result<Option<String>>>> = Rc::new(move |id| {
            let (store, id) = (read.clone(), id.to_owned());
            Box::pin(async move { Ok(KnowledgeStorePort::get_entry(&*store, &id).await?.map(|entry| entry.body)) })
        });
        // A Person's own entry is a position source of what the graph links that Person as recommending (`concept_attribution.rs`); read once per round by the
        // summaries below.
        let (of_graph, of_store) = (graph.clone(), store.clone());
        let attributed: Rc<dyn Fn() -> IndexMap<String, Vec<ConceptAttribution>>> = Rc::new(move || {
            concept_attributions(ConceptAttributionInput {
                concepts: &of_graph.current_concepts(),
                edges: &of_graph.base_edges(),
                canonical: &|id| of_graph.canonical_concept_id(id),
                entries: &KnowledgeEntryMirror::list_meta(&*of_store),
                concepts_of_entry: &|id| of_graph.concept_ids_of_entry(id),
            })
        });
        // Neutral, attributed summaries of concepts with several entries (read by concept details).
        let (service, of_graph, of_store, id) = (self.this.clone(), graph.clone(), store.clone(), graph_id.to_owned());
        let contradicting = move || {
            let pair_checks = service.upgrade().map(|service| service.pair_checks(Some(&id)));
            let found = find_contradictions(FindContradictionsOptions {
                graph: &*of_graph,
                scope: &everything(of_store.list_collections()),
                pair_checks: pair_checks.as_deref(),
                accept: &|_| true,
                entry_id: None,
                entry_meta: Some(&|id| KnowledgeStorePort::get_meta(&*of_store, id)),
            });
            found.into_values().map(|found| (found.a, found.b)).collect()
        };
        let (of_graph, of_merges) = (graph.clone(), concept_merges.clone());
        let on_concepts_change = move |listener: Rc<dyn Fn()>| {
            let off_load = of_graph.on_load(listener.clone());
            let off_merges = of_merges.on_change(listener);
            Subscription::new(move || {
                off_load.off();
                off_merges.off();
            })
        };
        let concept_summaries = KnowledgeConceptSummaries::new(KnowledgeConceptSummariesOptions {
            path: knowledge_concept_summaries_path(appdir, Some(dir)),
            concepts: concepts.clone(),
            meta: meta.clone(),
            body: body.clone(),
            contradicting: Some(Rc::new(contradicting)),
            attributed: Some(attributed.clone()),
            on_concepts_change: Some(Rc::new(on_concepts_change)),
            limit: None,
            now: None,
            logger: logger.clone(),
        });
        concept_summaries.load().await;
        search.connect_concept_summaries(Some(concept_summaries.clone()));
        // Each family's question, neutral summary and every member entry's position (read by concept details).
        let families = concept_families.clone();
        let family_summaries = KnowledgeConceptFamilySummaries::new(KnowledgeConceptFamilySummariesOptions {
            path: knowledge_concept_families_path(appdir, Some(dir)),
            families: concept_families.clone(),
            concepts,
            meta,
            body,
            attributed: Some(attributed),
            on_families_change: Some(Rc::new(move |listener| families.on_change(listener))),
            limit: None,
            now: None,
            logger,
        });
        family_summaries.load().await;
        search.connect_concept_families(Some(family_summaries.clone()));
        let round_tasks: Vec<Rc<dyn KnowledgeRoundTaskSource>> =
            vec![Rc::new(concept_checks), cluster_labels.clone(), concept_summaries.clone(), family_summaries.clone()];
        let linking = self.build_linking(entry, &store, &graph, &search, &concept_merges, round_tasks);
        concept_merges.start().await;
        let opening = Rc::new(Opening {
            graph_id: graph_id.to_owned(),
            dir: dir.to_owned(),
            store: store.clone(),
            graph: graph.clone(),
            search: search.clone(),
            linking: RefCell::new(linking.clone()),
            graph_revision: Cell::new(0),
            contradictions_key: RefCell::default(),
            concept_merges: concept_merges.clone(),
            unsubscribe: RefCell::default(),
        });
        let on = |then: fn(&Self, &Rc<Opening>)| -> Rc<dyn Fn()> {
            let (service, opening) = (self.this.clone(), Rc::downgrade(&opening));
            Rc::new(move || {
                if let (Some(service), Some(opening)) = (service.upgrade(), opening.upgrade()) {
                    then(&service, &opening);
                }
            })
        };
        let graph_moved = on(|service, opening| service.publish_changed(opening, KnowledgeChangedEvent { graph: Some(true), ..KnowledgeChangedEvent::default() }));
        let similarity = search.similarity.clone();
        opening.on_close(move || similarity.connect_cluster_labels(None));
        let of_search = search.clone();
        opening.on_close(move || of_search.connect_concept_summaries(None));
        let of_search = search.clone();
        opening.on_close(move || of_search.connect_concept_families(None));
        // A newly named family changes concept details.
        opening.off_on_close(family_summaries.on_change(graph_moved.clone()));
        // A new concept summary changes concept details.
        opening.off_on_close(concept_summaries.on_change(graph_moved.clone()));
        // Families follow every planning pass over complete vectors; a change of them changes concept details.
        let families = concept_families.clone();
        opening.off_on_close(concept_merges.on_planned(Rc::new(move || families.update())));
        opening.off_on_close(concept_families.on_change(graph_moved.clone()));
        opening.on_close(move || {
            graph.set_concept_families(None);
            rt::spawn(async move { concept_families.stop().await }).detach();
        });
        // A new cluster name redraws the similarity layer.
        opening.off_on_close(cluster_labels.on_change(graph_moved));
        opening.connect_search();
        opening.on_close(move || search.connect_linking(KnowledgeLinkingConnection::default()));
        opening.off_on_close(concept_merges.on_change(on(Self::linking_moved)));
        let (service, changed) = (self.this.clone(), Rc::downgrade(&opening));
        opening.off_on_close(KnowledgeStorePort::on_change(
            &*store,
            Rc::new(move |change| {
                if let (Some(service), Some(opening)) = (service.upgrade(), changed.upgrade()) {
                    opening.linking().entries_changed(change);
                    service.publish_status(&opening.graph_id);
                }
            }),
        ));
        // A run's verdict on its entries: the entry lists and panels show the link state and count, and the status its failed count. (A whole rebuild's worth is sent as
        // `[]`, which clients read as "refetch every entry".)
        let (service, judged) = (self.this.clone(), Rc::downgrade(&opening));
        opening.off_on_close(store.on_link_state_change(Rc::new(move |entry_ids| {
            if let (Some(service), Some(opening)) = (service.upgrade(), judged.upgrade()) {
                let entry_ids = if entry_ids.len() > 500 { Vec::new() } else { entry_ids.to_vec() };
                service.publish_changed(&opening, KnowledgeChangedEvent { entry_ids: Some(entry_ids), ..KnowledgeChangedEvent::default() });
                service.publish_status(&opening.graph_id);
            }
        })));
        let on_status = on(Self::linking_moved);
        opening.off_on_close(linking.events().status.on(move |()| on_status()));
        self.openings.borrow_mut().insert(graph_id.to_owned(), opening.clone());
        // Loads state.json and the recorded graph, then resumes or schedules a run.
        if let Err(error) = linking.start().await {
            self.logger.error(&format!("knowledge: starting linking failed {error:?}"));
            opening.linking.replace(NoLinking::new(&self.settings, format!("Linking could not start: {}", error.message())));
            opening.connect_search();
            // Stopped, not just replaced: it may already follow the settings and the runtime, and would start a run nobody owns.
            if let Err(error) = linking.stop().await {
                self.logger.warn(&format!("knowledge: stopping linking failed {error:?}"));
            }
        }
        self.linking_moved(&opening);
        // Pair checks a round records (or an edit drops) may change which entries contradict: views refetch insights, edges and panels then. Read after start: the checks
        // on disk are loaded.
        opening.contradictions_key.replace(Some(opening.contradictions_now()));
        opening.off_on_close(opening.linking().pair_checks().on_change(on(Self::pair_checks_moved)));
        self.publish_status(graph_id);
        Ok(())
    }
    /// Pair checks moved: announce the graph when the set of contradicting pairs did.
    fn pair_checks_moved(&self, opening: &Rc<Opening>) {
        let key = Some(opening.contradictions_now());
        if *opening.contradictions_key.borrow() == key {
            return;
        }
        opening.contradictions_key.replace(key);
        self.publish_changed(opening, KnowledgeChangedEvent { graph: Some(true), ..KnowledgeChangedEvent::default() });
        self.publish_status(&opening.graph_id);
    }
    fn build_linking(
        &self,
        entry: &KnowledgeGraphEntry,
        store: &Rc<KnowledgeStore>,
        graph: &Rc<KnowledgeGraph>,
        search: &Rc<KnowledgeSearch>,
        concept_merges: &KnowledgeConceptMerges,
        round_tasks: Vec<Rc<dyn KnowledgeRoundTaskSource>>,
    ) -> Rc<dyn KnowledgeLinking> {
        let Some(factory) = &self.options.linking else {
            return NoLinking::new(&self.settings, "Graph linking is not available in this build.");
        };
        // The graph's record as it is now.
        let (service, id) = (self.this.clone(), entry.info.id.clone());
        let info = Rc::new(move || service.upgrade()?.registry()?.get(&id).map(|entry| entry.info));
        let (named, name) = (info.clone(), entry.info.name.clone());
        // A graph with the original prompts (the root graph, and an imported graph built with them) keeps them; every other graph is indexed with subject-neutral
        // prompts and its own subject, read per task (an edit applies to the next one).
        let system_prompt_for: Option<InboxSystemPromptFor> = (entry.info.prompts != Some(KnowledgeGraphPrompts::Original)).then(|| {
            Rc::new(move |system: &str| graph_system_prompt(system, &info().map(|info| info.subject).unwrap_or_default())) as InboxSystemPromptFor
        });
        let built = factory(KnowledgeLinkingFactoryPorts {
            graph_id: entry.info.id.clone(),
            graph_dir: entry.dir.clone(),
            turn: KnowledgeLinkingSharedTurn {
                turn: self.turn.clone(),
                graph_id: entry.info.id.clone(),
                graph_name: Rc::new(move || named().map_or_else(|| name.clone(), |info| info.name)),
            },
            system_prompt_for,
            store: store.clone(),
            graph: graph.clone(),
            runtime: self.runtime.clone(),
            settings: self.settings.clone(),
            graph_view: link_graph_view(store.clone(), graph.clone(), search.clone(), Some(concept_merges.vectors.clone())),
            round_tasks,
        });
        built.unwrap_or_else(|error| {
            self.logger.error(&format!("knowledge: the linking module could not be built ({})", error.message()));
            NoLinking::new(&self.settings, format!("Linking could not start: {}", error.message()))
        })
    }
    /// Close one graph's modules. `discard`: the graph is being deleted, so its run or round is cancelled and their chats ended.
    async fn close_opening(&self, opening: &Rc<Opening>, discard: bool) {
        let open = self.opening_of(&opening.graph_id).is_some_and(|open| Rc::ptr_eq(&open, opening));
        if open {
            self.openings.borrow_mut().shift_remove(&opening.graph_id);
        }
        for undo in opening.unsubscribe.take() {
            undo();
        }
        let linking = opening.linking();
        let stopped = if discard { linking.discard().await } else { linking.stop().await };
        if let Err(error) = stopped {
            self.logger.warn(&format!("knowledge: stopping linking failed {error:?}"));
        }
        opening.concept_merges.stop().await;
        opening.search.stop().await;
        opening.store.idle().await;
    }
    async fn close(&self) -> Result<()> {
        // No graph's linking starts work while the others stop.
        self.turn.close();
        for opening in self.every_opening() {
            self.close_opening(&opening, false).await;
        }
        let embedders = self.embedders.take();
        self.registry.replace(None);
        if let Some(embedders) = embedders {
            embedders.dispose().await;
        }
        Ok(())
    }

    // Graphs

    /// What a caller has of one graph (`visibility.rs`): its collections are the open graph's (none while it is not open).
    fn access_of(&self, access: &KnowledgeChatAccess, entry: &KnowledgeGraphEntry) -> KnowledgeGraphAccess {
        let collections = self.opening_of(&entry.info.id).map(|opening| opening.store.list_collections()).unwrap_or_default();
        knowledge_graph_access(access, &entry.info.id, entry.info.global_chats, collections.into_iter().map(|collection| collection.id))
    }
    /// The graph a caller's request is answered from when it names none: the user's is the default graph; a chat's is the one graph it can search, else (when it
    /// searches none) the one graph it knows. A chat that could mean several must name one (the refusal lists them); one that knows none has no graph.
    fn default_graph_for(&self, access: &KnowledgeChatAccess) -> Result<KnowledgeGraphEntry> {
        let mut graphs = self.graphs();
        if *access != KnowledgeChatAccess::User {
            graphs.retain(|entry| self.access_of(access, entry).knows);
            let searched: Vec<_> = graphs.iter().filter(|entry| self.access_of(access, entry).searchable).cloned().collect();
            if !searched.is_empty() {
                graphs = searched;
            }
            if graphs.len() > 1 {
                let names: Vec<&str> = graphs.iter().map(|entry| entry.info.name.as_str()).collect();
                return Err(refused(KnowledgeErrorCode::Invalid, format!("Name the knowledge graph (graph): {}.", names.join(", "))));
            }
        }
        graphs.into_iter().next().ok_or_else(|| refused(KnowledgeErrorCode::NotFound, "This chat has no knowledge graph."))
    }
    /// The graph a request is for: `graph` (an id or a name; one the caller does not know answers like one that does not exist), else the graph that holds one of
    /// `entry_ids`, else the caller's default graph; and what the caller is of it.
    async fn graph_for(self: &Rc<Self>, request: &KnowledgeGraphRequest) -> Result<GraphFor> {
        let registry = self.ready_graphs().await?;
        let access = self.visibility.access(request.session_id.as_deref()).await;
        let entry = match &request.graph {
            Some(graph) => registry.find(graph).filter(|entry| self.access_of(&access, entry).knows).ok_or_else(no_such_graph)?,
            None => {
                // An entry (or collection) id names its graph: ids are unique across graphs. One held by a graph the caller does not see is answered by that graph's
                // routes like an unknown id.
                let ids = request.entry_ids.as_deref().unwrap_or_default();
                let holder_of = |id: &String| self.open_graphs().into_iter().find(|(_, opening)| opening.store.uses_id(id)).map(|(entry, _)| entry);
                // An entry or collection id no graph holds is answered by a graph's own routes, exactly as one a hidden graph holds is: never by "name the graph", which
                // would tell the two apart.
                let any = || {
                    if !ids.iter().any(|id| is_entry_or_collection_id(id)) {
                        return None;
                    }
                    let graphs = self.graphs();
                    graphs.iter().find(|candidate| self.access_of(&access, candidate).knows).or(graphs.first()).cloned()
                };
                match ids.iter().find_map(holder_of).or_else(any) {
                    Some(entry) => entry,
                    None => self.default_graph_for(&access)?,
                }
            }
        };
        let opening = self.ready(Some(&entry.info.id)).await?;
        let mine = self.access_of(&access, &entry);
        Ok((opening, mine))
    }
    /// The data routes' resolver (`routes_data.rs`): one graph's modules for one request.
    async fn resolve(self: &Rc<Self>, request: KnowledgeGraphRequest) -> Result<KnowledgeRequestContext> {
        let (opening, mine) = self.graph_for(&request).await?;
        let (service, id) = (self.clone(), opening.graph_id.clone());
        let linking_status = Rc::new(move || service.linking_status(Some(&id)));
        Ok(KnowledgeRequestContext {
            store: opening.store.clone(),
            search: opening.search.clone(),
            concept_merges: Some(opening.concept_merges.clone()),
            linking_status,
            visibility: mine.visibility,
            graph_id: opening.graph_id.clone(),
            changed: {
                let service = self.clone();
                Rc::new(move |event| {
                    let (graph, collections) = (event.graph == Some(true), event.collections == Some(true));
                    // A route that moved the graph (a concept merge undone) announced it: not again; the status counts it.
                    if graph {
                        opening.graph_announced(opening.graph.revision());
                    }
                    service.publish_changed(&opening, event);
                    if graph {
                        service.publish_status(&opening.graph_id);
                    }
                    if collections {
                        service.manifest_maybe_changed();
                    }
                })
            },
        })
    }
    fn graph_view(&self, entry: KnowledgeGraphEntry, profiles: &KnowledgeProfilesByCollection, searchable: bool) -> KnowledgeGraphView {
        let id = entry.info.id.as_str();
        let counts = self.counts(Some(id));
        let snapshot = self.snapshot(Some(id));
        let error = match self.opening_of(id) {
            Some(_) => None,
            None => self.opening_errors.borrow().get(id).map(|error| error.message.clone()),
        };
        KnowledgeGraphView {
            entries: counts.entries,
            concepts: counts.concepts,
            collections: counts.collections,
            failed_entries: counts.failed_entries,
            linking: snapshot.linking,
            tokens: snapshot.tokens,
            profiles: profiles.get(id).cloned().unwrap_or_default(),
            searchable,
            error,
            info: entry.info,
        }
    }
    /// [`profiles_for_collection`](Self::profiles_for_collection), none when they cannot be read.
    async fn profiles_or_none(self: &Rc<Self>) -> Rc<KnowledgeProfilesByCollection> {
        self.profiles_now().await.unwrap_or_default()
    }

    /// `GET knowledge_routes::GRAPHS`: every graph for the user; for a chat, the graphs it knows.
    pub async fn list_graphs(self: &Rc<Self>, session_id: Option<&str>) -> Result<KnowledgeGraphsResponse> {
        self.ready_graphs().await?;
        let access = self.visibility.access(session_id).await;
        let profiles = self.profiles_or_none().await;
        let user = access == KnowledgeChatAccess::User;
        let nobody = KnowledgeProfilesByCollection::new();
        let mut graphs = Vec::new();
        for entry in self.graphs() {
            let mine = self.access_of(&access, &entry);
            if !mine.knows {
                continue;
            }
            let mut view = self.graph_view(entry, if user { &profiles } else { &nobody }, mine.searchable);
            // A chat is never named a graph it may not know: not the one this graph's linking waits behind either.
            if let KnowledgeLinkingState::Queued { behind, .. } = &mut view.linking
                && !user
            {
                *behind = None;
            }
            graphs.push(view);
        }
        let default_graph_id = self.default_graph_for(&access).ok().map(|entry| entry.info.id);
        Ok(KnowledgeGraphsResponse { graphs, default_graph_id })
    }
    /// A new graph, opened.
    pub async fn create_graph(self: &Rc<Self>, request: CreateKnowledgeGraphRequest) -> Result<KnowledgeGraphView> {
        self.to_the_end(async move |service| {
            let registry = service.ready_graphs().await?;
            let entry = registry.create(request).await?;
            service.enqueue_opening(&entry.info.id).await;
            service.graphs_changed();
            let entry = registry.get(&entry.info.id).unwrap_or(entry);
            let profiles = service.profiles_or_none().await;
            Ok(service.graph_view(entry, &profiles, true))
        })
        .await
    }
    /// Rename a graph, change its description or subject, or its switch.
    pub async fn update_graph(self: &Rc<Self>, graph_id: &str, request: UpdateKnowledgeGraphRequest) -> Result<KnowledgeGraphView> {
        let graph_id = graph_id.to_owned();
        self.to_the_end(async move |service| {
            let registry = service.ready_graphs().await?;
            let entry = registry.update(&graph_id, request).await?.ok_or_else(no_such_graph)?;
            service.graphs_changed();
            let profiles = service.profiles_or_none().await;
            Ok(service.graph_view(entry, &profiles, true))
        })
        .await
    }
    /// Delete a graph for good: its linking run or round is cancelled and their chats ended, its modules closed, then its files removed (the root graph's own files
    /// only). The last graph is refused. Never touches another graph or the runtime.
    pub async fn delete_graph(self: &Rc<Self>, graph_id: &str) -> Result<()> {
        let graph_id = graph_id.to_owned();
        self.to_the_end(async move |service| {
            let registry = service.ready_graphs().await?;
            // Marked deleted first: a daemon that stops from here on finishes the deletion at its next start.
            if registry.get(&graph_id).is_none() || !registry.remove(&graph_id).await? {
                return Err(no_such_graph());
            }
            service.opening_errors.borrow_mut().shift_remove(&graph_id);
            service.drop_previews_of(&graph_id).await;
            let closing = service.clone();
            let removal = service.enqueue(async move {
                if let Some(opening) = closing.opening_of(&graph_id) {
                    closing.close_opening(&opening, true).await;
                }
                registry.remove_files(&graph_id).await
            });
            removal.await;
            service.graphs_changed();
            Ok(())
        })
        .await
    }
    /// A graph's file (`transfer/graph_file.rs`; the graph by id or name), written to a scratch path the caller sends and then discards. Refused while the graph has a
    /// linking run recorded; no run starts on it meanwhile. The graph itself is not changed.
    pub async fn export_graph(self: &Rc<Self>, graph_ref: &str) -> Result<KnowledgeGraphExportFile> {
        let graph_ref = graph_ref.to_owned();
        self.to_the_end(async move |service| {
            let registry = service.ready_graphs().await?;
            let entry = registry.find(&graph_ref).ok_or_else(no_such_graph)?;
            let info = entry.info;
            let opening = service.ready(Some(&info.id)).await?;
            // The file names its graph by lineage: a copy of it is updated by its later files.
            let lineage_id = registry.ensure_lineage_id(&info.id).await?;
            let appdir = service.options.appdir.clone();
            let path = knowledge_graph_transfer_path(&appdir, &format!("{}.zip", crypto::random_uuid()));
            make_parent_dir(&path).await?;
            let (exported, to, service_now) = (opening.clone(), path.clone(), service.clone());
            let own_prompts = if info.root { KnowledgeGraphPrompts::Original } else { KnowledgeGraphPrompts::Neutral };
            let graph = WriteGraphFileGraph {
                name: info.name.clone(),
                description: info.description,
                subject: info.subject,
                prompts: info.prompts.unwrap_or(own_prompts),
                lineage_id,
                source_lineage_id: entry.source_lineage_id,
            };
            let write = async move {
                let store = exported.store.clone();
                write_graph_file(WriteGraphFileOptions {
                    path: to,
                    appdir,
                    graph_dir: exported.dir.clone(),
                    graph,
                    concepts: exported.graph.counts().nodes,
                    mykg_version: service_now.runtime.current().map(|runtime| runtime.mykg_version),
                    exclusive: Rc::new(move |task| {
                        let store = store.clone();
                        Box::pin(async move { store.exclusive(task).await })
                    }),
                    max_bytes: MAX_UPLOAD_BYTES,
                    now: Date::now(),
                })
                .await
            };
            // Not while the graph is being updated (its directory is swapped); an update waits for this export.
            if !service.transfers_of.borrow_mut().insert(info.id.clone()) {
                return Err(being_moved());
            }
            let written = hold_runs(&*opening.linking(), write).await.and_then(|written| written);
            service.transfers_of.borrow_mut().shift_remove(&info.id);
            let scratch = path.clone();
            let discard = Rc::new(move || -> LocalBoxFuture<'static, Result<()>> {
                let path = scratch.clone();
                Box::pin(async move {
                    // One that cannot be removed goes at the next start.
                    let _ = rm(&path, RmOptions::FORCE).await;
                    Ok(())
                })
            });
            Ok(KnowledgeGraphExportFile { file_name: knowledge_graph_file_name(&info.name), path, bytes: written?.bytes, discard })
        })
        .await
    }
    /// A scratch path for a graph file being uploaded (its directory exists); [`import_graph`](Self::import_graph) reads it, the caller removes it. Refused at the most
    /// graphs, unless the client can be offered an update (which adds no graph): its import is refused once the file is known to make a new one.
    pub async fn graph_upload_path(self: &Rc<Self>, offer_update: bool) -> Result<String> {
        let registry = self.ready_graphs().await?;
        if !offer_update {
            assert_room_for_graph(&registry)?;
        }
        let path = knowledge_graph_transfer_path(&self.options.appdir, &format!("{}.upload", crypto::random_uuid()));
        make_parent_dir(&path).await?;
        Ok(path)
    }
    /// A graph file: a NEW graph, or, when its graph is a copy here and the client can show an update (`offer_update`), the update's preview.
    ///
    /// A new graph is unpacked and checked where no graph is read from, given its baseline (what it received, for its later updates), then made a graph in one step and
    /// opened. Always private, and no Agent Profile selects anything of it: its collections arrive under new ids. Its entry ids are the file's (the concept graph names
    /// them), so a file whose graph is already on this server is refused. Nothing is left behind by a refusal, and no other graph is touched.
    pub async fn import_graph(self: &Rc<Self>, file: &str, offer_update: bool) -> Result<KnowledgeGraphImportResult> {
        let file = file.to_owned();
        self.to_the_end(async move |service| {
            let registry = service.ready_graphs().await?;
            // Which graph it is, from the zip's directory and marker: a refusal or an update is decided before anything is unpacked.
            if let Some(peeked) = peek_graph_file(&file).await
                && let Some(copy) = service.copy_for(peeked.lineage_id.as_deref(), peeked.source_lineage_id.as_deref(), &peeked.entry_ids).await?
            {
                if !offer_update {
                    return Err(already_here(&copy));
                }
                return Ok(KnowledgeGraphImportResult::Offer(Box::new(service.offer_update(&registry, copy, &file).await?)));
            }
            assert_room_for_graph(&registry)?;
            let appdir = &service.options.appdir;
            let dir = knowledge_graph_transfer_path(appdir, &crypto::random_uuid());
            make_parent_dir(&dir).await?;
            let received_at = Date::now();
            let unpacked = unpack_graph_file(UnpackGraphFileOptions {
                file,
                dir: dir.clone(),
                now: received_at,
                // Its collections get new ids, free on this server like any id the store mints.
                id_taken: Some(service.id_taken(None)),
                collection_id_for: None,
                logger: Some(service.logger.clone()),
            })
            .await?;
            let counts = unpacked.counts;
            let made = match service.adopt(&registry, &dir, unpacked, received_at).await {
                Ok(made) => made,
                Err(error) => {
                    let _ = rm(&dir, RmOptions::RECURSIVE_FORCE).await;
                    return Err(error);
                }
            };
            service.graphs_changed();
            let made = registry.get(&made.info.id).unwrap_or(made);
            let graph = service.graph_view(made, &KnowledgeProfilesByCollection::new(), true);
            // The concepts as the graph shows them once it is open; the file's own count when it could not be opened.
            let concepts = if graph.error.is_none() { graph.concepts } else { counts.concepts };
            let imported = KnowledgeGraphImported { entries: counts.entries, collections: counts.collections, concepts };
            Ok(KnowledgeGraphImportResult::Imported(Box::new(ImportKnowledgeGraphResponse { graph, imported })))
        })
        .await
    }
    /// The unpacked graph in `dir` made a graph and opened.
    async fn adopt(self: &Rc<Self>, registry: &Rc<KnowledgeGraphRegistry>, dir: &str, unpacked: UnpackedGraphFile, received_at: Date) -> Result<KnowledgeGraphEntry> {
        // What the copy received, so its next update tells the file's changes from the ones made here.
        let baseline = baseline_of(BaselineOfOptions {
            appdir: self.options.appdir.clone(),
            graph_dir: dir.to_owned(),
            file_entry_ids: unpacked.entry_ids.iter().cloned().collect(),
            collections: unpacked.collections.iter().map(|collection| (collection.source_id.clone(), collection.id.clone())).collect(),
            source_lineage_id: unpacked.lineage_id.clone(),
            exported_at: unpacked.exported_at.clone(),
            received_at,
        })
        .await?;
        write_graph_baseline(dir, &baseline).await?;
        let (service, registry, dir) = (self.clone(), registry.clone(), dir.to_owned());
        // On the queue graphs open and close on: no graph opens, and no other import lands, between the check and the adoption.
        self.on_queue(async move {
            if !service.is_registry(&registry) {
                return Err(refused(KnowledgeErrorCode::Disabled, DISABLED_MESSAGE));
            }
            if let Some(copy) = service.copy_for(unpacked.lineage_id.as_deref(), unpacked.source_lineage_id.as_deref(), &unpacked.entry_ids).await? {
                return Err(already_here(&copy));
            }
            let adopted = registry.adopt_imported(&dir, unpacked.graph, unpacked.lineage_id.as_deref()).await?;
            service.open_graph(&adopted.info.id).await;
            Ok(adopted)
        })
        .await
    }
    /// The copy a graph file updates, `None` when it makes a new graph; the refusal otherwise:
    /// 1. the graph whose `source_lineage_id` is the file's lineage id;
    /// 2. else (the file or the copy from before lineage ids) a graph that came from an import, holds some of the file's entries, and names no source (and is not the
    ///    file's own graph);
    /// 3. any other graph holding the file's entries refuses it (`KNOWLEDGE_GRAPH_EXISTS`): the root graph, one made here, a copy of another lineage; and so does
    /// 4. a file two graphs could be the copy of.
    async fn copy_for(&self, lineage: Option<&str>, source_lineage: Option<&str>, entry_ids: &[String]) -> Result<Option<KnowledgeGraphEntry>> {
        let holders = self.graphs_holding(entry_ids).await?;
        let mut copies = self.graphs();
        copies.retain(|entry| lineage.is_some() && entry.source_lineage_id.as_deref() == lineage);
        // By documents alone (a copy from before lineage ids): only an original's file, never a copy's (a partner's copy sent back to its source, or a sibling copy).
        if copies.is_empty() && source_lineage.is_none() {
            let unnamed = |entry: &&KnowledgeGraphEntry| {
                entry.imported && entry.source_lineage_id.is_none() && (lineage.is_none() || entry.lineage_id.as_deref() != lineage)
            };
            copies = holders.iter().filter(unnamed).cloned().collect();
        }
        if copies.len() > 1 {
            let mut names: Vec<String> = copies.iter().map(|entry| format!("\"{}\"", entry.info.name)).collect();
            sort::sort_by(&mut names, |a, b| intl::locale_compare(a, b));
            let message = format!(
                "This graph file could update more than one graph here ({}). Delete the ones it should not update, then import it again.",
                names.join(", ")
            );
            return Err(refused(KnowledgeErrorCode::GraphExists, message));
        }
        let copy = copies.into_iter().next();
        let other = holders.iter().find(|entry| copy.as_ref().is_none_or(|copy| copy.info.id != entry.info.id));
        match other {
            Some(other) => Err(already_here(other)),
            None => Ok(copy),
        }
    }
    /// Every graph that already holds one of these entry ids: an open graph by its store; a graph that could not be opened by its entry files, so its documents are not
    /// imported a second time beside it. Refused when those files cannot be listed either.
    async fn graphs_holding(&self, ids: &[String]) -> Result<Vec<KnowledgeGraphEntry>> {
        let wanted: IndexSet<&str> = ids.iter().map(String::as_str).collect();
        let mut out = Vec::new();
        for entry in self.graphs() {
            let holds = match self.opening_of(&entry.info.id) {
                Some(opening) => ids.iter().any(|id| opening.store.uses_id(id)),
                None => {
                    let names = entry_file_names(&knowledge_entries_dir(&self.options.appdir, Some(&entry.dir))).await.map_err(|error| {
                        let name = &entry.info.name;
                        self.logger.warn(&format!("knowledge: the documents of the graph \"{name}\" could not be listed ({})", error.message()));
                        refused(KnowledgeErrorCode::Error, format!("The graph \"{name}\" could not be read, so whether it already holds these documents is unknown and nothing was imported. Repair or delete that graph, then import the file again."))
                    })?;
                    names.iter().any(|name| name.strip_suffix(".md").is_some_and(|id| wanted.contains(id)))
                }
            };
            if holds {
                out.push(entry);
            }
        }
        Ok(out)
    }
    /// The preview of updating `copy` from the graph file: the file unpacked (its collections under the copy's ids), compared with the copy, and held until it is
    /// applied or cancelled, it expires, a newer preview of the copy replaces it, or the daemon stops. The copy is not changed.
    async fn offer_update(self: &Rc<Self>, registry: &Rc<KnowledgeGraphRegistry>, copy: KnowledgeGraphEntry, file: &str) -> Result<KnowledgeGraphUpdateOffer> {
        let appdir = &self.options.appdir;
        let opening = self.ready(Some(&copy.info.id)).await?;
        let store = opening.store.clone();
        // Taken first, between two writes: anything saved while the preview is made makes it stale.
        let fingerprint = opening.store.exclusive(async move { Ok(copy_fingerprint(&store)) }).await?;
        assert_copy_readable(appdir, &copy, KnowledgeEntryMirror::list_meta(&*opening.store).len()).await?;
        let baseline = read_graph_baseline(&opening.dir).await;
        let dir = knowledge_graph_transfer_path(appdir, &crypto::random_uuid());
        make_parent_dir(&dir).await?;
        let named = |collection: KnowledgeCollection| GraphFileCollectionName { id: collection.id, name: collection.name };
        let collections: Vec<_> = opening.store.list_collections().into_iter().map(named).collect();
        let unpacked = unpack_graph_file(UnpackGraphFileOptions {
            file: file.to_owned(),
            dir: dir.clone(),
            now: Date::now(),
            id_taken: Some(self.id_taken(None)),
            collection_id_for: Some(collection_id_for_copy(baseline.as_ref(), &collections)),
            logger: Some(self.logger.clone()),
        })
        .await?;
        let offer = async {
            // The file as unpacked is still this copy's (nothing else took its documents meanwhile).
            let again = self.copy_for(unpacked.lineage_id.as_deref(), unpacked.source_lineage_id.as_deref(), &unpacked.entry_ids).await?;
            if again.as_ref().is_none_or(|again| again.info.id != copy.info.id) {
                return Err(already_here(again.as_ref().unwrap_or(&copy)));
            }
            let profiles = self.profiles_or_none().await;
            let record = KnowledgeGraphReplacePatch {
                description: unpacked.graph.description.clone(),
                subject: unpacked.graph.subject.clone(),
                prompts: unpacked.graph.prompts,
                source_lineage_id: None,
            };
            let seen_by = profiles.clone();
            let ComputedUpdatePreview { preview, plan } = compute_update_preview(ComputeUpdatePreviewOptions {
                appdir: appdir.clone(),
                copy_dir: opening.dir.clone(),
                unpacked_dir: dir.clone(),
                unpacked,
                baseline,
                profiles_for: Rc::new(move |collection_id| seen_by.get(collection_id).cloned().unwrap_or_default()),
                concepts_before: opening.graph.counts().nodes,
            })
            .await?;
            if self.stopped.get() || !self.is_registry(registry) {
                return Err(refused(KnowledgeErrorCode::Disabled, DISABLED_MESSAGE));
            }
            let graph_id = copy.info.id.clone();
            let preview_id = crypto::random_uuid();
            let expires_at = now_ms() + KNOWLEDGE_GRAPH_UPDATE_PREVIEW_TTL_MS;
            // One preview per copy: the newer one replaces it.
            self.drop_previews_of(&graph_id).await;
            let held = HeldPreview {
                held: HeldKnowledgeGraphUpdate { preview_id: preview_id.clone(), graph_id, dir: dir.clone(), plan, expires_at },
                record,
                store: opening.store.clone(),
                fingerprint,
                timer: RefCell::new(self.expiry_timer(&preview_id, KNOWLEDGE_GRAPH_UPDATE_PREVIEW_TTL_MS)),
            };
            self.previews.borrow_mut().insert(preview_id.clone(), Rc::new(held));
            let graph = self.graph_view(registry.get(&copy.info.id).unwrap_or(copy), &profiles, true);
            Ok(KnowledgeGraphUpdateOffer { update: KnowledgeGraphUpdatePreview { preview_id, expires_at: date::iso(expires_at), graph, ..preview } })
        };
        let offer = offer.await;
        if offer.is_err() {
            let _ = rm(&dir, RmOptions::RECURSIVE_FORCE).await;
        }
        offer
    }
    /// Apply a held preview to its copy. Refused when the preview is gone, expired or of another graph (404), when the copy changed
    /// since it was made (409 `KNOWLEDGE_INVALID`), or while the copy has a linking run recorded or its state cannot be read (409 `KNOWLEDGE_BUSY`); no run starts on the copy from the check to the
    /// swap. The new directory is built beside the copy, then swapped in on the opening queue: the copy's modules close, the registry swaps the directories, the modules
    /// reopen. A failure before the swap leaves the copy as it was, and open. The preview is dropped either way.
    pub async fn apply_graph_update(
        self: &Rc<Self>,
        graph_id: &str,
        request: ApplyKnowledgeGraphUpdateRequest,
    ) -> Result<ApplyKnowledgeGraphUpdateResponse> {
        let graph_id = graph_id.to_owned();
        self.to_the_end(async move |service| {
            let gone = || refused(KnowledgeErrorCode::NotFound, UPDATE_GONE_MESSAGE);
            let registry = service.ready_graphs().await?;
            // Asked first, before the preview is taken: a copy being linked keeps its preview, and the update can be asked again once linking has finished.
            if let Some(copy) = registry.get(&graph_id)
                && run_recorded(&knowledge_state_path(&service.options.appdir, Some(&copy.dir))).await?
            {
                return Err(being_linked());
            }
            if service.transfers_of.borrow().contains(&graph_id) {
                return Err(being_moved());
            }
            // Looked up and taken in one step (no await between): a preview dropped meanwhile (expired, replaced by a newer one, applied by another request) is never
            // applied.
            let found = service.previews.borrow().get(&request.preview_id).cloned();
            let expired = found.as_ref().is_some_and(|found| found.held.expires_at <= now_ms());
            if expired || found.is_none_or(|found| found.held.graph_id != graph_id) {
                if expired {
                    service.drop_previews(vec![request.preview_id]).await;
                }
                return Err(gone());
            }
            let preview = service.take_preview(&request.preview_id).ok_or_else(gone)?;
            service.transfers_of.borrow_mut().insert(graph_id.clone());
            let linking = service.update_copy(&registry, &graph_id, &preview, &request).await;
            // Refused only because linking was going on (nothing was built yet): the preview is held again.
            let keep = linking.as_ref().is_err_and(is_busy)
                && !exists(&knowledge_graph_baseline_path(&preview.held.dir)).await
                && service.hold_again(&preview);
            service.transfers_of.borrow_mut().shift_remove(&graph_id);
            // Consumed by the swap, or left over by a refusal.
            if !keep {
                let _ = rm(&preview.held.dir, RmOptions::RECURSIVE_FORCE).await;
            }
            let linking = linking?;
            service.graphs_changed();
            if let Some(reopened) = service.opening_of(&graph_id) {
                let everything = KnowledgeChangedEvent { entry_ids: Some(Vec::new()), collections: Some(true), graph: Some(true), ..KnowledgeChangedEvent::default() };
                service.publish_changed(&reopened, everything);
            }
            service.publish_status(&graph_id);
            let entry = registry.get(&graph_id).ok_or_else(no_such_graph)?;
            let profiles = service.profiles_or_none().await;
            let counts = preview.held.plan.counts;
            Ok(ApplyKnowledgeGraphUpdateResponse {
                graph: service.graph_view(entry, &profiles, true),
                mode: request.mode,
                applied: KnowledgeGraphUpdateApplied { added: counts.added, updated: counts.updated, removed: counts.removed, linking },
            })
        })
        .await
    }
    /// The copy's directory built from a taken preview and swapped in; answers how many entries wait for linking.
    async fn update_copy(
        self: &Rc<Self>,
        registry: &Rc<KnowledgeGraphRegistry>,
        graph_id: &str,
        preview: &Rc<HeldPreview>,
        request: &ApplyKnowledgeGraphUpdateRequest,
    ) -> Result<i64> {
        let entry = registry.get(graph_id).ok_or_else(|| refused(KnowledgeErrorCode::NotFound, UPDATE_GONE_MESSAGE))?;
        let stale = move || -> Error {
            let message = format!("The graph \"{}\" changed since this preview. Import the file again.", entry.info.name);
            KnowledgeError::with_status(KnowledgeErrorCode::Invalid, message, 409).into()
        };
        let opening = self.ready(Some(graph_id)).await?;
        if !Rc::ptr_eq(&opening.store, &preview.store) || copy_fingerprint(&opening.store) != preview.fingerprint {
            return Err(stale());
        }
        let (service, registry, graph_id, preview, mode) = (self.clone(), registry.clone(), graph_id.to_owned(), preview.clone(), request.mode);
        let copy = opening.clone();
        let task = async move {
            let appdir = service.options.appdir.clone();
            let held = &preview.held;
            if run_recorded(&knowledge_state_path(&appdir, Some(&copy.dir))).await? {
                return Err(being_linked());
            }
            // The unpacked file is still whole: never build a copy from what is not there.
            assert_unpacked_whole(&appdir, held).await?;
            let built = build_updated_graph(BuildUpdatedGraphOptions {
                appdir: appdir.clone(),
                copy_dir: copy.dir.clone(),
                dir: held.dir.clone(),
                plan: held.plan.clone(),
                mode,
                now: Date::now(),
            })
            .await?;
            assert_unpacked_whole(&appdir, held).await?;
            let swapping = service.clone();
            service
                .on_queue(async move {
                    if !swapping.is_registry(&registry) {
                        return Err(refused(KnowledgeErrorCode::Disabled, DISABLED_MESSAGE));
                    }
                    if !swapping.opening_of(&graph_id).is_some_and(|open| Rc::ptr_eq(&open, &copy)) {
                        return Err(stale());
                    }
                    // The last check, between two writes; from then on the old store writes nothing.
                    let (store, checked) = (copy.store.clone(), preview.clone());
                    let last_check = async move {
                        if copy_fingerprint(&store) != checked.fingerprint {
                            return Err(stale());
                        }
                        store.retire();
                        Ok(())
                    };
                    copy.store.exclusive(last_check).await?;
                    swapping.close_opening(&copy, false).await;
                    let patch = KnowledgeGraphReplacePatch { source_lineage_id: preview.held.plan.source_lineage_id.clone(), ..preview.record.clone() };
                    let replaced = registry.replace_graph_dir(&graph_id, &preview.held.dir, patch).await;
                    // The new directory, or the copy as it was when the swap failed. Never a directory without its record (a swap whose way back failed too): the next
                    // start puts the copy back.
                    let record = read_text_or_null(&knowledge_graph_record_path(&knowledge_graph_dir(&appdir, &graph_id))).await;
                    if record.ok().flatten().is_some_and(|text| !text.is_empty()) {
                        swapping.open_graph(&graph_id).await;
                    }
                    replaced?.map(drop).ok_or_else(no_such_graph)
                })
                .await?;
            Ok(built.linking)
        };
        match hold_runs(&*opening.linking(), task).await {
            Ok(answered) => answered,
            // Refused before the update began: linking is going on.
            Err(error) if is_busy(&error) => Err(being_linked()),
            Err(error) => Err(error),
        }
    }
    /// Drop a preview and its unpacked file without updating; one already gone (or of another graph) is no error.
    pub async fn cancel_graph_update(self: &Rc<Self>, graph_id: &str, preview_id: &str) -> Result<()> {
        let held = self.previews.borrow().get(preview_id).is_some_and(|preview| preview.held.graph_id == graph_id);
        if held {
            self.drop_previews(vec![preview_id.to_owned()]).await;
        }
        Ok(())
    }
    /// Drops the preview once `ms` have passed.
    fn expiry_timer(&self, preview_id: &str, ms: i64) -> Timer {
        let (service, preview_id) = (self.this.clone(), preview_id.to_owned());
        let timer = set_timeout(ms, move || {
            if let Some(service) = service.upgrade() {
                rt::spawn(async move { service.drop_previews(vec![preview_id]).await }).detach();
            }
        });
        timer.unref()
    }
    /// A preview taken for an update that was refused before anything was built: held again, under its expiry. False when it has expired or the service stopped.
    fn hold_again(&self, preview: &Rc<HeldPreview>) -> bool {
        let held = &preview.held;
        let left = held.expires_at - now_ms();
        if left <= 0 || self.stopped.get() {
            return false;
        }
        // A newer preview of the copy made meanwhile wins.
        if self.previews.borrow().values().any(|other| other.held.graph_id == held.graph_id) {
            return false;
        }
        preview.timer.replace(self.expiry_timer(&held.preview_id, left));
        self.previews.borrow_mut().insert(held.preview_id.clone(), preview.clone());
        true
    }
    /// Take a preview out of the held ones, its unpacked file left for the caller.
    fn take_preview(&self, preview_id: &str) -> Option<Rc<HeldPreview>> {
        let preview = self.previews.borrow_mut().shift_remove(preview_id)?;
        preview.timer.borrow().clear();
        Some(preview)
    }
    /// Takes the previews at once and removes their unpacked files.
    async fn drop_previews(&self, preview_ids: Vec<String>) {
        let taken: Vec<_> = preview_ids.iter().filter_map(|id| self.take_preview(id)).collect();
        let removals = taken.into_iter().map(|preview| async move { rm(&preview.held.dir, RmOptions::RECURSIVE_FORCE).await });
        // One that cannot be removed goes at the next start.
        rt::promise::all_settled(removals).await;
    }
    async fn drop_previews_of(&self, graph_id: &str) {
        let of_graph = |preview: &&Rc<HeldPreview>| preview.held.graph_id == graph_id;
        let ids = self.previews.borrow().values().filter(of_graph).map(|preview| preview.held.preview_id.clone()).collect();
        self.drop_previews(ids).await;
    }
    /// Runs `task` to its end, whatever becomes of this future: a request whose caller is gone never leaves a graph half changed.
    async fn to_the_end<T: Clone + 'static>(self: &Rc<Self>, task: impl AsyncFnOnce(Rc<Self>) -> Result<T> + 'static) -> Result<T> {
        let service = self.clone();
        rt::spawn(async move { task(service).await }).await
    }
    /// The set of graphs, or one's record, changed: tell the clients and, when it matters to them, the chats.
    fn graphs_changed(&self) {
        self.publish_graphs();
        self.manifest_maybe_changed();
        // The default graph may have changed: every status says which graph it is of.
        self.publish_every_status();
    }
    fn publish_graphs(&self) {
        self.options.publisher.publish(KNOWLEDGE_CHANNEL, KNOWLEDGE_GRAPHS_EVENT, json!({}));
    }

    // Status and events

    /// A graph's linking state: linking's own, or why there is none yet.
    pub fn linking_status(&self, graph_id: Option<&str>) -> KnowledgeLinkingState {
        self.snapshot(graph_id).linking
    }
    fn snapshot(&self, graph_id: Option<&str>) -> KnowledgeLinkingSnapshot {
        let id = graph_id.map(str::to_owned).or_else(|| self.default_graph_id());
        if let Some(opening) = id.as_deref().and_then(|id| self.opening_of(id)) {
            return KnowledgeLinkingRouteService::snapshot(&*opening.linking());
        }
        let own_error = id.and_then(|id| self.opening_errors.borrow().get(&id).cloned());
        let last_error = own_error.or_else(|| self.open_error.borrow().clone());
        let linking = match &last_error {
            _ if !self.settings.enabled() => paused(KnowledgePauseReason::PluginOff, "The Knowledge Graph plugin is off."),
            Some(error) => paused(KnowledgePauseReason::Error, format!("The knowledge base could not be opened: {}", error.message)),
            None => KnowledgeLinkingState::Idle,
        };
        KnowledgeLinkingSnapshot { linking, last_error, ..KnowledgeLinkingSnapshot::default() }
    }
    fn counts(&self, graph_id: Option<&str>) -> KnowledgeStatusCounts {
        let opening = self.opening(graph_id);
        let enabled = self.settings.enabled();
        let runtime = self.runtime.current();
        // The model's files are in place, and, while the knowledge base is open, its embedder has not failed to load (the vector index then answers no model).
        let mut embedding_model_ready = runtime.as_ref().is_some_and(|runtime| runtime.embedding_model_ready != Some(false));
        let mut counts = KnowledgeStatusCounts { enabled, installed: runtime.is_some(), concept_merges: Some(0), ..KnowledgeStatusCounts::default() };
        if let Some(opening) = opening {
            if embedding_model_ready && enabled {
                embedding_model_ready = opening.search.vector_index().model_id().is_some();
            }
            let graph = opening.graph.counts();
            let metas = KnowledgeEntryMirror::list_meta(&*opening.store);
            counts.entries = metas.len() as i64;
            counts.failed_entries = metas.iter().filter(|meta| meta.link_state == KnowledgeLinkState::Failed).count() as i64;
            counts.concepts = graph.nodes;
            counts.edges = graph.edges;
            counts.collections = opening.store.list_collections().len() as i64;
            counts.concept_merges = Some(opening.concept_merges.count() as i64);
        }
        counts.embedding_model_ready = Some(embedding_model_ready);
        counts
    }
    /// `GET knowledge_routes::STATUS`: one graph's counts and linking state (zero before the plugin was first on). What loading the graphs had to repair (a lost record)
    /// is the default graph's `last_error` until a newer error replaces it.
    pub fn status(&self, graph_id: Option<&str>) -> KnowledgeStatus {
        let default_id = self.default_graph_id();
        let id = graph_id.map(str::to_owned).or_else(|| default_id.clone());
        let mut status = build_knowledge_status(self.snapshot(id.as_deref()), self.counts(id.as_deref()));
        let registry = self.registry();
        let notices = registry.as_ref().map(|registry| registry.notices()).unwrap_or_default();
        if status.last_error.is_none() && !notices.is_empty() && id == default_id {
            let at = self.graphs().into_iter().next().map(|entry| entry.info.updated_at).unwrap_or_default();
            status.last_error = Some(KnowledgeLastError { message: notices.join(" "), at });
        }
        status.graph_id = id;
        status
    }
    /// Publish one graph's status once for every burst of changes in one tick ("": no graph yet). The default graph's goes out as `knowledge.status`, the others' as
    /// `knowledge.graph-status`, so a client from before graphs existed only ever takes the default graph's.
    fn publish_status(&self, graph_id: &str) {
        if !self.status_queued.borrow_mut().insert(graph_id.to_owned()) {
            return;
        }
        let (service, graph_id) = (self.this.clone(), graph_id.to_owned());
        rt::next_tick(move || {
            let Some(service) = service.upgrade() else { return };
            service.status_queued.borrow_mut().shift_remove(&graph_id);
            let named = Some(graph_id.as_str()).filter(|id| !id.is_empty());
            // A graph deleted meanwhile has no status any more.
            if named.is_some_and(|id| service.registry().and_then(|registry| registry.get(id)).is_none()) {
                return;
            }
            let event = if named.is_none() || named == service.default_graph_id().as_deref() { KNOWLEDGE_STATUS_EVENT } else { KNOWLEDGE_GRAPH_STATUS_EVENT };
            service.options.publisher.publish(KNOWLEDGE_CHANNEL, event, json::to_value(&service.status(named)));
        });
    }
    /// The plugin switch or the runtime moved: every graph's status says so.
    fn publish_every_status(&self) {
        let graphs = self.graphs();
        if graphs.is_empty() {
            self.publish_status("");
        }
        for entry in graphs {
            self.publish_status(&entry.info.id);
        }
    }
    /// A graph's linking moved: its status, and `knowledge.changed {graph: true}` when a run (re)loaded the concept graph (whatever its size).
    fn linking_moved(&self, opening: &Rc<Opening>) {
        let revision = opening.graph.revision();
        if revision != opening.graph_revision.get() {
            opening.graph_announced(revision);
            self.publish_changed(opening, KnowledgeChangedEvent { graph: Some(true), ..KnowledgeChangedEvent::default() });
        }
        self.publish_status(&opening.graph_id);
    }
    /// `knowledge.changed` for the default graph, `knowledge.graph-changed` for any other (see [`publish_status`](Self::publish_status)).
    fn publish_changed(&self, opening: &Opening, event: KnowledgeChangedEvent) {
        let is_default = Some(&opening.graph_id) == self.default_graph_id().as_ref();
        let name = if is_default { KNOWLEDGE_CHANGED_EVENT } else { KNOWLEDGE_GRAPH_CHANGED_EVENT };
        let event = KnowledgeChangedEvent { graph_id: Some(opening.graph_id.clone()), ..event };
        self.options.publisher.publish(KNOWLEDGE_CHANNEL, name, json::to_value(&event));
    }
    fn tools_changed(&self) {
        if let Some(tools_changed) = &self.options.tools_changed {
            tools_changed();
        }
    }
    fn settings_changed(self: &Rc<Self>) {
        self.publish_every_status();
        // Switched off: the embedder source drops its model now (its runtime reads as none).
        let embedders = self.embedders.borrow().clone();
        if let Some(embedders) = embedders.filter(|_| !self.settings.enabled()) {
            embedders.current();
        }
        let (service, opened) = (self.clone(), self.open_if_enabled());
        rt::spawn(async move {
            opened.await;
            let enabled = service.settings.enabled();
            if service.tools_enabled.replace(enabled) != enabled {
                service.tools_changed();
            }
        })
        .detach();
    }
    /// The graphs and their collections as the chats' manifests name them: ids, names, switches, in order.
    fn manifest_key_now(&self) -> String {
        let of_graph = |entry: KnowledgeGraphEntry| {
            let collections = self.opening_of(&entry.info.id).map(|opening| opening.store.list_collections()).unwrap_or_default();
            let collections: Vec<_> = collections.into_iter().map(|collection| (collection.id, collection.name)).collect();
            (entry.info.id, entry.info.name, entry.info.global_chats, collections)
        };
        json::stringify(&self.graphs().into_iter().map(of_graph).collect::<Vec<_>>())
    }
    /// A graph or its collections changed: push manifests when a name, a switch or a set changed.
    fn manifest_maybe_changed(&self) {
        if self.registry().is_none() {
            return;
        }
        let key = Some(self.manifest_key_now());
        if *self.manifest_key.borrow() == key {
            return;
        }
        self.manifest_key.replace(key);
        if self.settings.enabled() {
            self.tools_changed();
        }
    }

    // Agent Profiles

    /// The Agent Profiles that include each collection (and select each graph), for the views; read at most once a minute, and again after any profile event.
    pub async fn profiles_for_collection(self: &Rc<Self>) -> Result<KnowledgeProfilesByCollection> {
        self.profiles_now().await.map(|profiles| (*profiles).clone())
    }
    async fn profiles_now(self: &Rc<Self>) -> Result<Rc<KnowledgeProfilesByCollection>> {
        let cached = self.profiles.borrow().clone();
        if let Some((_, profiles)) = cached.filter(|(at, _)| now_ms() - at < KNOWLEDGE_PROFILES_CACHE_MS) {
            return Ok(profiles);
        }
        self.read_profiles().await
    }
    fn read_profiles(self: &Rc<Self>) -> ProfilesRead {
        let generation = self.profile_generation.get();
        if let Some((_, read)) = self.profiles_read.borrow().as_ref().filter(|(started, _)| *started == generation) {
            return read.clone();
        }
        let service = self.clone();
        let read: ProfilesRead = rt::spawn(async move {
            let profiles = Rc::new(profiles_for_collection(&*service.options.profiles).await?);
            if service.profile_generation.get() == generation {
                service.profiles.replace(Some((now_ms(), profiles.clone())));
            }
            Ok(profiles)
        });
        self.profiles_read.replace(Some((generation, read.clone())));
        let (service, done) = (self.clone(), read.clone());
        rt::spawn(async move {
            // Its error is the caller's.
            let _ = done.clone().await;
            let own = service.profiles_read.borrow().as_ref().is_some_and(|(_, read)| read.ptr_eq(&done));
            if own {
                service.profiles_read.replace(None);
            }
        })
        .detach();
        read
    }
    /// A profile changed or was deleted: re-read the profiles, push manifests when what it selects changed, and tell the collection and graph views (their profile
    /// chips) when what they show of it moved.
    fn profile_changed(self: &Rc<Self>, profile_id: &str) {
        let (service, profile_id, before) = (self.clone(), profile_id.to_owned(), self.profile_chain.borrow().clone());
        let run = rt::spawn(async move {
            before.await;
            // As in JS, a turn never starts on the caller's stack.
            rt::promise::after_microtasks(1).await;
            service.reread_profiles(&profile_id).await;
        });
        self.profile_chain.replace(run);
    }
    async fn reread_profiles(self: &Rc<Self>, profile_id: &str) {
        let before = self.profiles.take().map(|(_, profiles)| profiles);
        self.profile_generation.set(self.profile_generation.get() + 1);
        // With the plugin off no chat has knowledge tools; switching it on pushes every manifest.
        if self.stopped.get() || !self.settings.enabled() {
            return;
        }
        let after = match self.read_profiles().await {
            Ok(after) => Some(after),
            Err(error) => {
                self.logger.warn(&format!("knowledge: the Agent Profiles could not be read {error:?}"));
                None
            }
        };
        let read = before.as_deref().zip(after.as_deref());
        if read.is_none_or(|(before, after)| ticked(before, profile_id) != ticked(after, profile_id)) {
            self.tools_changed();
        }
        if after.is_some() && read.is_none_or(|(before, after)| shown(before, profile_id) != shown(after, profile_id)) {
            for opening in self.every_opening() {
                self.publish_changed(&opening, KnowledgeChangedEvent { collections: Some(true), ..KnowledgeChangedEvent::default() });
            }
            self.publish_graphs();
        }
    }

    // Routes

    /// Declares every knowledge route on one app (settings, graphs, data, linking). The worker routes are the unix-socket app's only: a worker chat's tools reach them
    /// through that app's in-process client with the agent's principal, which is all the worker routes accept.
    pub fn register_routes(self: &Rc<Self>, app: &Fastify, mode: KnowledgeRoutesMode) {
        let logger = Some(self.logger.clone());
        register_knowledge_settings_routes(app, KnowledgeSettingsRoutesDeps { settings: self.settings.clone(), logger: logger.clone() });
        register_knowledge_graph_routes(app, Rc::new(GraphRoutes(self.clone())));
        let (resolving, reading) = (self.clone(), self.clone());
        let settings = self.settings.clone();
        register_knowledge_data_routes(
            app,
            KnowledgeDataRoutesDeps {
                enabled: Rc::new(move || settings.enabled()),
                resolve: Rc::new(move |request| {
                    let service = resolving.clone();
                    Box::pin(async move { service.resolve(request).await })
                }),
                profiles_for_collection: Rc::new(move || {
                    let service = reading.clone();
                    Box::pin(async move { service.profiles_for_collection().await })
                }),
                logger: logger.clone(),
            },
        );
        // Linking's routes read the module of the moment (none before the graph opened), of the graph the request names.
        let (status, counts, session) = (self.clone(), self.clone(), self.options.session.clone());
        register_knowledge_linking_routes(
            app,
            KnowledgeLinkingRoutesDeps {
                linking: Rc::new(LinkingRoutes(self.clone())),
                status: Rc::new(move |graph| Ok(status.status(status.graph_id_of(graph)?.as_deref()))),
                counts: Rc::new(move |graph| Ok(counts.counts(counts.graph_id_of(graph)?.as_deref()))),
                session_owner: Rc::new(move |session_id| session(session_id)?.owner),
                worker_routes: mode == KnowledgeRoutesMode::Local,
                logger,
            },
        );
    }
    /// `?graph=` for the user's routes (status, rebuild): a graph id or name; `None`: the default graph.
    fn graph_id_of(&self, reference: Option<&str>) -> Result<Option<String>> {
        let Some(reference) = reference.filter(|reference| !reference.is_empty()) else { return Ok(None) };
        let entry = self.registry().and_then(|registry| registry.find(reference)).ok_or_else(no_such_graph)?;
        Ok(Some(entry.info.id))
    }
    /// The graph whose run or round the worker chat belongs to (run and round ids are unique).
    fn worker_linking(&self, owner: Option<&SessionOwner>) -> Option<Rc<dyn KnowledgeLinking>> {
        self.every_opening().iter().map(|opening| opening.linking()).find(|linking| KnowledgeLinkingRouteService::is_active_worker(&**linking, owner))
    }
    fn worker_of(&self, session_id: &str) -> Rc<dyn KnowledgeLinking> {
        let owner = (self.options.session)(session_id).and_then(|session| session.owner);
        self.worker_linking(owner.as_ref()).unwrap_or_else(|| self.not_open())
    }
    fn not_open(&self) -> Rc<dyn KnowledgeLinking> {
        NoLinking::new(&self.settings, "The knowledge base is not open.")
    }
}

fn could_not_open(error: Option<&KnowledgeLastError>) -> Error {
    let message = error.map_or("unknown error", |error| &error.message);
    refused(KnowledgeErrorCode::Error, format!("The knowledge base could not be opened ({message}). See the daemon log."))
}

fn being_moved() -> Error {
    refused(KnowledgeErrorCode::Busy, "This graph is being exported or updated. Try again once that has finished.")
}

fn being_linked() -> Error {
    refused(KnowledgeErrorCode::Busy, "This graph is being linked. Update it once linking has finished.")
}

/// Refused before a graph file is uploaded or unpacked when the plugin already keeps its most graphs.
fn assert_room_for_graph(registry: &KnowledgeGraphRegistry) -> Result<()> {
    if registry.list().len() < KNOWLEDGE_GRAPHS_MAX {
        return Ok(());
    }
    let message = format!("There are already {KNOWLEDGE_GRAPHS_MAX} graphs, the most the plugin keeps. Delete one first.");
    Err(refused(KnowledgeErrorCode::Invalid, message))
}

/// What the collection views show of one profile (its name under each collection it ticks), sorted.
fn shown(profiles: &KnowledgeProfilesByCollection, profile_id: &str) -> Vec<String> {
    let of_profile = |(id, profiles): (&String, &Vec<_>)| -> Option<String> {
        let profiles: &Vec<orq_api_5::api_pkg::KnowledgeProfileRef> = profiles;
        profiles.iter().find(|profile| profile.id == profile_id).map(|profile| format!("{id}={}", profile.name))
    };
    let mut parts: Vec<String> = profiles.iter().filter_map(of_profile).collect();
    parts.sort_unstable();
    parts
}

/// The collection ids one profile ticks in a profiles-by-collection map, sorted.
fn ticked<'a>(profiles: &'a KnowledgeProfilesByCollection, profile_id: &str) -> Vec<&'a String> {
    let mut ids: Vec<&String> = profiles.iter().filter(|(_, profiles)| profiles.iter().any(|profile| profile.id == profile_id)).map(|(id, _)| id).collect();
    ids.sort_unstable();
    ids
}

/// The service as the graph routes use it.
struct GraphRoutes(Rc<KnowledgeService>);
#[async_trait(?Send)]
impl KnowledgeGraphRoutesDeps for GraphRoutes {
    fn enabled(&self) -> bool {
        self.0.settings.enabled()
    }
    async fn list(&self, session_id: Option<&str>) -> Result<KnowledgeGraphsResponse> {
        self.0.list_graphs(session_id).await
    }
    async fn create(&self, request: CreateKnowledgeGraphRequest) -> Result<KnowledgeGraphView> {
        self.0.create_graph(request).await
    }
    async fn update(&self, graph_id: &str, request: UpdateKnowledgeGraphRequest) -> Result<KnowledgeGraphView> {
        self.0.update_graph(graph_id, request).await
    }
    async fn remove(&self, graph_id: &str) -> Result<()> {
        self.0.delete_graph(graph_id).await
    }
    async fn export_graph(&self, graph_id: &str) -> Result<KnowledgeGraphExportFile> {
        self.0.export_graph(graph_id).await
    }
    async fn upload_path(&self, offer_update: bool) -> Result<String> {
        self.0.graph_upload_path(offer_update).await
    }
    async fn import_graph(&self, file: &str, offer_update: bool) -> Result<KnowledgeGraphImportResult> {
        self.0.import_graph(file, offer_update).await
    }
    async fn apply_update(&self, graph_id: &str, request: ApplyKnowledgeGraphUpdateRequest) -> Result<ApplyKnowledgeGraphUpdateResponse> {
        self.0.apply_graph_update(graph_id, request).await
    }
    async fn cancel_update(&self, graph_id: &str, preview_id: &str) -> Result<()> {
        self.0.cancel_graph_update(graph_id, preview_id).await
    }
    fn logger(&self) -> Option<Rc<dyn KnowledgeLogger>> {
        Some(self.0.logger.clone())
    }
}

/// Every graph's linking as the linking routes use it.
struct LinkingRoutes(Rc<KnowledgeService>);
#[async_trait(?Send)]
impl KnowledgeLinkingRoutePort for LinkingRoutes {
    async fn rebuild(&self, graph: Option<&str>) -> Result<()> {
        let opening = self.0.ready(self.0.graph_id_of(graph)?.as_deref()).await?;
        KnowledgeLinkingRouteService::rebuild(&*opening.linking()).await
    }
    async fn rebuild_estimate(&self, graph: Option<&str>) -> Result<KnowledgeRebuildEstimate> {
        let linking = self.0.linking(self.0.graph_id_of(graph)?.as_deref()).unwrap_or_else(|| self.0.not_open());
        KnowledgeLinkingRouteService::rebuild_estimate(&*linking).await
    }
    fn is_active_worker(&self, owner: Option<&SessionOwner>) -> bool {
        self.0.worker_linking(owner).is_some()
    }
    async fn worker_next(&self, session_id: &str, signal: Option<AbortSignal>, task_id: Option<&str>) -> Result<KnowledgeWorkerNextResponse> {
        KnowledgeLinkingRouteService::worker_next(&*self.0.worker_of(session_id), session_id, signal, task_id).await
    }
    async fn worker_submit(&self, session_id: &str, task_id: &str, answer: &str, signal: Option<AbortSignal>) -> Result<KnowledgeWorkerSubmitResponse> {
        KnowledgeLinkingRouteService::worker_submit(&*self.0.worker_of(session_id), session_id, task_id, answer, signal).await
    }
}

#[cfg(test)]
#[path = "service_test.rs"]
mod service_test;
#[cfg(test)]
#[path = "service_concepts_test.rs"]
mod service_concepts_test;
#[cfg(test)]
#[path = "service_graph_update_test.rs"]
mod service_graph_update_test;
