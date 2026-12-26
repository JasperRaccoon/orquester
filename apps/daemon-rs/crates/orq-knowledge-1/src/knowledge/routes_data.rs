//! Port of apps/daemon/src/knowledge/routes-data.ts
use async_trait::async_trait;
use fastify::Fastify;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{KnowledgeChangedEvent, KnowledgeConceptMerge, KnowledgeLinkingState, KnowledgeProfileRef, KnowledgeVisibility};
use orq_knowledge_linking_1::knowledge::ports::KnowledgeVisibilityPort;
use orq_knowledge_linking_1::knowledge::store::errors::KnowledgeLogger;
use orq_knowledge_search_1::knowledge::search::concept_merges::KnowledgeConceptMerges;
use orq_knowledge_search_1::knowledge::search::visibility::KnowledgeScope;
use orq_knowledge_search_3::knowledge::search::search::KnowledgeSearch;
use orq_knowledge_transfer_1::knowledge::store::store::KnowledgeStore;
use orq_root_3::broadcaster::EventPublisher;
use rt::{LocalBoxFuture, Result};
use std::rc::Rc;

/// Agent Profiles that include each collection id (`knowledgeCollections`), by collection id.
pub type KnowledgeProfilesByCollection = IndexMap<String, Vec<KnowledgeProfileRef>>;

/// What the data routes need. Every field is a seam the service composes (`ports.rs`).
#[derive(Clone)]
pub struct KnowledgeDataRoutesDeps {
    /// TS `settings.enabled`: every route answers 409 `KNOWLEDGE_DISABLED` while it is false.
    pub enabled: Rc<dyn Fn() -> bool>,
    /// Which graph a request is answered from.
    pub graphs: KnowledgeDataGraphs,
    pub profiles_for_collection: Rc<dyn Fn() -> LocalBoxFuture<'static, Result<KnowledgeProfilesByCollection>>>,
    /// `console` when `None`.
    pub logger: Option<Rc<dyn KnowledgeLogger>>,
}

/// TS's optional `resolve` against the fields it replaces.
#[derive(Clone)]
pub enum KnowledgeDataGraphs {
    /// One knowledge base (TS: no `resolve`).
    One(KnowledgeDataGraph),
    /// Which graph a request is for, and what its caller sees of it (multiple graphs spec, "Routes and events"): the service resolves `?graph=`, the graph that
    /// holds the entry a path names, or the caller's default graph, and answers that graph's modules. Awaited after the plugin gate; an error is the refusal
    /// answered (no such graph, the caller must name one).
    Resolve(Rc<dyn Fn(KnowledgeGraphRequest) -> LocalBoxFuture<'static, Result<KnowledgeRequestContext>>>),
}

/// The one knowledge base of [`KnowledgeDataGraphs::One`].
#[derive(Clone)]
pub struct KnowledgeDataGraph {
    pub store: Rc<KnowledgeStore>,
    pub search: Rc<KnowledgeSearch>,
    /// Awaited after the plugin gate, before the handler: resolves once `store` and `search` are open, or fails with a `KnowledgeError` (the refusal answered).
    /// `None`: they are always open.
    pub ready: Option<Rc<dyn Fn() -> LocalBoxFuture<'static, Result<()>>>>,
    pub visibility: Rc<dyn KnowledgeVisibilityPort>,
    /// TS `linking.status`: read after a save's store change was emitted (the service forwards changes to linking).
    pub linking_status: Rc<dyn Fn() -> KnowledgeLinkingState>,
    /// The `/events` broadcaster.
    pub publisher: Rc<dyn EventPublisher>,
    /// Automatic concept merges (`search/concept_merges.rs`); `None`: none to list or undo.
    pub concept_merges: Option<Rc<dyn KnowledgeConceptMergesRoutePort>>,
}

/// What a data route asks the service to resolve.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KnowledgeGraphRequest {
    /// The calling chat (an in-chat agent's principal, else the request's `sessionId`); `None`: the user.
    pub session_id: Option<String>,
    /// `?graph=`: a graph id or name; `None`: resolved from `entry_ids`, else the caller's default graph.
    pub graph: Option<String>,
    /// The entries the request is about, when its path or body names some (their graph is the one).
    pub entry_ids: Option<Vec<String>>,
}

/// One graph's modules for one request, and what the caller sees of that graph.
#[derive(Clone)]
pub struct KnowledgeRequestContext {
    pub store: Rc<KnowledgeStore>,
    pub search: Rc<KnowledgeSearch>,
    pub concept_merges: Option<Rc<dyn KnowledgeConceptMergesRoutePort>>,
    /// TS `linking.status`.
    pub linking_status: Rc<dyn Fn() -> KnowledgeLinkingState>,
    pub visibility: KnowledgeVisibility,
    /// The graph's id (an item's answer names it); `None`: the one knowledge base.
    pub graph_id: Option<String>,
    /// Publish `knowledge.changed` for this graph.
    pub changed: Rc<dyn Fn(KnowledgeChangedEvent)>,
}

/// What the concept merge routes need ([`KnowledgeConceptMerges`] satisfies it).
#[async_trait(?Send)]
pub trait KnowledgeConceptMergesRoutePort {
    fn list(&self, scope: &KnowledgeScope) -> Vec<KnowledgeConceptMerge>;
    /// False when the scope sees no such merge.
    async fn undo(&self, id: &str, scope: &KnowledgeScope) -> Result<bool>;
}
#[async_trait(?Send)]
impl KnowledgeConceptMergesRoutePort for KnowledgeConceptMerges {
    fn list(&self, scope: &KnowledgeScope) -> Vec<KnowledgeConceptMerge> {
        KnowledgeConceptMerges::list(self, scope)
    }
    async fn undo(&self, id: &str, scope: &KnowledgeScope) -> Result<bool> {
        KnowledgeConceptMerges::undo(self, id, scope).await
    }
}

/// The knowledge base's data routes (paths from `knowledge_routes`): collections, entries, items, graph, search and save, on both transports behind the usual
/// bearer hook. Every refusal is `{ code, message }`; every route refuses with 409 `KNOWLEDGE_DISABLED` while the plugin is off.
///
/// Who is asking: an in-chat agent's server-stamped principal names its session; otherwise the request's `sessionId` (body for POST, query for GET); none → the
/// user, who sees everything. Visibility is resolved per request and applied inside search and traversal. A hidden entry, concept or collection answers like an
/// unknown one, except in the collections LIST, which names every collection (with the caller's own totals) so a profile chat can choose where to save.
///
/// The one exception: an entry edit that moves the entry out of the caller's view answers the edited entry (its collections and related entries still scoped),
/// since the write landed.
///
/// Mutations publish `knowledge.changed` on the `knowledge` channel. The routes register in their own encapsulated scope, whose error handler answers Fastify's
/// refusals (bad JSON, a body over the limit, a media type with no parser) in the same shape without changing the rest of the app.
pub fn register_knowledge_data_routes(app: &Fastify, deps: KnowledgeDataRoutesDeps) {
    let _ = (app, deps);
    todo!()
}
