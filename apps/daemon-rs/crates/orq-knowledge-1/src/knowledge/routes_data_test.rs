//! Port of apps/daemon/src/knowledge/routes-data.test.ts
//!
//! Route-level coverage: shapes, `{ code, message }` refusals, the plugin gate, visibility per session (and from an agent principal), events, and the save → linking
//! handshake. Inject only. The harness is the other data route tests' too.
use super::*;
use fastify::{Inject, InjectResponse};
use orq_api_5::api_pkg::{
    KNOWLEDGE_CHANGED_EVENT, KNOWLEDGE_CHANNEL, KnowledgeEntriesResponse, KnowledgeGraphResponse, KnowledgeSearchHit, KnowledgeSearchResponse, UpdateKnowledgeEntryRequest,
    encode_knowledge_filter_list,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::principal::AgentPrincipal;
use orq_config_3::config_pkg::knowledge_index_dir;
use orq_knowledge_linking_1::knowledge::ports::KnowledgeEntryChange;
use orq_knowledge_search_1::knowledge::search::graph::{KnowledgeGraph, KnowledgeGraphOptions};
use orq_knowledge_search_3::knowledge::search::search::KnowledgeSearchOptions;
use orq_knowledge_search_3::knowledge::search::test_fakes::{
    FakeEmbedder, FakeEmbedderOptions, FakeEmbedderSource, edge, load_graph, node, silent_logger,
};
use orq_knowledge_transfer_1::knowledge::search::embedder::KnowledgeEmbedder;
use orq_knowledge_transfer_1::knowledge::store::store::KnowledgeStoreOptions;
use rt::testing::{TempDir, temp_dir};
use rt::uri::encode_uri_component;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;

/// The id of the harness's one graph.
const GRAPH_ID: &str = "kg_test";

/// What the routes read of the service, as a test sets it.
#[derive(Default)]
pub(super) struct State {
    pub(super) disabled: Cell<bool>,
    pub(super) visibilities: RefCell<HashMap<String, KnowledgeVisibility>>,
    pub(super) linking: RefCell<KnowledgeLinkingState>,
    profiles: RefCell<KnowledgeProfilesByCollection>,
    /// Every published event: channel, type, payload.
    pub(super) events: RefCell<Vec<(String, String, Value)>>,
    linking_saw: RefCell<Vec<KnowledgeEntryChange>>,
}
impl State {
    /// The chat sees one collection.
    pub(super) fn sees_only(&self, session_id: &str, collection_id: &str) {
        let visibility = KnowledgeVisibility::Collections { ids: vec![collection_id.to_owned()] };
        self.visibilities.borrow_mut().insert(session_id.to_owned(), visibility);
    }
    fn publish(&self, event: &KnowledgeChangedEvent) {
        self.events.borrow_mut().push((KNOWLEDGE_CHANNEL.to_owned(), KNOWLEDGE_CHANGED_EVENT.to_owned(), json::to_value(event)));
    }
    fn last_payload(&self) -> Value {
        self.events.borrow().last().unwrap().2.clone()
    }
}

/// The data routes over a real store, index and graph in a temp appdir.
pub(super) struct Harness {
    pub(super) store: Rc<KnowledgeStore>,
    pub(super) graph: Rc<KnowledgeGraph>,
    pub(super) search: Rc<KnowledgeSearch>,
    pub(super) state: Rc<State>,
    pub(super) app: Fastify,
    pub(super) appdir: TempDir,
}
impl Harness {
    pub(super) async fn new(embedder: Option<Rc<dyn KnowledgeEmbedder>>) -> Self {
        Self::with_merges(embedder, |_, _, _| None).await
    }
    /// `merges`: the concept merges the routes list, from the graph, the embedder source and the appdir.
    pub(super) async fn with_merges(
        embedder: Option<Rc<dyn KnowledgeEmbedder>>,
        merges: impl FnOnce(&Rc<KnowledgeGraph>, &Rc<FakeEmbedderSource>, &str) -> Option<Rc<KnowledgeConceptMerges>>,
    ) -> Self {
        let appdir = temp_dir("kg-routes-");
        let logger = silent_logger();
        let options = KnowledgeStoreOptions { appdir: appdir.path().to_owned(), graph_dir: None, id_taken: None, logger: Some(logger.clone()) };
        let store = KnowledgeStore::open(options).await.unwrap();
        let entries = store.clone();
        let entries = Rc::new(move |id: &str| KnowledgeStorePort::get_meta(&*entries, id));
        let graph = KnowledgeGraph::new(KnowledgeGraphOptions { entries, logger: Some(logger.clone()) });
        let source = FakeEmbedderSource::new(embedder);
        let search = KnowledgeSearch::new(KnowledgeSearchOptions {
            store: store.clone(),
            graph: graph.clone(),
            embedders: source.clone(),
            index_dir: knowledge_index_dir(appdir.path(), None),
            logger: Some(logger.clone()),
        });
        search.start().await;
        let merges = merges(&graph, &source, appdir.path());
        let state = Rc::new(State { linking: RefCell::new(KnowledgeLinkingState::Idle), ..State::default() });
        let app = Fastify::default();
        app.decorate_request("principal");
        app.on_request(|request, _reply| {
            if let Some(agent) = request.header("x-test-agent") {
                request.set("principal", CallerPrincipal::Agent(AgentPrincipal { thread_id: agent.to_owned(), ..AgentPrincipal::default() }));
            }
            async { Ok(()) }
        });
        let (enabled, linking, publishing, profiles) = (state.clone(), state.clone(), state.clone(), state.clone());
        let context = KnowledgeRequestContext {
            store: store.clone(),
            search: search.clone(),
            concept_merges: merges,
            linking_status: Rc::new(move || linking.linking.borrow().clone()),
            visibility: KnowledgeVisibility::All,
            graph_id: GRAPH_ID.to_owned(),
            changed: Rc::new(move |event| publishing.publish(&event)),
        };
        let resolving = state.clone();
        register_knowledge_data_routes(
            &app,
            KnowledgeDataRoutesDeps {
                enabled: Rc::new(move || !enabled.disabled.get()),
                resolve: Rc::new(move |request| {
                    let seen = request.session_id.and_then(|id| resolving.visibilities.borrow().get(&id).cloned());
                    let context = KnowledgeRequestContext { visibility: seen.unwrap_or(KnowledgeVisibility::All), ..context.clone() };
                    Box::pin(async move { Ok(context) })
                }),
                profiles_for_collection: Rc::new(move || {
                    let profiles = profiles.profiles.borrow().clone();
                    Box::pin(async move { Ok(profiles) })
                }),
                logger: Some(logger),
            },
        );
        Self { store, graph, search, state, app, appdir }
    }
    pub(super) async fn send(&self, request: Inject) -> InjectResponse {
        self.app.inject(request).await.unwrap()
    }
    pub(super) async fn get(&self, url: impl Into<String>) -> InjectResponse {
        self.send(Inject::get(url)).await
    }
    pub(super) async fn post(&self, url: impl Into<String>, payload: Value) -> InjectResponse {
        self.send(Inject::post(url).json(&payload)).await
    }
    async fn patch(&self, url: impl Into<String>, payload: Value) -> InjectResponse {
        self.send(Inject::patch(url).json(&payload)).await
    }
    pub(super) async fn delete(&self, url: impl Into<String>) -> InjectResponse {
        self.send(Inject::delete(url)).await
    }
    /// An accepted save.
    pub(super) async fn save(&self, payload: Value) -> KnowledgeSaveResponse {
        ok(&self.post(knowledge_routes::SAVE, payload).await)
    }
    /// The store and search are done, and nothing runs on in the temp directory.
    pub(super) async fn close(self) {
        self.app.close().await.unwrap();
        self.search.stop().await;
        self.store.idle().await;
    }
}

/// `request` as the chat `agent`.
pub(super) fn as_agent(request: Inject, agent: &str) -> Inject {
    request.header("x-test-agent", agent)
}

#[track_caller]
pub(super) fn ok<T: DeserializeOwned>(response: &InjectResponse) -> T {
    ok_with(response, 200)
}

#[track_caller]
fn ok_with<T: DeserializeOwned>(response: &InjectResponse, status: i64) -> T {
    assert_eq!(response.status_code, status, "{}", response.body());
    response.json_as().unwrap()
}

/// The refusal's message.
#[track_caller]
pub(super) fn refused(response: &InjectResponse, status: i64, code: &str) -> String {
    assert_eq!(response.status_code, status, "{}", response.body());
    let body = response.json().unwrap();
    assert_eq!(body["code"], code);
    let message = body["message"].as_str().unwrap();
    assert!(!message.is_empty());
    message.to_owned()
}

/// The hit's entry id; `None` for a concept.
fn entry_of(hit: &KnowledgeSearchHit) -> Option<&str> {
    match hit {
        KnowledgeSearchHit::Entry(hit) => Some(&hit.entry.id),
        _ => None,
    }
}

pub(super) fn sorted<T: Ord>(items: impl IntoIterator<Item = T>) -> Vec<T> {
    let mut items: Vec<T> = items.into_iter().collect();
    items.sort();
    items
}

pub(super) fn files(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|id| format!("{id}.md")).collect()
}

async fn harness() -> Harness {
    Harness::new(Some(FakeEmbedder::new(FakeEmbedderOptions::default()))).await
}

struct Seeded {
    save: KnowledgeSaveResponse,
    seo: String,
    saas: String,
    alt: String,
    billing: String,
}

async fn seed(h: &Harness) -> Seeded {
    // What the service does: forward store changes to linking, which then reports itself queued.
    let state = h.state.clone();
    KnowledgeStorePort::on_change(
        &*h.store,
        Rc::new(move |change| {
            state.linking_saw.borrow_mut().push(change.clone());
            if change.kind != KnowledgeEntryChangeKind::Relabelled {
                let queued = KnowledgeLinkingState::Queued { pending_entries: 1, starts_at: "2026-10-23T10:00:20.000Z".to_owned(), behind: None };
                state.linking.replace(queued);
            }
        }),
    );
    let save = h
        .save(json!({
            "entries": [
                { "body": "Alternatives pages: one per competitor, [competitor] vs [you].", "title": "Alternatives pages", "handle": "hridoy", "collections": ["SEO"] },
                { "body": "Annual billing lifts cash flow; Stripe handles proration.", "title": "Annual billing", "collections": ["SaaS"] }
            ],
            "newCollections": [{ "name": "SEO", "description": "Search engines" }, { "name": "SaaS", "description": "Running SaaS" }],
            "sessionId": "chat-1"
        }))
        .await;
    let (seo, saas) = (save.created_collections[0].id.clone(), save.created_collections[1].id.clone());
    let (alt, billing) = (save.results[0].entry_id.clone(), save.results[1].entry_id.clone());
    Seeded { save, seo, saas, alt, billing }
}

fn change(kind: KnowledgeEntryChangeKind, id: &str) -> KnowledgeEntryChange {
    KnowledgeEntryChange { kind, entry_ids: vec![id.to_owned()] }
}

/// save answers results, created collections and the linking state read after the change
#[rt::test]
async fn save_answers_results_created_collections_and_the_linking_state() {
    let h = harness().await;
    let Seeded { save, seo, alt, billing, .. } = seed(&h).await;
    assert!(save.results.iter().all(|result| result.status == KnowledgeSaveStatus::Saved));
    assert_eq!(save.results[0].collections, [seo]);
    assert!(re!(r"^\[Alternatives pages · @hridoy\]\(orquester-knowledge:entry\/ke_").test(&save.results[0].citation));
    assert_eq!(save.linking, KnowledgeSaveLinking::Queued);
    assert_eq!(h.state.linking_saw.borrow()[0].kind, KnowledgeEntryChangeKind::Added);
    let saved_from = json::to_value(&KnowledgeStorePort::get_meta(&*h.store, &alt).unwrap().saved_from);
    assert_eq!(saved_from, json!({ "by": "agent", "sessionId": "chat-1" }));
    let last = h.state.events.borrow().last().cloned().unwrap();
    let payload = json!({ "entryIds": [alt, billing], "collections": true });
    assert_eq!(last, (KNOWLEDGE_CHANNEL.to_owned(), "knowledge.changed".to_owned(), payload));

    // Searchable at once, before any linking.
    let found: KnowledgeSearchResponse = ok(&h.post(knowledge_routes::SEARCH, json!({ "query": "competitor pages" })).await);
    assert_eq!(entry_of(&found.hits[0]), Some(alt.as_str()));

    // A duplicate keeps the entry, adds the collection, and needs no linking.
    h.state.linking.replace(KnowledgeLinkingState::Idle);
    let entry = json!({ "body": "Alternatives pages: one per competitor,   [competitor] vs [you].", "collections": ["SaaS"] });
    let dup = h.save(json!({ "entries": [entry] })).await;
    assert_eq!(dup.results[0].status, KnowledgeSaveStatus::Duplicate);
    assert_eq!(dup.results[0].entry_id, alt);
    assert_eq!(dup.linking, KnowledgeSaveLinking::NotNeeded);
    assert_eq!(h.state.linking_saw.borrow().last().unwrap().kind, KnowledgeEntryChangeKind::Relabelled);
    h.close().await;
}

/// save refusals: unknown collection lists the valid names; bad shapes are KNOWLEDGE_INVALID
#[rt::test]
async fn save_refusals() {
    let h = harness().await;
    seed(&h).await;
    let save = async |payload: Value| h.post(knowledge_routes::SAVE, payload).await;
    let unknown = save(json!({ "entries": [{ "body": "x", "collections": ["Marketing"] }] })).await;
    assert!(re!(r#""SEO", "SaaS""#).test(&refused(&unknown, 400, "KNOWLEDGE_UNKNOWN_COLLECTION")));
    refused(&save(json!({ "entries": [{ "body": 5, "collections": [] }] })).await, 400, "KNOWLEDGE_INVALID");
    refused(&save(json!({})).await, 400, "KNOWLEDGE_INVALID");
    refused(&save(json!({ "entries": [{ "body": "x".repeat(200_001), "collections": ["SEO"] }] })).await, 413, "KNOWLEDGE_TOO_LARGE");
    // Agents may send nulls for absent optional fields.
    let entry = json!({ "body": "With nulls", "title": null, "url": null, "collections": ["SEO"] });
    let saved = h.save(json!({ "entries": [entry], "newCollections": null })).await;
    assert_eq!(saved.results[0].status, KnowledgeSaveStatus::Saved);
    h.close().await;
}

/// every route refuses while the plugin is off
#[rt::test]
async fn every_route_refuses_while_the_plugin_is_off() {
    let h = harness().await;
    h.state.disabled.set(true);
    let collection = knowledge_routes::collection("kc_aaaaaaaaaa");
    let entry = knowledge_routes::entry("ke_aaaaaaaaaaaa");
    let requests = [
        Inject::get(knowledge_routes::COLLECTIONS),
        Inject::post(knowledge_routes::COLLECTIONS).json(&json!({ "name": "X" })),
        Inject::get(collection.as_str()),
        Inject::patch(collection.as_str()).json(&json!({})),
        Inject::delete(collection.as_str()),
        Inject::get(knowledge_routes::ENTRIES),
        Inject::get(entry.as_str()),
        Inject::patch(entry.as_str()).json(&json!({})),
        Inject::delete(entry.as_str()),
        Inject::get(knowledge_routes::item("ke_aaaaaaaaaaaa")),
        Inject::get(knowledge_routes::GRAPH),
        Inject::post(knowledge_routes::SEARCH).json(&json!({ "query": "x" })),
        Inject::post(knowledge_routes::SAVE).json(&json!({ "entries": [] })),
    ];
    for request in requests {
        refused(&h.send(request).await, 409, "KNOWLEDGE_DISABLED");
    }
    h.close().await;
}

/// collections: list with counts and profiles, create, rename, delete (relabelling entries)
#[rt::test]
async fn collections_list_create_rename_delete() {
    let h = harness().await;
    let Seeded { seo, saas, alt, .. } = seed(&h).await;
    let expert = KnowledgeProfileRef { id: "p1".to_owned(), name: "SEO expert".to_owned() };
    h.state.profiles.replace(IndexMap::from([(seo.clone(), vec![expert])]));
    h.store.save(json::from_value(json!({ "entries": [{ "body": "unfiled later", "collections": ["SaaS"] }] })).unwrap()).await.unwrap();
    let list: KnowledgeCollectionsResponse = ok(&h.get(knowledge_routes::COLLECTIONS).await);
    let listed: Vec<_> = list.collections.iter().map(|c| json!([c.name, c.entry_count, c.profiles.iter().map(|p| &p.name).collect::<Vec<_>>()])).collect();
    assert_eq!(listed, [json!(["SEO", 1, ["SEO expert"]]), json!(["SaaS", 2, []])]);
    assert_eq!((list.unfiled_count, list.total_entries), (0, 3));

    h.state.sees_only("seo-chat", &seo);
    // A profile chat still lists EVERY collection (knowledge_collections is for choosing where to save, and it may save into collections it
    // cannot see); only the entries it can see are counted as its total.
    let by_session = Inject::get(format!("{}?sessionId=seo-chat", knowledge_routes::COLLECTIONS));
    for asks in [by_session, as_agent(Inject::get(knowledge_routes::COLLECTIONS), "seo-chat")] {
        let scoped: KnowledgeCollectionsResponse = ok(&h.send(asks).await);
        let counts: Vec<_> = scoped.collections.iter().map(|c| (c.name.as_str(), c.entry_count)).collect();
        assert_eq!(counts, [("SEO", 1), ("SaaS", 2)]);
        assert_eq!((scoped.total_entries, scoped.unfiled_count), (1, 0));
    }
    refused(&h.get(format!("{}?sessionId=seo-chat", knowledge_routes::collection(&saas))).await, 404, "KNOWLEDGE_NOT_FOUND");

    let ads = h.post(knowledge_routes::COLLECTIONS, json!({ "name": "Ads", "description": "Paid", "color": "chart-5" })).await;
    let created: KnowledgeCollectionView = ok_with(&ads, 201);
    assert_eq!((created.color.as_str(), created.entry_count), ("chart-5", 0));
    refused(&h.post(knowledge_routes::COLLECTIONS, json!({ "name": "ads" })).await, 409, "KNOWLEDGE_COLLECTION_EXISTS");
    refused(&h.post(knowledge_routes::COLLECTIONS, json!({ "name": "Bad", "color": "red" })).await, 400, "KNOWLEDGE_INVALID");

    let renamed: KnowledgeCollectionView = ok(&h.patch(knowledge_routes::collection(&created.id), json!({ "name": "Paid ads" })).await);
    assert_eq!(renamed.name, "Paid ads");
    assert_eq!(h.state.last_payload(), json!({ "collections": true }));

    assert_eq!(h.delete(knowledge_routes::collection(&seo)).await.status_code, 204);
    assert_eq!(h.state.last_payload(), json!({ "collections": true, "entryIds": [alt] }));
    let after: KnowledgeCollectionsResponse = ok(&h.get(knowledge_routes::COLLECTIONS).await);
    assert_eq!(after.unfiled_count, 1);
    refused(&h.delete(knowledge_routes::collection(&seo)).await, 404, "KNOWLEDGE_NOT_FOUND");
    h.close().await;
}

/// entries: list, detail, edit and delete, scoped by the caller's session or agent principal
#[rt::test]
async fn entries_list_detail_edit_and_delete() {
    let h = harness().await;
    let Seeded { seo, saas, alt, billing, .. } = seed(&h).await;
    h.state.sees_only("seo-chat", &seo);
    let entries = knowledge_routes::ENTRIES;

    let all: KnowledgeEntriesResponse = ok(&h.get(format!("{entries}?limit=1")).await);
    assert_eq!(all.entries.len(), 1);
    let cursor = encode_uri_component(all.next_cursor.as_deref().unwrap());
    let next: KnowledgeEntriesResponse = ok(&h.get(format!("{entries}?limit=1&cursor={cursor}")).await);
    assert_eq!(next.entries.len(), 1);
    assert_ne!(next.entries[0].id, all.entries[0].id);
    refused(&h.get(format!("{entries}?limit=abc")).await, 400, "KNOWLEDGE_INVALID");

    let ids = |list: KnowledgeEntriesResponse| list.entries.iter().map(|entry| entry.id.clone()).collect::<Vec<_>>();
    assert_eq!(ids(ok(&h.get(format!("{entries}?sessionId=seo-chat")).await)), [alt.clone()]);
    // The agent principal wins over a query parameter.
    assert_eq!(ids(ok(&h.send(as_agent(Inject::get(format!("{entries}?sessionId=nobody")), "seo-chat")).await)), [alt.clone()]);
    refused(&h.send(as_agent(Inject::get(knowledge_routes::entry(&billing)), "seo-chat")).await, 404, "KNOWLEDGE_NOT_FOUND");

    let detail: KnowledgeEntryDetail = ok(&h.get(knowledge_routes::entry(&alt)).await);
    assert_eq!(detail.entry.title, "Alternatives pages");
    assert_eq!(detail.citation, format!("[Alternatives pages · @hridoy](orquester-knowledge:entry/{alt})"));

    // Collection-only edit: relabelled, no linking; text edit: edited.
    h.state.linking.replace(KnowledgeLinkingState::Idle);
    h.state.linking_saw.borrow_mut().clear();
    let relabelled: KnowledgeEntryDetail = ok(&h.patch(knowledge_routes::entry(&alt), json!({ "collections": [seo, saas] })).await);
    assert_eq!(relabelled.entry.collections, [seo, saas]);
    assert_eq!(*h.state.linking_saw.borrow(), [change(KnowledgeEntryChangeKind::Relabelled, &alt)]);
    assert_eq!(h.state.last_payload(), json!({ "entryIds": [alt], "collections": true }));
    let body = json!({ "body": "Alternatives pages rank for comparison searches." });
    let edited: KnowledgeEntryDetail = ok(&h.patch(knowledge_routes::entry(&alt), body).await);
    assert_eq!(json::to_value(&edited.entry.link_state), json!("pending"));
    assert_eq!(h.state.linking_saw.borrow().last().unwrap().kind, KnowledgeEntryChangeKind::Edited);
    let searched: KnowledgeSearchResponse = ok(&h.post(knowledge_routes::SEARCH, json!({ "query": "comparison searches" })).await);
    assert_eq!(entry_of(&searched.hits[0]), Some(alt.as_str()));
    refused(&h.patch(knowledge_routes::entry(&alt), json!({ "collections": ["nope"] })).await, 400, "KNOWLEDGE_UNKNOWN_COLLECTION");
    refused(&h.patch(knowledge_routes::entry(&alt), json!({ "title": 7 })).await, 400, "KNOWLEDGE_INVALID");

    assert_eq!(h.delete(knowledge_routes::entry(&billing)).await.status_code, 204);
    assert_eq!(h.state.last_payload(), json!({ "entryIds": [billing], "collections": true }));
    refused(&h.get(knowledge_routes::entry(&billing)).await, 404, "KNOWLEDGE_NOT_FOUND");
    refused(&h.delete(knowledge_routes::entry(&billing)).await, 404, "KNOWLEDGE_NOT_FOUND");
    h.close().await;
}

/// items, graph and search never show a profile chat what it cannot see
#[rt::test]
async fn items_graph_and_search_never_show_a_profile_chat_what_it_cannot_see() {
    let h = harness().await;
    let Seeded { seo, saas, alt, billing, .. } = seed(&h).await;
    h.state.sees_only("seo-chat", &seo);
    let nodes = [
        node("tactic-comparison", "Comparison pages", &files(&[&alt, &billing]), json!({})),
        node("tool-stripe", "Stripe", &files(&[&billing]), json!({})),
    ];
    let edges = [edge("e1", "tactic-comparison", "tool-stripe", Some(&files(&[&billing])), "related_to")];
    load_graph(&h.graph, &nodes, &edges).await.unwrap();
    let url = knowledge_routes::GRAPH;
    let graph: KnowledgeGraphResponse = ok(&h.get(format!("{url}?sessionId=seo-chat")).await);
    assert_eq!(graph.nodes.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(), ["tactic-comparison"]);
    assert!(graph.edges.is_empty());
    let full: KnowledgeGraphResponse = ok(&h.get(format!("{url}?focus=tool-stripe&depth=1")).await);
    assert_eq!(full.nodes.len(), 2);
    refused(&h.get(format!("{url}?focus=tool-stripe&sessionId=seo-chat")).await, 404, "KNOWLEDGE_NOT_FOUND");
    refused(&h.get(format!("{url}?depth=9")).await, 400, "KNOWLEDGE_INVALID");
    let by_saas: KnowledgeGraphResponse = ok(&h.get(format!("{url}?collections={saas}")).await);
    assert_eq!(by_saas.nodes.len(), 2);

    let concept: Value = ok(&h.get(format!("{}?sessionId=seo-chat", knowledge_routes::item("tactic-comparison"))).await);
    assert_eq!(concept["kind"], "concept");
    let seen = concept["concept"]["entries"].as_array().unwrap();
    assert_eq!(seen.iter().map(|entry| &entry["id"]).collect::<Vec<_>>(), [&json!(alt)]);
    assert_eq!(concept["concept"]["neighbors"], json!([]));
    refused(&h.get(format!("{}?sessionId=seo-chat", knowledge_routes::item("tool-stripe"))).await, 404, "KNOWLEDGE_NOT_FOUND");
    let entry: Value = ok(&h.get(knowledge_routes::item(&alt)).await);
    assert_eq!((&entry["kind"], &entry["entry"]["related"][0]["id"]), (&json!("entry"), &json!(billing)));

    let query = json!({ "query": "stripe billing comparison", "limit": 25, "sessionId": "seo-chat" });
    let hits: KnowledgeSearchResponse = ok(&h.post(knowledge_routes::SEARCH, query).await);
    for hit in &hits.hits {
        match hit {
            KnowledgeSearchHit::Entry(hit) => assert_eq!(hit.entry.id, alt),
            hit => assert_ne!(json::to_value(hit)["concept"]["id"], "tool-stripe"),
        }
    }
    assert_eq!(hits.searched, [seo]);
    let hidden = json!({ "query": "x", "collections": ["SaaS"], "sessionId": "seo-chat" });
    refused(&h.post(knowledge_routes::SEARCH, hidden).await, 400, "KNOWLEDGE_UNKNOWN_COLLECTION");
    refused(&h.post(knowledge_routes::SEARCH, json!({ "query": "" })).await, 400, "KNOWLEDGE_INVALID");
    h.close().await;
}

/// search takes filters, examples, sort, paging and facets; bad values are refused
#[rt::test]
async fn search_takes_filters_examples_sort_paging_and_facets() {
    let h = harness().await;
    let Seeded { seo, alt, billing, .. } = seed(&h).await;
    h.state.sees_only("seo-chat", &seo);
    let thread = json::from_value(json!({ "kind": "thread", "postedAt": "2025-06-01" })).unwrap();
    h.store.update_entry(&alt, thread).await.unwrap();
    h.search.idle().await;
    let search = async |payload: Value| h.post(knowledge_routes::SEARCH, payload).await;

    let filters = json!({ "query": "competitor billing", "filters": { "kinds": ["Thread"], "years": ["2025"] }, "facets": true });
    let filtered: KnowledgeSearchResponse = ok(&search(filters).await);
    assert_eq!(filtered.hits.iter().filter_map(entry_of).collect::<Vec<_>>(), [alt.as_str()]);
    assert_eq!((filtered.total, &filtered.next_cursor), (Some(1), &Some(None)));
    let kinds = json::to_value(&filtered.facets.as_ref().unwrap().kinds);
    assert_eq!(kinds, json!([{ "value": "thread", "label": "thread", "count": 1 }]));
    let hit = json::to_value(filtered.hits.iter().find(|hit| entry_of(hit).is_some()).unwrap());
    assert!(hit["match"]["via"].as_array().unwrap().contains(&json!("keyword")));

    // Nulls from agents read as absent.
    let nulls = json!({
        "query": "billing",
        "filters": null,
        "similarTo": null,
        "sort": null,
        "cursor": null,
        "diverse": null,
        "facets": null,
        "limit": null
    });
    ok::<KnowledgeSearchResponse>(&search(nulls).await);

    let like: KnowledgeSearchResponse = ok(&search(json!({ "similarTo": [alt], "sort": "newest", "diverse": false })).await);
    assert!(like.hits.iter().all(|hit| entry_of(hit).is_some_and(|id| id != alt)));

    let query = "competitor billing stripe";
    let paged: KnowledgeSearchResponse = ok(&search(json!({ "query": query, "limit": 1 })).await);
    assert_eq!(paged.total, Some(2));
    let cursor = paged.next_cursor.as_ref().unwrap().as_ref().unwrap();
    let rest: KnowledgeSearchResponse = ok(&search(json!({ "query": query, "limit": 1, "cursor": cursor })).await);
    assert_eq!(rest.next_cursor, Some(None));
    let both = sorted(paged.hits.iter().chain(&rest.hits).filter_map(entry_of));
    assert_eq!(both, sorted([alt.as_str(), billing.as_str()]));
    let as_profile = json!({ "query": query, "limit": 1, "cursor": cursor, "sessionId": "seo-chat" });
    refused(&search(as_profile).await, 400, "KNOWLEDGE_INVALID");

    let not_found = refused(&search(json!({ "similarTo": [billing], "sessionId": "seo-chat" })).await, 404, "KNOWLEDGE_NOT_FOUND");
    assert!(not_found.contains(&billing));
    let kinds: Vec<String> = (0..21).map(|i| format!("k{i}")).collect();
    for payload in [
        json!({}),
        json!({ "query": "   " }),
        json!({ "query": "x", "limit": 26 }),
        json!({ "query": "x", "limit": 0 }),
        json!({ "query": "x", "sort": "oldest" }),
        json!({ "query": "x", "diverse": "yes" }),
        json!({ "query": "x", "facets": 1 }),
        json!({ "query": "x", "cursor": "not-a-cursor" }),
        json!({ "query": "x", "filters": { "kinds": kinds } }),
        json!({ "query": "x", "filters": { "postedAfter": "last week" } }),
        json!({ "query": "x", "filters": { "years": ["twenty"] } }),
        json!({ "query": "x", "similarTo": vec![&alt; 11] }),
        json!({ "query": "x", "unlike": "ke_abcabcabcabc" }),
        json!({ "query": "x".repeat(1_001) }),
    ] {
        refused(&search(payload).await, 400, "KNOWLEDGE_INVALID");
    }
    h.close().await;
}

/// entries list takes the search filters as query params
#[rt::test]
async fn the_entries_list_takes_the_search_filters_as_query_params() {
    let h = harness().await;
    let Seeded { seo, alt, billing, .. } = seed(&h).await;
    h.state.sees_only("seo-chat", &seo);
    let update = async |id: &str, fields: Value| {
        let request: UpdateKnowledgeEntryRequest = json::from_value(fields).unwrap();
        h.store.update_entry(id, request).await.unwrap();
    };
    update(&alt, json!({ "kind": "thread", "author": "Hridoy", "postedAt": "2025-06-01" })).await;
    update(&billing, json!({ "kind": "article" })).await;
    let ask = async |query: String| h.get(format!("{}?{query}", knowledge_routes::ENTRIES)).await;
    let list = async |query: &str| {
        let list: KnowledgeEntriesResponse = ok(&ask(query.to_owned()).await);
        sorted(list.entries.iter().map(|entry| entry.id.clone()))
    };
    let both = sorted([alt.clone(), billing.clone()]);
    let none: [String; 0] = [];
    assert_eq!(list("kinds=thread").await, [alt.clone()]);
    assert_eq!(list("kinds=thread,Article").await, both);
    assert_eq!(list(&format!("authors={}", encode_uri_component("@hridoy"))).await, [alt.clone()]);
    assert_eq!(list("years=2025").await, [alt.clone()]);
    assert_eq!(list("postedBefore=2025-06-01").await, [alt]);
    assert_eq!(list("postedAfter=2025-06-02").await, none);
    assert_eq!(list("kinds=article&sessionId=seo-chat").await, none);
    refused(&ask("postedAfter=tomorrow".to_owned()).await, 400, "KNOWLEDGE_INVALID");
    refused(&ask("years=20x5".to_owned()).await, 400, "KNOWLEDGE_INVALID");

    // An author whose name holds a comma travels as a JSON array (the client's encoding).
    update(&billing, json!({ "author": "Smith, John" })).await;
    let authors = |values: &[&str]| format!("authors={}", encode_uri_component(&encode_knowledge_filter_list(values).unwrap()));
    assert_eq!(list(&authors(&["Smith, John"])).await, [billing]);
    assert_eq!(list(&authors(&["smith, john", "Hridoy"])).await, both);
    assert_eq!(list(&authors(&["Smith"])).await, none, "the comma form still splits");
    let scoped = format!("authors={}&sessionId=seo-chat", encode_uri_component(r#"["Smith, John"]"#));
    assert_eq!(list(&scoped).await, none, "still scoped");
    refused(&ask(format!("authors={}", encode_uri_component("[Smith, John"))).await, 400, "KNOWLEDGE_INVALID");
    // A full list of long values with characters JSON escapes fits the query bound.
    let long: Vec<String> = (0..20).map(|i| format!("{i}, \"{}", "\\".repeat(97))).collect();
    assert_eq!(list(&authors(&long.iter().map(String::as_str).collect::<Vec<_>>())).await, none);
    h.close().await;
}

/// an edit that moves an entry out of a profile caller's view answers the edit, still scoped
#[rt::test]
async fn an_edit_that_moves_an_entry_out_of_view_answers_the_edit() {
    let h = harness().await;
    let Seeded { seo, saas, alt, billing, .. } = seed(&h).await;
    h.state.sees_only("seo-chat", &seo);
    load_graph(&h.graph, &[node("tactic-comparison", "Comparison pages", &files(&[&alt, &billing]), json!({}))], &[]).await.unwrap();

    let url = format!("{}?sessionId=seo-chat", knowledge_routes::entry(&alt));
    let moved: KnowledgeEntryDetail = ok(&h.patch(url.as_str(), json!({ "collections": [saas] })).await);
    assert_eq!(moved.entry.id, alt);
    assert!(moved.entry.collections.is_empty(), "the hidden collection is not named");
    assert!(moved.related.is_empty(), "hidden entries are not related");
    assert_eq!(moved.citation, format!("[Alternatives pages · @hridoy](orquester-knowledge:entry/{alt})"));
    assert_eq!(KnowledgeStorePort::get_meta(&*h.store, &alt).unwrap().collections, [saas]);
    assert_eq!(h.state.last_payload(), json!({ "entryIds": [alt], "collections": true }));
    // From now on the entry is hidden from that chat like any other.
    refused(&h.get(url.as_str()).await, 404, "KNOWLEDGE_NOT_FOUND");
    refused(&h.patch(url.as_str(), json!({ "title": "Again" })).await, 404, "KNOWLEDGE_NOT_FOUND");
    h.close().await;
}

/// framework refusals (bad JSON, too large, wrong media type) answer { code, message } on the knowledge routes only
#[rt::test]
async fn framework_refusals_answer_code_and_message_on_the_knowledge_routes_only() {
    let h = harness().await;
    h.app.post("/elsewhere", |_, _| async { Ok(Payload::json(&json!({ "ok": true }))) });
    let Seeded { alt, .. } = seed(&h).await;
    let raw = async |request: Inject, content_type: &str, payload: String| h.send(request.header("content-type", content_type).payload(payload)).await;
    let json_type = "application/json";

    let bad_json = raw(Inject::post(knowledge_routes::SAVE), json_type, r#"{"entries": [ secret"#.to_owned()).await;
    assert!(!refused(&bad_json, 400, "KNOWLEDGE_INVALID").contains("secret"), "the body is not quoted");
    refused(&raw(Inject::post(knowledge_routes::COLLECTIONS), "text/plain", "SEO".to_owned()).await, 400, "KNOWLEDGE_INVALID");
    let large = json!({ "body": "x".repeat(3 * 1024 * 1024) }).to_string();
    refused(&raw(Inject::patch(knowledge_routes::entry(&alt)), json_type, large).await, 413, "KNOWLEDGE_TOO_LARGE");
    let large = json!({ "query": "x".repeat(2 * 1024 * 1024) }).to_string();
    refused(&raw(Inject::post(knowledge_routes::SEARCH), json_type, large).await, 413, "KNOWLEDGE_TOO_LARGE");

    let elsewhere = raw(Inject::post("/elsewhere"), json_type, "{nope".to_owned()).await;
    assert_eq!(elsewhere.status_code, 400);
    assert_ne!(elsewhere.json().unwrap()["code"], "KNOWLEDGE_INVALID");
    h.close().await;
}

/// merge: one call edits the kept entry and deletes the rest; a hidden id or a bad request changes nothing
#[rt::test]
async fn merge_edits_the_kept_entry_and_deletes_the_rest() {
    let h = harness().await;
    let Seeded { seo, saas, alt, billing, .. } = seed(&h).await;
    h.state.sees_only("seo-chat", &seo);
    let request = |payload: Value| Inject::post(knowledge_routes::ENTRIES_MERGE).json(&payload);
    let merge = async |payload: Value| h.send(request(payload)).await;
    let events_before = h.state.events.borrow().len();

    // Refusals, all before anything changes: a hidden id answers like an unknown one (by session or principal).
    let hidden = refused(&merge(json!({ "ids": [alt, billing], "sessionId": "seo-chat" })).await, 404, "KNOWLEDGE_NOT_FOUND");
    assert!(hidden.contains(&billing));
    refused(&h.send(as_agent(request(json!({ "ids": [alt, billing] })), "seo-chat")).await, 404, "KNOWLEDGE_NOT_FOUND");
    refused(&merge(json!({ "ids": [alt] })).await, 400, "KNOWLEDGE_INVALID");
    let too_many = [vec![&alt], vec![&billing; 10]].concat();
    refused(&merge(json!({ "ids": too_many })).await, 400, "KNOWLEDGE_INVALID");
    assert!(refused(&merge(json!({ "ids": [alt, billing, alt] })).await, 400, "KNOWLEDGE_INVALID").contains("named twice"));
    let keep = json!({ "ids": [alt, billing], "keep": "ke_zzzzzzzzzzzz" });
    assert!(refused(&merge(keep).await, 400, "KNOWLEDGE_INVALID").contains("keep"));
    refused(&merge(json!({ "ids": [alt, billing], "title": "x".repeat(500) })).await, 400, "KNOWLEDGE_INVALID");
    refused(&merge(json!({ "ids": [alt, "ke_zzzzzzzzzzzz"] })).await, 404, "KNOWLEDGE_NOT_FOUND");
    assert_eq!(h.state.events.borrow().len(), events_before);
    assert_eq!(KnowledgeStorePort::get_meta(&*h.store, &alt).unwrap().collections, [seo.clone()]);
    assert!(KnowledgeStorePort::get_meta(&*h.store, &billing).is_some());
    // The static path does not reach `entries/:id`.
    refused(&h.get(knowledge_routes::ENTRIES_MERGE).await, 404, "KNOWLEDGE_NOT_FOUND");

    h.state.linking_saw.borrow_mut().clear();
    let merged: KnowledgeMergeResponse = ok(&merge(json!({ "ids": [billing, alt], "keep": alt, "title": "Alternatives and billing" })).await);
    assert_eq!((&merged.kept.entry.id, merged.kept.entry.title.as_str()), (&alt, "Alternatives and billing"));
    assert_eq!(merged.kept.entry.collections, [seo, saas]);
    assert_eq!(merged.kept.citation, format!("[Alternatives and billing · @hridoy](orquester-knowledge:entry/{alt})"));
    assert_eq!(merged.deleted, [billing.clone()]);
    let saw = [change(KnowledgeEntryChangeKind::Edited, &alt), change(KnowledgeEntryChangeKind::Deleted, &billing)];
    assert_eq!(*h.state.linking_saw.borrow(), saw);
    assert_eq!(h.state.last_payload(), json!({ "entryIds": [alt, billing], "collections": true }));
    refused(&h.get(knowledge_routes::entry(&billing)).await, 404, "KNOWLEDGE_NOT_FOUND");
    h.search.idle().await;
    let query = json!({ "query": "annual billing stripe proration", "limit": 25 });
    let searched: KnowledgeSearchResponse = ok(&h.post(knowledge_routes::SEARCH, query).await);
    assert!(searched.hits.iter().all(|hit| entry_of(hit) != Some(billing.as_str())), "the deleted entry is out of search");
    let retitled: KnowledgeSearchResponse = ok(&h.post(knowledge_routes::SEARCH, json!({ "query": "Alternatives and billing" })).await);
    assert_eq!(entry_of(&retitled.hits[0]), Some(alt.as_str()));
    h.close().await;
}

/// merge: without keep the oldest stays (same instant: the smaller id); a kept entry that already has it all is not rewritten
#[rt::test]
async fn merge_without_keep_keeps_the_oldest() {
    let h = harness().await;
    let Seeded { seo, alt, billing, .. } = seed(&h).await;
    let (kept_id, gone_id) = if alt < billing { (alt, billing) } else { (billing, alt) };
    // Give the one kept the other's collection first, so the merge changes nothing on it.
    let collections_of = |id: &str| KnowledgeStorePort::get_meta(&*h.store, id).unwrap().collections.clone();
    let collections = [collections_of(&kept_id), collections_of(&gone_id)].concat();
    h.store.update_entry(&kept_id, UpdateKnowledgeEntryRequest { collections: Some(collections), ..Default::default() }).await.unwrap();
    let before = KnowledgeStorePort::get_meta(&*h.store, &kept_id).unwrap();
    h.state.linking_saw.borrow_mut().clear();
    let merged: KnowledgeMergeResponse = ok(&h.post(knowledge_routes::ENTRIES_MERGE, json!({ "ids": [gone_id, kept_id] })).await);
    assert_eq!(merged.kept.entry.id, kept_id);
    assert_eq!(merged.deleted, [gone_id.clone()]);
    assert_eq!(merged.kept.entry.updated_at, before.updated_at, "not rewritten");
    assert_eq!(*h.state.linking_saw.borrow(), [change(KnowledgeEntryChangeKind::Deleted, &gone_id)]);
    assert_eq!(h.state.last_payload(), json!({ "entryIds": [gone_id], "collections": true }));
    assert!(merged.kept.entry.collections.contains(&seo));
    h.close().await;
}
