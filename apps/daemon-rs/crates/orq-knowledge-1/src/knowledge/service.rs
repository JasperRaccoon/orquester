//! Port of apps/daemon/src/knowledge/service.ts
//!
//! The Knowledge Graph plugin's daemon service (spec docs/superpowers/specs/2026-10-23-knowledge-graph-plugin-design.md): it composes the modules behind
//! `ports.rs` and owns their lifetimes.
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
//! Updating a copy from a graph file (spec docs/superpowers/specs/2026-12-12-knowledge-graph-update-from-file-design.md): an import whose file's graph is a copy
//! here is unpacked and compared with it, and the preview is held (one per copy, for `KNOWLEDGE_GRAPH_UPDATE_PREVIEW_TTL_MS`, dropped at stop) until it is applied
//! or cancelled. Applying refuses a preview whose copy changed since: the preview records the copy's store and a fingerprint of its entries' metadata without their
//! link state and of its collections; any save, edit, delete or collection change moves the fingerprint, and another update (or any reopening) replaces the store.
//! Linking marking entries linked or failed moves neither.
use super::graphs::KnowledgeGraphEntry;
use super::routes_data::KnowledgeProfilesByCollection;
use super::routes_linking::KnowledgeLinkingRouteService;
use super::settings::{KnowledgeSettingsAccounts, KnowledgeSettingsPlugins, KnowledgeSettingsService};
use super::visibility::{KnowledgeForSession, KnowledgeSessionVisibility};
use async_trait::async_trait;
use fastify::Fastify;
use indexmap::IndexSet;
use orq_api_5::api_pkg::{
    ApplyKnowledgeGraphUpdateRequest, ApplyKnowledgeGraphUpdateResponse, CreateKnowledgeGraphRequest, KnowledgeGraphView, KnowledgeGraphsResponse,
    KnowledgeLinkingState, KnowledgeStatus, SessionOwner, UpdateKnowledgeGraphRequest,
};
use orq_knowledge_linking_1::knowledge::install::runtime::KnowledgeRuntimePlugins;
use orq_knowledge_linking_1::knowledge::linking::context::KnowledgeLinkGraphView;
use orq_knowledge_linking_1::knowledge::linking::inbox::InboxSystemPromptFor;
use orq_knowledge_linking_1::knowledge::ports::{
    KnowledgeLinkingPort, KnowledgePairChecksPort, KnowledgeRoundTaskSource, KnowledgeRuntimePort, KnowledgeSettingsPort, KnowledgeVectorIndex,
};
use orq_knowledge_linking_1::knowledge::routes_graphs::{KnowledgeGraphExportFile, KnowledgeGraphImportResult};
use orq_knowledge_linking_1::knowledge::store::errors::KnowledgeLogger;
use orq_knowledge_linking_2::knowledge::linking::service::{KnowledgeLinkingEvents, KnowledgeLinkingService, KnowledgeLinkingSharedTurn};
use orq_knowledge_search_1::knowledge::search::concept_vectors::ConceptVectors;
use orq_knowledge_search_1::knowledge::search::graph::KnowledgeGraph;
use orq_knowledge_search_1::knowledge::search::visibility::KnowledgeScope;
use orq_knowledge_search_2::knowledge::search::cluster_labels::ClusterDescription;
use orq_knowledge_search_2::knowledge::search::similarity::KnowledgeSimilarityStore;
use orq_knowledge_search_3::knowledge::search::search::{KnowledgeSearch, KnowledgeSearchStore};
use orq_knowledge_transfer_1::knowledge::search::embedder::KnowledgeEmbedderSource;
use orq_knowledge_transfer_1::knowledge::store::store::KnowledgeStore;
use orq_session_profiles_1::session_profiles::store::SessionProfileReader;
use rt::events::Subscription;
use rt::{LocalBoxFuture, Promise, Result};
use std::rc::Rc;

/// The `/events` broadcaster (`Broadcaster` satisfies it).
pub use orq_root_3::broadcaster::EventPublisher as KnowledgePublisher;

/// How long the Agent Profile read behind the collection views is reused (profile events clear it at once).
pub const KNOWLEDGE_PROFILES_CACHE_MS: i64 = 60_000;

/// What [`KnowledgeLinking::without_runs`] runs; it keeps its own result (TS's `T`).
pub type KnowledgeWithoutRunsTask = Box<dyn FnOnce() -> LocalBoxFuture<'static, Result<()>>>;

/// What the service runs of the linking module ([`KnowledgeLinkingService`] is it). `pair_checks` and `gap_queued` are phase 2's seams for insights (the spec's
/// "Shared seams"). `status` and `entries_changed` are its [`KnowledgeLinkingPort`].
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
    let _ = (store, graph, search, concepts);
    todo!()
}

/// A similarity cluster as its naming task shows it (`cluster_labels.rs`): member titles in the order given (most central first) with syntheses last (hub notes that
/// cite every topic), the concepts at least two members share (by count; authors left out), and the names the label must not be alone (authors, handles, entity
/// concepts). `None` when no member exists.
pub fn describe_cluster(
    store: &dyn KnowledgeSimilarityStore,
    graph: &KnowledgeGraph,
    member_ids: &[String],
    scope: &KnowledgeScope,
) -> Option<ClusterDescription> {
    let _ = (store, graph, member_ids, scope);
    todo!()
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
    _state: (),
}
impl KnowledgeService {
    pub fn new(options: KnowledgeServiceOptions) -> Rc<Self> {
        let _ = options;
        todo!()
    }

    // Lifecycle

    /// Follow the plugin record, the runtime and the Agent Profiles, and open the graphs when the plugin is on (each graph's linking then loads its concept graph and
    /// resumes). Call after `PluginsService::start` and once the daemon's in-process API exists (linking's worker chats use it). Never fails.
    pub async fn start(self: &Rc<Self>) {
        todo!()
    }
    /// Stop following everything; per graph, linking stops first (its child is stopped, its chats left running), then search and the store; the embedder last.
    /// Starts at once, awaited or not. Idempotent (the same promise); never fails.
    pub fn stop(self: &Rc<Self>) -> Promise<()> {
        todo!()
    }
    /// Every opening and profile event queued so far has been handled, and search is idle (tests).
    pub async fn settled(&self) {
        todo!()
    }
    /// The graphs as the registry lists them (the default graph first); none until the plugin was first on.
    pub fn graphs(&self) -> Vec<KnowledgeGraphEntry> {
        todo!()
    }
    /// The graph a request that names none is answered from; `None` until the plugin was first on.
    pub fn default_graph_id(&self) -> Option<String> {
        todo!()
    }
    /// A graph's linking module; `None` until it opened.
    pub fn linking(&self, graph_id: Option<&str>) -> Option<Rc<dyn KnowledgeLinking>> {
        let _ = graph_id;
        todo!()
    }
    /// The LLM pair checks a graph's linking recorded (phase 2 spec, "Pair checks"), for insights: none until the graph opened or without linking. Read it per use: an
    /// opening's linking can be replaced.
    pub fn pair_checks(&self, graph_id: Option<&str>) -> Rc<dyn KnowledgePairChecksPort> {
        let _ = graph_id;
        todo!()
    }
    /// Entries link gaps queued for re-linking (an insights gap's `queued`): none until the graph opened.
    pub fn gap_queued(&self, graph_id: Option<&str>) -> IndexSet<String> {
        let _ = graph_id;
        todo!()
    }

    // Graphs (multiple graphs spec)

    /// `GET knowledge_routes::GRAPHS`: every graph for the user; for a chat, the graphs it knows.
    pub async fn list_graphs(self: &Rc<Self>, session_id: Option<&str>) -> Result<KnowledgeGraphsResponse> {
        let _ = session_id;
        todo!()
    }
    /// A new graph, opened.
    pub async fn create_graph(self: &Rc<Self>, request: CreateKnowledgeGraphRequest) -> Result<KnowledgeGraphView> {
        let _ = request;
        todo!()
    }
    /// Rename a graph, change its description or subject, or its switch.
    pub async fn update_graph(self: &Rc<Self>, graph_id: &str, request: UpdateKnowledgeGraphRequest) -> Result<KnowledgeGraphView> {
        let _ = (graph_id, request);
        todo!()
    }
    /// Delete a graph for good: its record is marked, its modules closed (a run in flight is cancelled), then its files removed.
    pub async fn delete_graph(self: &Rc<Self>, graph_id: &str) -> Result<()> {
        let _ = graph_id;
        todo!()
    }
    /// A graph's file (`transfer/graph_file.rs`; the graph by id or name), written to a scratch path the caller sends and then discards. Refused while the graph has a
    /// linking run recorded; no run starts on it meanwhile. The graph itself is not changed.
    pub async fn export_graph(self: &Rc<Self>, graph_ref: &str) -> Result<KnowledgeGraphExportFile> {
        let _ = graph_ref;
        todo!()
    }
    /// A scratch path for a graph file being uploaded (its directory exists); [`import_graph`](Self::import_graph) reads it, the caller removes it. Refused at the most
    /// graphs, unless the client can be offered an update (which adds no graph): its import is refused once the file is known to make a new one.
    pub async fn graph_upload_path(self: &Rc<Self>, offer_update: bool) -> Result<String> {
        let _ = offer_update;
        todo!()
    }
    /// A graph file: a NEW graph, or, when its graph is a copy here and the client can show an update (`offer_update`), the update's preview.
    ///
    /// A new graph is unpacked and checked where no graph is read from, given its baseline (what it received, for its later updates), then made a graph in one step and
    /// opened. Always private, and no Agent Profile selects anything of it: its collections arrive under new ids. Its entry ids are the file's (the concept graph names
    /// them), so a file whose graph is already on this server is refused. Nothing is left behind by a refusal, and no other graph is touched.
    pub async fn import_graph(self: &Rc<Self>, file: &str, offer_update: bool) -> Result<KnowledgeGraphImportResult> {
        let _ = (file, offer_update);
        todo!()
    }
    /// Apply a held preview to its copy (update-from-file spec, "Applying"). Refused when the preview is gone, expired or of another graph (404), when the copy changed
    /// since it was made (409 `KNOWLEDGE_INVALID`), or while the copy has a linking run recorded (409 `KNOWLEDGE_BUSY`); no run starts on the copy from the check to the
    /// swap. The new directory is built beside the copy, then swapped in on the opening queue: the copy's modules close, the registry swaps the directories, the modules
    /// reopen. A failure before the swap leaves the copy as it was, and open. The preview is dropped either way.
    pub async fn apply_graph_update(
        self: &Rc<Self>,
        graph_id: &str,
        request: ApplyKnowledgeGraphUpdateRequest,
    ) -> Result<ApplyKnowledgeGraphUpdateResponse> {
        let _ = (graph_id, request);
        todo!()
    }
    /// Drop a preview and its unpacked file without updating; one already gone (or of another graph) is no error.
    pub async fn cancel_graph_update(self: &Rc<Self>, graph_id: &str, preview_id: &str) -> Result<()> {
        let _ = (graph_id, preview_id);
        todo!()
    }

    // Status and events

    /// A graph's linking state: linking's own, or why there is none yet.
    pub fn linking_status(&self, graph_id: Option<&str>) -> KnowledgeLinkingState {
        let _ = graph_id;
        todo!()
    }
    /// `GET knowledge_routes::STATUS`: one graph's counts and linking state (zero before the plugin was first on). What loading the graphs had to repair (a lost record)
    /// is the default graph's `last_error` until a newer error replaces it.
    pub fn status(&self, graph_id: Option<&str>) -> KnowledgeStatus {
        let _ = graph_id;
        todo!()
    }

    // Agent Profiles

    /// The Agent Profiles that include each collection (and select each graph), for the views; read at most once a minute, and again after any profile event.
    pub async fn profiles_for_collection(self: &Rc<Self>) -> Result<KnowledgeProfilesByCollection> {
        todo!()
    }

    // Routes

    /// Declares every knowledge route on one app (settings, graphs, data, linking). The worker routes are the unix-socket app's only: a worker chat's tools reach them
    /// through that app's in-process client with the agent's principal, which is all the worker routes accept.
    pub fn register_routes(self: &Rc<Self>, app: &Fastify, mode: KnowledgeRoutesMode) {
        let _ = (app, mode);
        todo!()
    }
}
