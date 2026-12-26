//! Port of apps/daemon/src/knowledge/routes-data.ts
use async_trait::async_trait;
use fastify::{Fastify, Payload, Reply, Request, RouteOptions};
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    CreateKnowledgeCollectionRequest, KNOWLEDGE_CHANGED_EVENT, KNOWLEDGE_CHANNEL, KNOWLEDGE_COLORS, KNOWLEDGE_FILTER_MAX_VALUES, KNOWLEDGE_GRAPH_MAX_NODES,
    KNOWLEDGE_MERGE_MAX_ENTRIES, KNOWLEDGE_SEARCH_MAX_LIMIT, KNOWLEDGE_SIMILAR_MAX_EXAMPLES, KNOWLEDGE_SIMILARITY_GRAPH_MAX_K,
    KNOWLEDGE_SIMILARITY_GRAPH_MAX_NODES, KnowledgeChangedEvent, KnowledgeCollection, KnowledgeCollectionView, KnowledgeCollectionsResponse,
    KnowledgeConceptMerge, KnowledgeConceptMergesResponse, KnowledgeEntriesQuery, KnowledgeEntryDetail, KnowledgeErrorCode, KnowledgeFacetsRequest,
    KnowledgeFacetsResponse, KnowledgeGraphQuery, KnowledgeLinkingState, KnowledgeMergeRequest, KnowledgeMergeResponse, KnowledgeProfileRef,
    KnowledgeSaveLinking, KnowledgeSaveRequest, KnowledgeSaveResponse, KnowledgeSaveStatus, KnowledgeSearchRequest, KnowledgeSearchSort,
    KnowledgeSimilarityGraphQuery, KnowledgeVisibility, UpdateKnowledgeCollectionRequest, UpdateKnowledgeEntryRequest, knowledge_routes,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::CallerPrincipal;
use orq_knowledge_linking_1::knowledge::ports::{KnowledgeEntryChangeKind, KnowledgeEntryMirror, KnowledgeStorePort, KnowledgeVisibilityPort};
use orq_knowledge_linking_1::knowledge::store::errors::{KnowledgeError, KnowledgeLogger, knowledge_framework_error};
use orq_knowledge_search_1::knowledge::search::concept_merges::KnowledgeConceptMerges;
use orq_knowledge_search_1::knowledge::search::facets::compute_knowledge_facets;
use orq_knowledge_search_1::knowledge::search::filters::{entry_matches_filter, parse_knowledge_filters};
use orq_knowledge_search_1::knowledge::search::visibility::{KnowledgeScope, entry_in_scope};
use orq_knowledge_search_2::knowledge::search::similarity::KnowledgeSimilarityGraphOptions;
use orq_knowledge_search_3::knowledge::search::insights::{KNOWLEDGE_INSIGHTS_MAX_LIMIT, KnowledgeInsightsListOptions};
use orq_knowledge_search_3::knowledge::search::search::{KnowledgeEntryDetailOptions, KnowledgeSearch};
use orq_knowledge_transfer_1::knowledge::store::store::KnowledgeStore;
use orq_root_3::broadcaster::EventPublisher;
use rt::console::console;
use rt::json::{self, Value};
use rt::{Error, LocalBoxFuture, Result, num, re, str16};
use serde::de::DeserializeOwned;
use serde_json::json;
use std::rc::Rc;
use zod::{Schema, z};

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

/// A save can carry `KNOWLEDGE_SAVE_MAX_ENTRIES` bodies of `KNOWLEDGE_ENTRY_MAX_BYTES`, JSON-escaped.
const SAVE_BODY_LIMIT: i64 = 32 * 1024 * 1024;
const ENTRY_BODY_LIMIT: i64 = 2 * 1024 * 1024;

// Request shapes (the store and search check limits and meaning). A field an agent may also send as `null` is `nullish` (read as absent).

fn session_id() -> Schema {
    z::string().min(1).max(200).optional()
}

fn color() -> Schema {
    z::enum_(KNOWLEDGE_COLORS.iter().map(|color| color.as_str())).optional()
}

fn int_from_query(min: usize, max: usize) -> Schema {
    z::union([z::number(), z::string().regex(re!(r"^\d+$")).message("must be a whole number")])
        .transform(|value| num::number_value(&value))
        .pipe(z::number().int().min(min as f64).max(max as f64))
        .optional()
}

fn nullable_text() -> Schema {
    z::string().nullable().optional()
}

fn optional_text() -> Schema {
    z::string().nullish()
}

fn filter_values() -> Schema {
    z::array(z::string().max(200)).max(KNOWLEDGE_FILTER_MAX_VALUES).nullish()
}

/// ISO dates are checked by the search's filter parser (`search/filters.rs`), which says what is wrong.
fn iso_bound() -> Schema {
    z::string().max(40).nullish()
}

fn example_list() -> Schema {
    z::array(z::string().max(100)).max(KNOWLEDGE_SIMILAR_MAX_EXAMPLES).nullish()
}

/// A filter list on the query string, comma-separated or a JSON array (`search/filters.rs` splits and checks it). Room for the most values at ~200 characters each in
/// the JSON form: every character escaped to two (quotes, backslashes), plus each value's quotes and comma, plus the brackets.
fn filter_list_param() -> Schema {
    z::string().max(KNOWLEDGE_FILTER_MAX_VALUES * (2 * 200 + 3) + 2).optional()
}

zod::schema! {
    static CREATE_COLLECTION_SCHEMA = z::object([
        ("name", z::string()),
        ("description", z::string().optional()),
        ("color", color()),
    ]);
    static UPDATE_COLLECTION_SCHEMA = z::object([
        ("name", z::string().optional()),
        ("description", z::string().optional()),
        ("color", color()),
    ]);
    static UPDATE_ENTRY_SCHEMA = z::object([
        ("title", z::string().optional()),
        ("body", z::string().optional()),
        ("kind", z::string().optional()),
        ("author", nullable_text()),
        ("handle", nullable_text()),
        ("url", nullable_text()),
        ("postedAt", nullable_text()),
        ("collections", z::array(z::string()).optional()),
    ]);
    // The store checks the rest (distinct ids, keep among them, title and text limits).
    static MERGE_ENTRIES_SCHEMA = z::object([
        ("ids", z::array(z::string().min(1).max(200)).min(2).max(KNOWLEDGE_MERGE_MAX_ENTRIES)),
        ("keep", z::string().min(1).max(200).optional()),
        ("title", z::string().optional()),
        ("body", z::string().optional()),
        ("sessionId", session_id()),
    ]);
    static SAVE_SCHEMA = z::object([
        (
            "entries",
            z::array(z::object([
                ("body", z::string()),
                ("title", optional_text()),
                ("kind", optional_text()),
                ("author", optional_text()),
                ("handle", optional_text()),
                ("url", optional_text()),
                ("postedAt", optional_text()),
                ("collections", z::array(z::string())),
            ])),
        ),
        ("newCollections", z::array(z::object([("name", z::string()), ("description", z::string())])).nullish()),
        ("sessionId", session_id()),
    ]);
    static SEARCH_SCHEMA = z::object([
        ("query", z::string().nullish()),
        ("collections", z::array(z::string()).nullish()),
        ("limit", z::number().int().min(1).max(KNOWLEDGE_SEARCH_MAX_LIMIT as f64).nullish()),
        (
            "filters",
            z::object([
                ("kinds", filter_values()),
                ("authors", filter_values()),
                ("years", filter_values()),
                ("postedAfter", iso_bound()),
                ("postedBefore", iso_bound()),
                ("savedAfter", iso_bound()),
                ("savedBefore", iso_bound()),
            ])
            .nullish(),
        ),
        ("similarTo", example_list()),
        ("unlike", example_list()),
        ("sort", z::enum_(KnowledgeSearchSort::ALL.iter().map(|sort| sort.as_str())).nullish()),
        ("diverse", z::boolean().nullish()),
        ("cursor", z::string().min(1).max(500).nullish()),
        ("facets", z::boolean().nullish()),
        ("sessionId", session_id()),
    ]);
    static ENTRIES_QUERY_SCHEMA = z::object([
        ("collection", z::string().min(1).optional()),
        ("cursor", z::string().min(1).max(500).optional()),
        ("limit", int_from_query(1, 1_000)),
        ("kinds", filter_list_param()),
        ("authors", filter_list_param()),
        ("years", filter_list_param()),
        ("postedAfter", z::string().max(40).optional()),
        ("postedBefore", z::string().max(40).optional()),
        ("savedAfter", z::string().max(40).optional()),
        ("savedBefore", z::string().max(40).optional()),
        ("sessionId", session_id()),
    ]);
    static GRAPH_QUERY_SCHEMA = z::object([
        ("collections", z::string().optional()),
        ("focus", z::string().min(1).max(300).optional()),
        ("depth", int_from_query(1, 3)),
        ("limit", int_from_query(1, KNOWLEDGE_GRAPH_MAX_NODES)),
        ("sessionId", session_id()),
    ]);
    static FACETS_SCHEMA = z::object([
        ("collections", z::array(z::string()).nullish()),
        (
            "filters",
            z::object([
                ("kinds", z::array(z::string()).optional()),
                ("authors", z::array(z::string()).optional()),
                ("years", z::array(z::string()).optional()),
                ("postedAfter", z::string().optional()),
                ("postedBefore", z::string().optional()),
                ("savedAfter", z::string().optional()),
                ("savedBefore", z::string().optional()),
            ])
            .nullish(),
        ),
        ("sessionId", session_id()),
    ]);
    static SIMILARITY_GRAPH_QUERY_SCHEMA = z::object([
        ("collections", z::string().optional()),
        ("k", int_from_query(1, KNOWLEDGE_SIMILARITY_GRAPH_MAX_K)),
        ("limit", int_from_query(1, KNOWLEDGE_SIMILARITY_GRAPH_MAX_NODES)),
        ("sessionId", session_id()),
    ]);
    static INSIGHTS_QUERY_SCHEMA = z::object([
        ("collections", z::string().optional()),
        ("limit", int_from_query(1, KNOWLEDGE_INSIGHTS_MAX_LIMIT)),
        ("sessionId", session_id()),
    ]);
    static SESSION_QUERY_SCHEMA = z::object([("sessionId", session_id())]);
    // `?graph=` on any data route: a graph id or name (a name is at most KNOWLEDGE_GRAPH_NAME_MAX characters).
    static GRAPH_QUERY_PARAM = z::string().min(1).max(200);
}

/// `value ?? {}` as `schema` reads it.
fn parse<T: DeserializeOwned>(schema: &Schema, value: Option<Value>, what: &str) -> Result<T> {
    let value = value.filter(|value| !value.is_null()).unwrap_or_else(|| json!({}));
    let parsed = schema.safe_parse(&value).map_err(|error| {
        let issue = error.first();
        let place = issue.filter(|issue| !issue.path.is_empty()).map_or_else(String::new, |issue| format!("{}: ", issue.path_join(".")));
        let message = issue.map_or("invalid", |issue| &issue.message);
        KnowledgeError::new(KnowledgeErrorCode::Invalid, format!("Invalid {what} — {place}{message}."))
    })?;
    json::from_value(parsed)
}

/// A query as `schema` reads it, beside its `sessionId`.
fn parse_query<T: DeserializeOwned>(schema: &Schema, request: &Request) -> Result<(T, Option<String>)> {
    let query: Value = parse(schema, Some(request.query().to_value()), "query")?;
    let session_id = json::get_str(&query, &["sessionId"]).map(str::to_owned);
    Ok((json::from_value(query)?, session_id))
}

/// `?sessionId=`.
fn session_of(request: &Request) -> Result<Option<String>> {
    parse_query::<Value>(&SESSION_QUERY_SCHEMA, request).map(|(_, session_id)| session_id)
}

fn not_found(message: impl Into<String>) -> Error {
    KnowledgeError::new(KnowledgeErrorCode::NotFound, message).into()
}

/// The calling chat: an in-chat agent's server-stamped principal, else the request's `sessionId`; `None`: the user.
fn caller_of(request: &Request, requested: Option<&str>) -> Option<String> {
    match request.get::<CallerPrincipal>("principal") {
        Some(CallerPrincipal::Agent(agent)) => Some(agent.thread_id),
        _ => requested.map(str::to_owned),
    }
}

impl KnowledgeRequestContext {
    fn scope(&self) -> KnowledgeScope {
        self.search.scope(&self.visibility, None)
    }
    /// The caller's scope, narrowed by collection refs (ids or names); none: not narrowed.
    fn narrowed(&self, refs: &[String]) -> Result<KnowledgeScope> {
        let narrow = if refs.is_empty() { None } else { Some(self.search.resolve_visible(refs, &self.visibility, true)?) };
        Ok(self.search.scope(&self.visibility, narrow.as_deref()))
    }
    fn entry_counts(&self) -> IndexMap<String, i64> {
        let mut counts = IndexMap::new();
        for meta in self.store.list_meta().iter() {
            for id in &meta.collections {
                *counts.entry(id.clone()).or_default() += 1;
            }
        }
        counts
    }
    /// A collection the caller can see, or NOT_FOUND.
    fn visible_collection(&self, id: &str) -> Result<KnowledgeCollection> {
        let seen = match &self.visibility {
            KnowledgeVisibility::All => true,
            KnowledgeVisibility::Collections { ids } => ids.iter().any(|seen| seen == id),
        };
        self.store.get_collection(id).filter(|_| seen).ok_or_else(|| not_found("No such collection."))
    }
    /// An entry the caller can see, or NOT_FOUND.
    fn visible_entry(&self, id: &str) -> Result<()> {
        let seen = self.store.get_meta(id).is_some_and(|meta| entry_in_scope(&meta, &self.scope()));
        if seen { Ok(()) } else { Err(not_found("No such entry.")) }
    }
    async fn entry_detail(&self, id: &str, even_if_hidden: bool) -> Result<KnowledgeEntryDetail> {
        let detail = self.search.entry_detail(id, &self.visibility, KnowledgeEntryDetailOptions { even_if_hidden }).await?;
        detail.ok_or_else(|| not_found("No such entry."))
    }
    fn publish(&self, event: KnowledgeChangedEvent) {
        (self.changed)(event);
    }
}

fn collection_view(collection: KnowledgeCollection, counts: &IndexMap<String, i64>, by_collection: &KnowledgeProfilesByCollection) -> KnowledgeCollectionView {
    KnowledgeCollectionView {
        entry_count: counts.get(&collection.id).copied().unwrap_or_default(),
        profiles: by_collection.get(&collection.id).cloned().unwrap_or_default(),
        collection,
    }
}

/// A comma-separated list of collection refs.
fn refs_of(collections: Option<&str>) -> Vec<String> {
    collections.unwrap_or_default().split(',').map(str16::trim).filter(|part| !part.is_empty()).map(str::to_owned).collect()
}

fn collections_changed() -> KnowledgeChangedEvent {
    KnowledgeChangedEvent { collections: Some(true), ..KnowledgeChangedEvent::default() }
}

#[derive(Clone)]
struct Routes {
    deps: Rc<KnowledgeDataRoutesDeps>,
    logger: Rc<dyn KnowledgeLogger>,
}
impl Routes {
    fn fail(&self, reply: &Reply, error: &Error) -> Result<Payload> {
        if let Some(refused) = error.downcast_ref::<KnowledgeError>() {
            return reply.code(refused.status.into()).send(json!({ "code": refused.code, "message": refused.message }));
        }
        self.logger.error(&format!("knowledge: a request failed ({})", error.message()));
        reply.code(500).send(json!({ "code": KnowledgeErrorCode::Error, "message": "The knowledge request failed." }))
    }
    /// The plugin gate, then the handler; every error answers `{ code, message }`.
    fn handle<F: Future<Output = Result<Payload>> + 'static>(
        &self,
        run: impl Fn(Self, Request, Reply) -> F + 'static,
    ) -> impl Fn(Request, Reply) -> LocalBoxFuture<'static, Result<Payload>> + 'static {
        let (routes, run) = (self.clone(), Rc::new(run));
        move |request, reply| {
            let (routes, run) = (routes.clone(), run.clone());
            Box::pin(async move {
                let answered = if (routes.deps.enabled)() {
                    run(routes.clone(), request, reply.clone()).await
                } else {
                    Err(KnowledgeError::new(KnowledgeErrorCode::Disabled, "The Knowledge Graph plugin is off. Turn it on in Settings → Plugins.").into())
                };
                answered.or_else(|error| routes.fail(&reply, &error))
            })
        }
    }
    /// The graph the request is for and what its caller sees of it: `?graph=`, else the graph of `entry_ids`, else the caller's default graph. Without a resolver, the
    /// one knowledge base.
    async fn context(&self, request: &Request, requested: Option<&str>, entry_ids: Option<Vec<String>>) -> Result<KnowledgeRequestContext> {
        let session_id = caller_of(request, requested);
        let one = match &self.deps.graphs {
            KnowledgeDataGraphs::Resolve(resolve) => {
                let raw = request.query().to_value().get("graph").cloned();
                let graph = raw.map(|raw| parse(&GRAPH_QUERY_PARAM, Some(raw), "graph")).transpose()?;
                return resolve(KnowledgeGraphRequest { session_id, graph, entry_ids }).await;
            }
            KnowledgeDataGraphs::One(one) => one,
        };
        if let Some(ready) = &one.ready {
            ready().await?;
        }
        let publisher = one.publisher.clone();
        Ok(KnowledgeRequestContext {
            store: one.store.clone(),
            search: one.search.clone(),
            concept_merges: one.concept_merges.clone(),
            linking_status: one.linking_status.clone(),
            visibility: one.visibility.for_session(session_id.as_deref()).await?,
            graph_id: None,
            changed: Rc::new(move |event| publisher.publish(KNOWLEDGE_CHANNEL, KNOWLEDGE_CHANGED_EVENT, json::to_value(&event))),
        })
    }
    async fn profiles(&self) -> KnowledgeProfilesByCollection {
        (self.deps.profiles_for_collection)().await.unwrap_or_else(|error| {
            self.logger.warn(&format!("knowledge: could not read which profiles see each collection ({})", error.message()));
            KnowledgeProfilesByCollection::new()
        })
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
    app.register(|scope| async move {
        register_data_routes(&scope, &Routes { logger: deps.logger.clone().unwrap_or_else(console), deps: Rc::new(deps) });
        Ok(())
    });
}

fn register_data_routes(app: &Fastify, routes: &Routes) {
    let on_error = routes.clone();
    app.set_error_handler(move |error, _request, reply| {
        let routes = on_error.clone();
        async move { routes.fail(&reply, &knowledge_framework_error(&error).map_or(error, Error::from)) }
    });

    // Collections

    app.get(
        knowledge_routes::COLLECTIONS,
        routes.handle(|routes, request, _reply| async move {
            let session = session_of(&request)?;
            let ctx = routes.context(&request, session.as_deref(), None).await?;
            let scope = ctx.scope();
            let by_collection = routes.profiles().await;
            let counts = ctx.entry_counts();
            let metas = ctx.store.list_meta();
            let unfiled = metas.iter().filter(|meta| !meta.collections.iter().any(|id| scope.known.contains(id))).count();
            // Every collection, whoever asks: a profile chat chooses where to save from this list and may save into collections it cannot see (spec goal 3, "Agent
            // tools"). Names and counts are not the entries; the totals below are the caller's.
            Ok(Payload::json(&KnowledgeCollectionsResponse {
                collections: ctx.store.list_collections().into_iter().map(|collection| collection_view(collection, &counts, &by_collection)).collect(),
                unfiled_count: if ctx.visibility == KnowledgeVisibility::All { unfiled as i64 } else { 0 },
                total_entries: metas.iter().filter(|meta| entry_in_scope(meta, &scope)).count() as i64,
            }))
        }),
    );

    app.post(
        knowledge_routes::COLLECTIONS,
        routes.handle(|routes, request, reply| async move {
            let body: CreateKnowledgeCollectionRequest = parse(&CREATE_COLLECTION_SCHEMA, request.body_value(), "collection")?;
            let ctx = routes.context(&request, None, None).await?;
            let created = ctx.store.create_collection(body).await?;
            ctx.publish(collections_changed());
            let counts = ctx.entry_counts();
            reply.code(201).send_json(&collection_view(created, &counts, &routes.profiles().await))
        }),
    );

    let collection_path = format!("{}/:id", knowledge_routes::COLLECTIONS);

    app.get(
        &collection_path,
        routes.handle(|routes, request, _reply| async move {
            let session = session_of(&request)?;
            let id = request.param("id");
            let ctx = routes.context(&request, session.as_deref(), Some(vec![id.to_owned()])).await?;
            let collection = ctx.visible_collection(id)?;
            let counts = ctx.entry_counts();
            Ok(Payload::json(&collection_view(collection, &counts, &routes.profiles().await)))
        }),
    );

    app.patch(
        &collection_path,
        routes.handle(|routes, request, _reply| async move {
            let id = request.param("id");
            let session = session_of(&request)?;
            let ctx = routes.context(&request, session.as_deref(), Some(vec![id.to_owned()])).await?;
            ctx.visible_collection(id)?;
            let body: UpdateKnowledgeCollectionRequest = parse(&UPDATE_COLLECTION_SCHEMA, request.body_value(), "collection")?;
            let updated = ctx.store.update_collection(id, body).await?;
            ctx.publish(collections_changed());
            let counts = ctx.entry_counts();
            Ok(Payload::json(&collection_view(updated, &counts, &routes.profiles().await)))
        }),
    );

    app.delete(
        &collection_path,
        routes.handle(|routes, request, reply| async move {
            let id = request.param("id");
            let session = session_of(&request)?;
            let ctx = routes.context(&request, session.as_deref(), Some(vec![id.to_owned()])).await?;
            ctx.visible_collection(id)?;
            let metas = ctx.store.list_meta();
            let relabelled: Vec<String> = metas.iter().filter(|meta| meta.collections.iter().any(|filed| filed == id)).map(|meta| meta.id.clone()).collect();
            ctx.store.delete_collection(id).await?;
            let origin = rt::Origin::ordered(&["graphId", "collections"]);
            ctx.publish(KnowledgeChangedEvent { entry_ids: (!relabelled.is_empty()).then_some(relabelled), origin, ..collections_changed() });
            reply.code(204).send(())
        }),
    );

    // Entries

    app.get(
        knowledge_routes::ENTRIES,
        routes.handle(|routes, request, _reply| async move {
            let (query, session) = parse_query::<KnowledgeEntriesQuery>(&ENTRIES_QUERY_SCHEMA, &request)?;
            let ctx = routes.context(&request, session.as_deref(), None).await?;
            Ok(Payload::json(&ctx.search.list_entries(&query, &ctx.visibility).await?))
        }),
    );

    let entry_path = format!("{}/:id", knowledge_routes::ENTRIES);

    app.get(
        &entry_path,
        routes.handle(|routes, request, _reply| async move {
            let session = session_of(&request)?;
            let id = request.param("id");
            let ctx = routes.context(&request, session.as_deref(), Some(vec![id.to_owned()])).await?;
            Ok(Payload::json(&ctx.entry_detail(id, false).await?))
        }),
    );

    let entry_body = || RouteOptions { body_limit: Some(ENTRY_BODY_LIMIT), ..RouteOptions::default() };

    app.patch_with(
        &entry_path,
        entry_body(),
        routes.handle(|routes, request, _reply| async move {
            let id = request.param("id");
            let session = session_of(&request)?;
            let ctx = routes.context(&request, session.as_deref(), Some(vec![id.to_owned()])).await?;
            ctx.visible_entry(id)?;
            let body: UpdateKnowledgeEntryRequest = parse(&UPDATE_ENTRY_SCHEMA, request.body_value(), "entry update")?;
            let before = ctx.store.get_meta(id).ok_or_else(|| not_found("No such entry."))?;
            let after = ctx.store.update_entry(id, body).await?.meta;
            if after.updated_at != before.updated_at {
                ctx.search.index_entries(&[id.to_owned()]).await?;
                let refiled = (after.collections != before.collections).then_some(true);
                ctx.publish(KnowledgeChangedEvent { entry_ids: Some(vec![id.to_owned()]), collections: refiled, ..KnowledgeChangedEvent::default() });
            }
            // The edit landed even when it moved the entry out of the caller's view: answer it (only this entry; its collections and related entries stay scoped), not
            // a 404.
            Ok(Payload::json(&ctx.entry_detail(id, true).await?))
        }),
    );

    app.delete(
        &entry_path,
        routes.handle(|routes, request, reply| async move {
            let id = request.param("id");
            let session = session_of(&request)?;
            let ctx = routes.context(&request, session.as_deref(), Some(vec![id.to_owned()])).await?;
            ctx.visible_entry(id)?;
            ctx.store.delete_entry(id).await?;
            ctx.publish(KnowledgeChangedEvent { entry_ids: Some(vec![id.to_owned()]), ..collections_changed() });
            reply.code(204).send(())
        }),
    );

    // Merge: the kept entry edited as a PATCH edits it, the others deleted as DELETE deletes them, in one step. Every id must be visible (a hidden one answers like an
    // unknown one, naming it); the store checks the rest before it changes anything.
    app.post_with(
        knowledge_routes::ENTRIES_MERGE,
        entry_body(),
        routes.handle(|routes, request, _reply| async move {
            let body: KnowledgeMergeRequest = parse(&MERGE_ENTRIES_SCHEMA, request.body_value(), "merge")?;
            // Every id must be in one graph: one held by another graph answers like an unknown one.
            let ctx = routes.context(&request, body.session_id.as_deref(), Some(body.ids.clone())).await?;
            let scope = ctx.scope();
            for id in &body.ids {
                if !ctx.store.get_meta(id).is_some_and(|meta| entry_in_scope(&meta, &scope)) {
                    return Err(not_found(format!("No such entry: {}.", str16::slice(id, 0, 80))));
                }
            }
            let outcome = ctx.store.merge_entries(KnowledgeMergeRequest { session_id: None, ..body }).await?;
            let kept_id = outcome.kept.meta.id;
            if outcome.kept_changed {
                ctx.search.index_entries(std::slice::from_ref(&kept_id)).await?;
            }
            let touched: Vec<String> = outcome.kept_changed.then(|| kept_id.clone()).into_iter().chain(outcome.deleted.iter().cloned()).collect();
            if !touched.is_empty() {
                let collections = (!outcome.deleted.is_empty() || outcome.collections_changed).then_some(true);
                ctx.publish(KnowledgeChangedEvent { entry_ids: Some(touched), collections, ..KnowledgeChangedEvent::default() });
            }
            if !outcome.not_deleted.is_empty() {
                let kept = if outcome.kept_changed { format!("{kept_id} was updated") } else { format!("{kept_id} was kept unchanged") };
                let deleted = if outcome.deleted.is_empty() { "deleted none".to_owned() } else { format!("deleted {}", outcome.deleted.join(", ")) };
                let left: Vec<String> = outcome.not_deleted.iter().map(|item| format!("{} ({})", item.id, item.message)).collect();
                let left = left.join(", ");
                let message = format!("The merge stopped part-way: {kept}; {deleted}; still there: {left}. Delete those to finish.");
                return Err(KnowledgeError::new(KnowledgeErrorCode::Error, message).into());
            }
            // The merge only adds collections to the kept entry, so it stays visible; answer it as an edit does.
            Ok(Payload::json(&KnowledgeMergeResponse { kept: ctx.entry_detail(&kept_id, true).await?, deleted: outcome.deleted }))
        }),
    );

    // Items and the graph

    app.get(
        &format!("{}:id", knowledge_routes::item("")),
        routes.handle(|routes, request, _reply| async move {
            let session = session_of(&request)?;
            let id = request.param("id");
            // An entry id names its graph; a concept id is read in the graph asked for (or the caller's default).
            let ctx = routes.context(&request, session.as_deref(), Some(vec![id.to_owned()])).await?;
            let mut item = ctx.search.item(id, &ctx.visibility).await?.ok_or_else(|| not_found("Nothing visible has that id."))?;
            item.graph_id = ctx.graph_id.or(item.graph_id);
            Ok(Payload::json(&item))
        }),
    );

    app.get(
        knowledge_routes::GRAPH,
        routes.handle(|routes, request, _reply| async move {
            let (query, session) = parse_query::<KnowledgeGraphQuery>(&GRAPH_QUERY_SCHEMA, &request)?;
            let ctx = routes.context(&request, session.as_deref(), None).await?;
            Ok(Payload::json(&ctx.search.graph_view(&query, &ctx.visibility)?))
        }),
    );

    app.get(
        knowledge_routes::SIMILARITY_GRAPH,
        routes.handle(|routes, request, _reply| async move {
            let (query, session) = parse_query::<KnowledgeSimilarityGraphQuery>(&SIMILARITY_GRAPH_QUERY_SCHEMA, &request)?;
            let ctx = routes.context(&request, session.as_deref(), None).await?;
            let scope = ctx.narrowed(&refs_of(query.collections.as_deref()))?;
            Ok(Payload::json(&ctx.search.similarity.graph(KnowledgeSimilarityGraphOptions { k: query.k, limit: query.limit }, &scope).await))
        }),
    );

    // Search, facets and save

    app.post(
        knowledge_routes::SEARCH,
        routes.handle(|routes, request, _reply| async move {
            let mut body: KnowledgeSearchRequest = parse(&SEARCH_SCHEMA, request.body_value(), "search")?;
            // Examples (`similarTo`, `unlike`) are read in the graph searched: one of another graph is refused like an unknown one.
            let ctx = routes.context(&request, body.session_id.take().as_deref(), None).await?;
            Ok(Payload::json(&ctx.search.search(&body, &ctx.visibility).await?))
        }),
    );

    app.post(
        knowledge_routes::FACETS,
        routes.handle(|routes, request, _reply| async move {
            let body: KnowledgeFacetsRequest = parse(&FACETS_SCHEMA, request.body_value(), "facets request")?;
            let ctx = routes.context(&request, body.session_id.as_deref(), None).await?;
            let refs = body.collections.unwrap_or_default();
            let narrow = if refs.is_empty() { None } else { Some(ctx.search.resolve_visible(&refs, &ctx.visibility, true)?) };
            let filter = parse_knowledge_filters(body.filters.as_ref())?;
            let scope = ctx.search.scope(&ctx.visibility, narrow.as_deref());
            let kept: Vec<_> =
                ctx.store.list_meta().iter().filter(|meta| entry_in_scope(meta, &scope) && entry_matches_filter(meta, &filter)).cloned().collect();
            let facets = compute_knowledge_facets(&kept, &scope, &ctx.store.list_collections());
            Ok(Payload::json(&KnowledgeFacetsResponse { facets, total: kept.len() as i64 }))
        }),
    );

    app.post_with(
        knowledge_routes::SAVE,
        RouteOptions { body_limit: Some(SAVE_BODY_LIMIT), ..RouteOptions::default() },
        routes.handle(|routes, request, _reply| async move {
            let body: KnowledgeSaveRequest = parse(&SAVE_SCHEMA, request.body_value(), "save")?;
            let caller = caller_of(&request, body.session_id.as_deref());
            let ctx = routes.context(&request, body.session_id.as_deref(), None).await?;
            let mut outcome = ctx.store.save(KnowledgeSaveRequest { session_id: caller, ..body }).await?;
            let added = outcome.changes.iter().filter(|change| change.kind == KnowledgeEntryChangeKind::Added);
            let added: Vec<String> = added.flat_map(|change| change.entry_ids.clone()).collect();
            let touched: Vec<String> = outcome.changes.iter().flat_map(|change| change.entry_ids.clone()).collect();
            // Searchable (text and, for short entries, meaning) before the chat hears back.
            if !added.is_empty() {
                ctx.search.index_entries(&added).await?;
            }
            if !touched.is_empty() || !outcome.created_collections.is_empty() {
                ctx.publish(KnowledgeChangedEvent { entry_ids: (!touched.is_empty()).then_some(touched), ..collections_changed() });
            }
            let is_saved = |status: &KnowledgeSaveStatus| *status == KnowledgeSaveStatus::Saved;
            let saved: Vec<String> = outcome.results.iter().filter(|result| is_saved(&result.status)).map(|result| result.entry_id.clone()).collect();
            if !saved.is_empty() {
                let scope = ctx.scope();
                // Possible duplicates already in the knowledge base, among what the caller can see (no extra wait: entries not embedded within the indexing wait
                // above get none).
                let mut similar = ctx.search.similarity.similar_for_saved(&saved, &scope);
                // The cluster each joins, from the similarity graph already drawn (no wait of its own).
                let mut clusters = ctx.search.similarity.clusters_for_saved(&saved, &scope);
                for result in outcome.results.iter_mut().filter(|result| is_saved(&result.status)) {
                    result.similar = Some(similar.swap_remove(&result.entry_id).unwrap_or_default());
                    result.cluster = Some(clusters.swap_remove(&result.entry_id).flatten());
                }
            }
            let linking = match (ctx.linking_status)() {
                KnowledgeLinkingState::Running { .. } => KnowledgeSaveLinking::Running,
                KnowledgeLinkingState::Queued { .. } | KnowledgeLinkingState::Paused { .. } => KnowledgeSaveLinking::Queued,
                KnowledgeLinkingState::Idle => KnowledgeSaveLinking::NotNeeded,
            };
            Ok(Payload::json(&KnowledgeSaveResponse { results: outcome.results, created_collections: outcome.created_collections, linking }))
        }),
    );

    // Concept merges (phase 2 spec, "Concept merges")

    app.get(
        knowledge_routes::CONCEPT_MERGES,
        routes.handle(|routes, request, _reply| async move {
            let session = session_of(&request)?;
            let ctx = routes.context(&request, session.as_deref(), None).await?;
            let merges = ctx.concept_merges.as_ref().map(|merges| merges.list(&ctx.scope())).unwrap_or_default();
            Ok(Payload::json(&KnowledgeConceptMergesResponse { merges }))
        }),
    );

    app.delete(
        &format!("{}:id", knowledge_routes::concept_merge("")),
        routes.handle(|routes, request, reply| async move {
            let session = session_of(&request)?;
            let ctx = routes.context(&request, session.as_deref(), None).await?;
            let scope = ctx.scope();
            // Undone: the concepts come apart in the graph and are never merged again.
            let undone = match &ctx.concept_merges {
                Some(merges) => merges.undo(request.param("id"), &scope).await?,
                None => false,
            };
            if !undone {
                return Err(not_found("No such concept merge."));
            }
            ctx.publish(KnowledgeChangedEvent { graph: Some(true), ..KnowledgeChangedEvent::default() });
            reply.code(204).send(())
        }),
    );

    // Insights (phase 2 spec, "Insights"): scoped exactly like the similarity graph, the caller's visibility narrowed by `collections`.

    app.get(
        knowledge_routes::INSIGHTS,
        routes.handle(|routes, request, _reply| async move {
            // Its query is the similarity graph's, without `k`.
            let (query, session) = parse_query::<KnowledgeSimilarityGraphQuery>(&INSIGHTS_QUERY_SCHEMA, &request)?;
            let ctx = routes.context(&request, session.as_deref(), None).await?;
            let scope = ctx.narrowed(&refs_of(query.collections.as_deref()))?;
            Ok(Payload::json(&ctx.search.insights.list(KnowledgeInsightsListOptions { limit: query.limit }, &scope).await))
        }),
    );
}

#[cfg(test)]
#[path = "routes_data_test.rs"]
mod routes_data_test;
#[cfg(test)]
#[path = "routes_data_concepts_test.rs"]
mod routes_data_concepts_test;
#[cfg(test)]
#[path = "routes_data_insights_test.rs"]
mod routes_data_insights_test;
#[cfg(test)]
#[path = "routes_data_similarity_test.rs"]
mod routes_data_similarity_test;
