//! Port of apps/daemon/src/knowledge/search/search.test.ts
use super::*;
use crate::knowledge::search::test_fakes::{FakeEmbedder, FakeEmbedderOptions, FakeEmbedderSource, FakeStore, edge, load_graph, node, silent_logger};
use crate::knowledge::search::test_kit::{files, graph_over, only, sorted, strings};
use orq_api_5::api_pkg::{KnowledgeConceptRef, KnowledgeFacetCount, KnowledgeRelatedReason};
use orq_knowledge_linking_1::knowledge::ports::{KnowledgePairCheck, KnowledgePairCheckVerdict};
use orq_knowledge_search_1::knowledge::search::graph::ConceptMergeOverlay;
use orq_knowledge_transfer_1::knowledge::search::embedder::KnowledgeEmbedKind;
use rt::Error;
use rt::json::Value;
use rt::testing::{TempDir, temp_dir};
use rt::time;

const SEO: &str = "kc_seoseoseos";
const SAAS: &str = "kc_saassaassa";
const ADS: &str = "kc_adsadsadsa";
const ALL: KnowledgeVisibility = KnowledgeVisibility::All;

const CLOUDFLARE: &str = "ke_cloudflare2a";
const ALT: &str = "ke_alternative2";
const BILLING: &str = "ke_billingbill2";
const ADSPOST: &str = "ke_adsadsadsads";
const UNFILED_NOTE: &str = "ke_unfiledunfil";

const THRESHOLDS: KnowledgeVectorThresholds = KnowledgeVectorThresholds { minimum: 0.3, good: 0.4, strong: 0.6, duplicate: 0.92 };

fn seo_only() -> KnowledgeVisibility {
    only(&[SEO])
}
fn embedder() -> Option<Rc<FakeEmbedder>> {
    Some(FakeEmbedder::new(FakeEmbedderOptions { thresholds: Some(THRESHOLDS), ..Default::default() }))
}

struct Fixture {
    store: Rc<FakeStore>,
    graph: Rc<KnowledgeGraph>,
    search: Rc<KnowledgeSearch>,
    embedders: Rc<FakeEmbedderSource>,
    _index: TempDir,
}
/// Search over this store, started.
async fn searching(store: Rc<FakeStore>, embedder: Option<Rc<FakeEmbedder>>) -> Fixture {
    let index = temp_dir("kg-search-");
    let graph = graph_over(&store);
    let embedders = FakeEmbedderSource::new(embedder.map(|embedder| embedder as _));
    let search = KnowledgeSearch::new(KnowledgeSearchOptions {
        store: store.clone(),
        graph: graph.clone(),
        embedders: embedders.clone(),
        index_dir: index.path().to_owned(),
        logger: Some(silent_logger()),
    });
    Fixture { store, graph, search, embedders, _index: index }
}
/// Save an entry with this title, silently.
fn save(store: &FakeStore, id: &str, body: &str, collections: &[&str], title: &str) {
    store.put(id, body, collections, |meta| meta.title = title.into(), true);
}
fn save_as(store: &FakeStore, id: &str, body: &str, collection: &str, title: &str, kind: &str) {
    let change = |meta: &mut KnowledgeEntryMeta| {
        meta.title = title.into();
        meta.kind = kind.into();
    };
    store.put(id, body, &[collection], change, true);
}

/// The base with a little of everything; without an embedder, `embedder` is `None`; `more` saves more entries before search starts.
async fn setup_with(embedder: Option<Rc<FakeEmbedder>>, more: impl FnOnce(&FakeStore)) -> Fixture {
    let store = FakeStore::new();
    store.collection(SEO, "SEO");
    store.collection(SAAS, "SaaS");
    store.collection(ADS, "Ads");
    let case_study = "Case study: how Cloudflare got cited by AI answer engines.\nThey published original data and structured comparison tables. Perplexity and Gemini now cite them.";
    let kevin = |meta: &mut KnowledgeEntryMeta| {
        meta.title = "Cloudflare case study".into();
        meta.author = Some("Kevin".into());
        meta.handle = Some("kev".into());
    };
    store.put(CLOUDFLARE, case_study, &[SEO], kevin, true);
    let alternatives = "Alternatives pages: write one page per competitor, [competitor] vs [you], with honest tables.";
    save(&store, ALT, alternatives, &[SEO], "Alternatives pages");
    save(&store, BILLING, "Annual billing with a discount lifts cash flow. Stripe makes proration easy.", &[SAAS], "Annual billing");
    let ads = "Cap the daily budget while a campaign learns; raise spend after 50 conversions.";
    save(&store, ADSPOST, ads, &[ADS], "Ads learning phase");
    save(&store, UNFILED_NOTE, "Remember to compare pricing tables of competitor tools.", &[], "Note to self");
    more(&store);
    let f = searching(store, embedder).await;
    let nodes = [
        node("tactic-comparison-tables", "Comparison tables", &files(&[CLOUDFLARE, ALT, BILLING]), json!({})),
        node("tool-stripe", "Stripe", &files(&[BILLING]), json!({})),
        node("platform-perplexity", "Perplexity", &files(&[CLOUDFLARE]), json!({ "aliases": ["pplx"] })),
    ];
    let edges = [
        edge("e1", "tactic-comparison-tables", "platform-perplexity", Some(&files(&[CLOUDFLARE])), "related_to"),
        edge("e2", "tactic-comparison-tables", "tool-stripe", Some(&files(&[BILLING])), "related_to"),
    ];
    f.load(&nodes, &edges).await;
    f.search.start().await;
    f
}
async fn setup() -> Fixture {
    setup_with(embedder(), |_| {}).await
}
/// Without a runtime: text search only.
async fn text_only(more: impl FnOnce(&FakeStore)) -> Fixture {
    let f = setup_with(None, more).await;
    f.search.idle().await;
    f
}

fn request(request: Value) -> KnowledgeSearchRequest {
    json::from_value(request).unwrap()
}
impl Fixture {
    async fn load(&self, nodes: &[Value], edges: &[Value]) {
        load_graph(&self.graph, nodes, edges).await.unwrap();
    }
    /// Search with this request, as a caller who sees `visibility`.
    async fn find_as(&self, visibility: &KnowledgeVisibility, asked: Value) -> KnowledgeSearchResponse {
        self.search.search(&request(asked), visibility).await.unwrap()
    }
    async fn find(&self, asked: Value) -> KnowledgeSearchResponse {
        self.find_as(&ALL, asked).await
    }
    /// The entries found, in order.
    async fn ids(&self, asked: Value) -> Vec<String> {
        entry_ids(&self.find(asked).await)
    }
    /// The code and message a search is refused with.
    async fn refused(&self, visibility: &KnowledgeVisibility, asked: Value) -> (KnowledgeErrorCode, String) {
        refusal(self.search.search(&request(asked), visibility).await)
    }
    async fn list(&self, query: Value, visibility: &KnowledgeVisibility) -> Result<KnowledgeEntriesResponse> {
        self.search.list_entries(&json::from_value(query).unwrap(), visibility).await
    }
    async fn listed(&self, query: Value, visibility: &KnowledgeVisibility) -> Vec<String> {
        self.list(query, visibility).await.unwrap().entries.iter().map(|entry| entry.meta.id.clone()).collect()
    }
    async fn detail(&self, id: &str, visibility: &KnowledgeVisibility) -> Option<KnowledgeEntryDetail> {
        self.search.entry_detail(id, visibility, KnowledgeEntryDetailOptions::default()).await.unwrap()
    }
    async fn concept(&self, id: &str, visibility: &KnowledgeVisibility) -> KnowledgeConceptDetail {
        self.search.concept_detail(id, visibility).await.unwrap()
    }
    /// Change an entry's metadata where it is.
    fn label(&self, id: &str, change: impl FnOnce(&mut KnowledgeEntryMeta)) {
        change(&mut self.store.entries.borrow_mut()[id].meta);
    }
    fn label_fixture(&self) {
        self.label(CLOUDFLARE, |meta| {
            meta.kind = "Case Study".into();
            meta.posted_at = Some("2025-03-01".into());
        });
        self.label(ALT, |meta| {
            meta.kind = "thread".into();
            meta.author = Some("Hridoy  Rehman".into());
            meta.handle = Some("hridoy".into());
            meta.posted_at = Some("2026-09-15T10:00:00.000Z".into());
        });
        self.label(BILLING, |meta| meta.kind = "thread".into());
        self.label(ADSPOST, |meta| meta.kind = "article".into());
    }
    /// Connect linking with these pair checks.
    fn connect_checks(&self, checks: Vec<KnowledgePairCheck>) -> Rc<Checks> {
        let checks = Rc::new(Checks(RefCell::new(checks)));
        self.search.connect_linking(KnowledgeLinkingConnection { pair_checks: Some(checks.clone()), link_gap_queued: None });
        checks
    }
}
fn refusal<T: std::fmt::Debug>(result: Result<T>) -> (KnowledgeErrorCode, String) {
    let error = result.unwrap_err();
    let error = error.downcast_ref::<KnowledgeError>().unwrap_or_else(|| panic!("{error:?}"));
    (error.code, error.message.clone())
}
fn entry_hits(response: &KnowledgeSearchResponse) -> Vec<&KnowledgeEntryHit> {
    let entry = |hit| match hit {
        &KnowledgeSearchHit::Entry(ref hit) => Some(hit),
        KnowledgeSearchHit::Concept(_) => None,
    };
    response.hits.iter().filter_map(entry).collect()
}
fn concept_hits(response: &KnowledgeSearchResponse) -> Vec<&KnowledgeConceptHit> {
    let concept = |hit| match hit {
        &KnowledgeSearchHit::Concept(ref hit) => Some(hit),
        KnowledgeSearchHit::Entry(_) => None,
    };
    response.hits.iter().filter_map(concept).collect()
}
fn entry_ids(response: &KnowledgeSearchResponse) -> Vec<String> {
    entry_hits(response).into_iter().map(|hit| hit.entry.meta.id.clone()).collect()
}
fn hit_of<'a>(response: &'a KnowledgeSearchResponse, id: &str) -> &'a KnowledgeEntryHit {
    entry_hits(response).into_iter().find(|hit| hit.entry.meta.id == id).unwrap_or_else(|| panic!("{id} in {:?}", entry_ids(response)))
}
fn matched(hit: &KnowledgeEntryHit) -> &KnowledgeEntryMatch {
    hit.r#match.as_ref().unwrap()
}
/// `ids.indexOf(id)`.
fn at(ids: &[String], id: &str) -> i64 {
    ids.iter().position(|other| other == id).map_or(-1, |at| at as i64)
}
fn has(ids: &[String], id: &str) -> bool {
    at(ids, id) >= 0
}
fn by_meaning(detail: &KnowledgeEntryDetail, id: &str) -> bool {
    let meaning = |reason: &KnowledgeRelatedReason| matches!(reason, KnowledgeRelatedReason::Meaning { .. });
    detail.similar.iter().flatten().any(|similar| similar.entry.meta.id == id && similar.reasons.iter().any(meaning))
}
fn fold(id: &str, r#type: &str, into: &str, merged: &str, similarity: f64) -> ConceptMergeOverlay {
    let created_at = "2026-10-27T10:00:00.000Z".into();
    ConceptMergeOverlay { id: id.into(), r#type: r#type.into(), into: into.into(), merged: strings([merged]), similarity, created_at }
}

/// Pair checks nothing asks by pair.
struct Checks(RefCell<Vec<KnowledgePairCheck>>);
impl KnowledgePairChecksPort for Checks {
    fn all(&self) -> Vec<KnowledgePairCheck> {
        self.0.borrow().clone()
    }
    fn get(&self, _a: &str, _b: &str) -> Option<KnowledgePairCheck> {
        None
    }
    fn on_change(&self, _listener: Rc<dyn Fn()>) -> Subscription {
        Subscription::new(|| {})
    }
}
fn check(a: &str, b: &str, verdict: KnowledgePairCheckVerdict, note: &str) -> KnowledgePairCheck {
    KnowledgePairCheck { a: a.into(), b: b.into(), verdict, note: Some(note.into()), checked_at: "2026-10-28T00:00:00.000Z".into() }
}

/// search by meaning finds an entry that shares no words with the query
#[rt::test]
async fn search_by_meaning() {
    let f = setup().await;
    f.search.idle().await;
    let result = f.find(json!({ "query": "Ranking in ChatGPT" })).await;
    let KnowledgeSearchHit::Entry(first) = &result.hits[0] else { panic!("{result:?}") };
    assert_eq!(first.entry.meta.id, CLOUDFLARE);
    assert!(first.score > 0.0 && first.score <= 1.0);
    assert_eq!(first.entry.citation, format!("[Cloudflare case study · @kev](orquester-knowledge:entry/{CLOUDFLARE})"));
    assert!((1..=240).contains(&first.entry.snippet.len()));
    assert_eq!(first.entry.link_count, 2);
    assert_eq!(result.searched, [SEO, SAAS, ADS]);
    f.search.stop().await;
}

/// BM25 finds words in titles, bodies and concepts; concept hits carry visible entry ids
#[rt::test]
async fn bm25_finds_words() {
    let f = setup_with(None, |_| {}).await;
    let result = f.find(json!({ "query": "stripe proration" })).await;
    assert_eq!(entry_ids(&result)[0], BILLING);
    let concept = concept_hits(&result)[0];
    assert_eq!(concept.concept.concept_ref.id, "tool-stripe");
    assert_eq!(concept.entry_ids, [BILLING]);
    assert_eq!(concept.entries, Some(vec![KnowledgeEntryTitle { id: BILLING.into(), title: "Annual billing".into() }]));
    let billing = entry_hits(&result)[0];
    assert_eq!(matched(billing).band, KnowledgeMatchBand::Strong);
    assert_eq!(matched(billing).terms, ["stripe", "proration"]);
    let KnowledgeSearchHit::Entry(first) = &result.hits[0] else { panic!("{result:?}") };
    assert!(first.entry.snippet.contains("Stripe makes proration easy"));
    f.search.stop().await;
}

/// a concept named like the query is listed among the best entries, even when more entries match than the page holds
#[rt::test]
async fn a_concept_named_like_the_query() {
    // Every matching entry is found by two or three signals (keyword, meaning, the concept's one-hop expansion); the concept by one. Their fused scores
    // are on different scales: the concept must still make the first page, scored by how much of the query its name holds.
    let f = setup().await;
    f.search.idle().await;
    for limit in [3, 6] {
        let result = f.find(json!({ "query": "comparison tables", "limit": limit })).await;
        let place = result.hits.iter().position(|hit| matches!(hit, KnowledgeSearchHit::Concept(_)));
        assert!(place.is_some_and(|place| place <= 1), "limit {limit}: listed with the best entries ({place:?})");
        let concept = concept_hits(&result)[0];
        assert_eq!(concept.concept.concept_ref.id, "tactic-comparison-tables");
        assert_eq!(concept.score, 1.0);
    }
    // A concept matched in its description or attributes only is listed after the entries.
    let described = f.find(json!({ "query": "stripe proration", "limit": 2 })).await;
    assert!(concept_hits(&described).iter().all(|hit| hit.score < 1.0));
    f.search.stop().await;
}

/// the collections filter narrows within visibility; unknown or hidden names are refused with what is visible
#[rt::test]
async fn the_collections_filter_narrows() {
    use KnowledgeErrorCode::{Invalid, UnknownCollection};
    let f = setup_with(None, |_| {}).await;
    let narrowed = f.find(json!({ "query": "tables", "collections": ["seo"], "limit": 25 })).await;
    assert_eq!(sorted(entry_ids(&narrowed)), sorted([ALT, CLOUDFLARE]));
    assert_eq!(narrowed.searched, [SEO]);
    let all = f.ids(json!({ "query": "tables", "limit": 25 })).await;
    assert!(has(&all, UNFILED_NOTE), "Unfiled entries are found by `all` callers");

    let (code, message) = f.refused(&ALL, json!({ "query": "x", "collections": ["Marketing"] })).await;
    assert_eq!(code, UnknownCollection);
    assert!(["SEO", "SaaS", "Ads"].iter().all(|name| message.contains(name)), "{message}");
    let (code, message) = f.refused(&seo_only(), json!({ "query": "x", "collections": ["SaaS"] })).await;
    assert_eq!(code, UnknownCollection);
    assert!(message.contains("SEO") && !message.contains("Ads"), "{message}");
    assert_eq!(f.refused(&ALL, json!({ "query": "  " })).await.0, Invalid);
    // The Unfiled pseudo-collection, as in the entries and graph routes: only for callers who see everything.
    let unfiled = f.ids(json!({ "query": "tables", "collections": ["unfiled"], "limit": 25 })).await;
    assert_eq!(unfiled, [UNFILED_NOTE]);
    let both = f.ids(json!({ "query": "tables", "collections": ["Unfiled", "SEO"], "limit": 25 })).await;
    assert_eq!(sorted(both), sorted([ALT, CLOUDFLARE, UNFILED_NOTE]));
    let hidden = f.refused(&seo_only(), json!({ "query": "tables", "collections": ["unfiled"] })).await;
    assert_eq!(hidden.0, UnknownCollection);
    assert_eq!(f.find(json!({ "query": "tables", "limit": 1 })).await.hits.len(), 1);
    f.search.stop().await;
}

/// semantic candidates are selected within the live collection scope, including multi-chunk entries
#[rt::test]
async fn semantic_candidates_within_the_live_scope() {
    const VISIBLE: &str = "ke_visibleentry";
    let store = FakeStore::new();
    store.collection(SEO, "SEO");
    store.collection(SAAS, "SaaS");
    // More than CANDIDATES hidden entries beat the visible entry by vector similarity. The visible multi-chunk match must still be returned.
    let hidden: Vec<String> = (0..128).map(|i| format!("ke_{:0>12}", num::to_string_radix(f64::from(i), 32))).collect();
    for id in &hidden {
        store.put(id, "ranking chatgpt", &[SAAS], |_| {}, true);
    }
    // The final chunks contain only semantic matches; earlier chunks include filler. Keep enough prose for the token-budget chunker to emit several
    // pure-semantic chunks.
    let body = format!("{}{}", "filler ".repeat(280), "LLM visibility: answer engines surface sites with fresh FAQs. ".repeat(60));
    save(&store, VISIBLE, &body, &[SEO], "Fresh FAQs");
    let f = searching(store, Some(FakeEmbedder::new(Default::default()))).await;
    f.search.start().await;
    f.search.idle().await;
    assert!(!has(&f.ids(json!({ "query": "ranking chatgpt", "limit": 25 })).await, VISIBLE));
    let ranking = || json!({ "query": "ranking chatgpt" });
    assert_eq!(entry_ids(&f.find_as(&seo_only(), ranking()).await), [VISIBLE]);
    assert_eq!(f.ids(json!({ "query": "ranking chatgpt", "collections": [SEO] })).await, [VISIBLE]);
    assert_eq!(f.find_as(&only(&[]), ranking()).await.hits, []);

    // Relabelling changes metadata without re-embedding: every query must read the current scope.
    f.label(VISIBLE, |meta| meta.collections = strings([SAAS]));
    f.label(&hidden[0], |meta| meta.collections = strings([SEO]));
    f.store.emit(&KnowledgeEntryChange { kind: KnowledgeEntryChangeKind::Relabelled, entry_ids: vec![VISIBLE.into(), hidden[0].clone()] });
    assert_eq!(entry_ids(&f.find_as(&seo_only(), ranking()).await), [hidden[0].as_str()]);
    f.search.stop().await;
}

/// a new, unlinked entry is searchable by text and meaning as soon as it is indexed
#[rt::test]
async fn a_new_entry_is_searchable_once_indexed() {
    const ID: &str = "ke_newnewnewnew";
    let model = embedder().unwrap();
    let f = setup_with(Some(model.clone()), |_| {}).await;
    save(&f.store, ID, "LLM visibility: answer engines surface sites with fresh FAQs.", &[SEO], "FAQ freshness");
    f.search.index_entries(&strings([ID])).await.unwrap();
    assert!(model.texts.get() > 0);
    assert_eq!(f.ids(json!({ "query": "FAQs" })).await[0], ID);
    assert!(has(&f.ids(json!({ "query": "appear in chatgpt" })).await, ID));
    // Store events index too (edits re-index; deletes drop the doc).
    let edit = |meta: &mut KnowledgeEntryMeta| meta.title = "Onboarding".into();
    f.store.put(ID, "Completely different words about onboarding emails.", &[SEO], edit, false);
    f.search.idle().await;
    assert_eq!(f.ids(json!({ "query": "onboarding" })).await[0], ID);
    f.store.remove(ID);
    f.search.idle().await;
    assert!(!has(&f.ids(json!({ "query": "onboarding" })).await, ID));
    f.search.stop().await;
}

/// without a runtime, or when the model fails, search degrades to text and never fails
#[rt::test]
async fn search_degrades_to_text() {
    let none = setup_with(None, |_| {}).await;
    assert!(none.ids(json!({ "query": "Ranking in ChatGPT" })).await.is_empty());
    assert_eq!(none.ids(json!({ "query": "cloudflare" })).await[0], CLOUDFLARE);

    let failing = FakeEmbedder::new(Default::default());
    failing.fail_with.replace(Some(Error::new("model file missing")));
    let broken = setup_with(Some(failing), |_| {}).await;
    assert_eq!(broken.ids(json!({ "query": "cloudflare" })).await[0], CLOUDFLARE);

    // The runtime arrives: meaning search starts working.
    broken.embedders.set(Some(FakeEmbedder::new(Default::default())));
    broken.search.idle().await;
    assert_eq!(broken.ids(json!({ "query": "Ranking in ChatGPT" })).await[0], CLOUDFLARE);
}

/// startup and model arrival fill similar-entry details without a search
#[rt::test]
async fn model_arrival_fills_similar_entries() {
    const LLM: &str = "ke_llmllmllmllm";
    let more = |store: &FakeStore| save(store, LLM, "ChatGPT and LLM answer engines cite the sources they trust.", &[SEO], "LLM citations");
    let f = setup_with(embedder(), more).await;
    f.search.idle().await;
    assert!(by_meaning(&f.detail(CLOUDFLARE, &ALL).await.unwrap(), LLM));
    let none = setup_with(None, more).await;
    let detail = none.detail(CLOUDFLARE, &ALL).await.unwrap();
    assert!(!detail.similar.iter().flatten().any(|similar| by_meaning(&detail, &similar.entry.meta.id)));
    none.embedders.set(Some(FakeEmbedder::new(Default::default())));
    none.search.idle().await;
    assert!(by_meaning(&none.detail(CLOUDFLARE, &ALL).await.unwrap(), LLM), "model installation fills read views without a query");
    f.search.stop().await;
}

/// read views: lists, details, items and graphs respect visibility
#[rt::test]
async fn read_views_respect_visibility() {
    use KnowledgeErrorCode::{Invalid, NotFound, UnknownCollection};
    let f = setup_with(None, |_| {}).await;
    let seo = seo_only();
    assert_eq!(f.listed(json!({ "collection": "unfiled" }), &ALL).await, [UNFILED_NOTE]);
    assert_eq!(f.listed(json!({}), &seo).await, [ALT, CLOUDFLARE]);
    assert_eq!(refusal(f.list(json!({ "collection": "unfiled" }), &seo).await).0, UnknownCollection);
    assert_eq!(refusal(f.list(json!({ "cursor": "garbage" }), &ALL).await).0, Invalid);

    let detail = f.detail(CLOUDFLARE, &seo).await.unwrap();
    assert!(detail.entry.body.starts_with("Case study"));
    assert_eq!(sorted(detail.concepts.iter().map(|concept| &concept.id)), ["platform-perplexity", "tactic-comparison-tables"]);
    let related: Vec<&str> = detail.related.iter().map(|entry| entry.meta.id.as_str()).collect();
    assert_eq!(related, [ALT], "BILLING shares the concept but is hidden");
    assert_eq!(f.detail(BILLING, &seo).await, None);

    let item = f.search.item("tactic-comparison-tables", &seo).await.unwrap().unwrap().item;
    let KnowledgeItem::Concept { concept } = item else { panic!("{item:?}") };
    assert_eq!(sorted(concept.entries.iter().map(|entry| &entry.meta.id)), sorted([ALT, CLOUDFLARE]));
    assert_eq!(concept.neighbors.iter().map(|neighbour| neighbour.concept.id.as_str()).collect::<Vec<_>>(), ["platform-perplexity"]);
    assert_eq!(concept.collections, [SEO]);
    assert_eq!(f.search.item("tool-stripe", &seo).await.unwrap(), None);
    assert!(matches!(f.search.item(ALT, &ALL).await.unwrap().unwrap().item, KnowledgeItem::Entry { .. }));

    let saas = KnowledgeGraphQuery { collections: Some(SAAS.into()), ..Default::default() };
    let graph = f.search.graph_view(&saas, &ALL).unwrap();
    assert_eq!(sorted(graph.nodes.iter().map(|node| &node.concept_ref.id)), ["tactic-comparison-tables", "tool-stripe"]);
    assert_eq!(refusal(f.search.graph_view(&saas, &seo)).0, UnknownCollection);
    let stripe = KnowledgeGraphQuery { focus: Some("tool-stripe".into()), ..Default::default() };
    assert_eq!(refusal(f.search.graph_view(&stripe, &seo)).0, NotFound);
    f.search.stop().await;
}

/// vectors are cached under the hash of the text that was embedded, not the hash the store claims
#[rt::test]
async fn vectors_are_cached_under_the_embedded_text() {
    let f = setup().await;
    // A hand-edited entry file whose frontmatter still carries the old body's hash.
    let ads = f.store.entries.borrow()[ADSPOST].clone();
    let edited = |meta: &mut KnowledgeEntryMeta| {
        meta.title = "Edited by hand".into();
        meta.content_hash = ads.meta.content_hash.clone();
    };
    f.store.put("ke_stalestalest", "Notes about iOS app store screenshots and android listings.", &[SEO], edited, true);
    assert_eq!(ads.body, "Cap the daily budget while a campaign learns; raise spend after 50 conversions.");
    f.search.index_entries(&strings(["ke_stalestalest"])).await.unwrap();
    f.search.idle().await;
    // The ads entry must keep its own meaning (a query sharing no word with it), not the edited entry's.
    assert_eq!(f.ids(json!({ "query": "cpc", "limit": 25 })).await[0], ADSPOST);
    f.search.stop().await;
}

/// a save returns within its bounded embedding wait while a stalled model finishes later
#[rt::test(paused)]
async fn a_save_returns_within_its_bounded_wait() {
    const ID: &str = "ke_slowslowslow";
    let model = embedder().unwrap();
    let f = setup_with(Some(model.clone()), |_| {}).await;
    f.search.idle().await;
    let (gate, started) = (Deferred::<()>::new(), Deferred::<()>::new());
    let (open, begun, own) = (gate.promise(), started.clone(), Rc::downgrade(&model));
    model.embed_with.replace(Some(Rc::new(move |texts, kind| {
        let (open, begun, own) = (open.clone(), begun.clone(), own.upgrade().unwrap());
        Box::pin(async move {
            if texts.iter().any(|text| text.contains("onboarding")) {
                begun.resolve(());
                open.await;
            }
            own.embed_texts(&texts, kind).await
        })
    })));
    save(&f.store, ID, "Welcome emails: onboarding sequences that convert.", &[SEO], "Onboarding emails");
    let indexing = f.search.index_entries(&strings([ID]));
    started.promise().await;
    time::advance(2_000).await;
    rt::promise::tick().await;
    assert!(indexing.is_settled(), "the save must not wait beyond the documented two-second bound");
    indexing.await.unwrap();
    assert!(has(&f.ids(json!({ "query": "welcome emails" })).await, ID), "searchable by text while its model call is pending");
    assert!(f.search.vector_index().entry_vector(ID).is_none());
    gate.resolve(());
    f.search.idle().await;
    assert!(f.search.vector_index().entry_vector(ID).is_some(), "the background embedding completes after the caller returns");
    f.search.stop().await;
}

// Retrieval spec: docs/superpowers/specs/2026-10-27-knowledge-retrieval-phase0-1-design.md

/// Id, title, body and vector.
type Placed = (&'static str, &'static str, &'static str, Vec<f32>);
/// External model answers are fixed geometric fixtures; the real index and ranking remain in use.
async fn geometric_search(entries: Vec<Placed>, thresholds: KnowledgeVectorThresholds) -> Fixture {
    let store = FakeStore::new();
    for (id, title, body, _) in &entries {
        save(&store, id, body, &[], title);
    }
    let dimensions = entries[0].3.len();
    let options = FakeEmbedderOptions { dimensions: Some(dimensions), groups: Some(Vec::new()), thresholds: Some(thresholds), ..Default::default() };
    let embedder = FakeEmbedder::new(options);
    let vector = move |text: &str, kind: KnowledgeEmbedKind| -> Rc<[f32]> {
        if kind == KnowledgeEmbedKind::Query {
            return (0..dimensions).map(|dimension| if dimension == 0 { 1.0 } else { 0.0 }).collect();
        }
        let entry = entries.iter().find(|(_, title, ..)| text.contains(title));
        entry.unwrap_or_else(|| panic!("unexpected passage: {text}")).3.as_slice().into()
    };
    embedder.embed_with.replace(Some(Rc::new(move |texts, kind| {
        let vectors = texts.iter().map(|text| vector(text, kind)).collect();
        Box::pin(async move { Ok(vectors) })
    })));
    let f = searching(store, Some(embedder)).await;
    f.search.start().await;
    f.search.idle().await;
    f
}
const GEOMETRIC: KnowledgeVectorThresholds = KnowledgeVectorThresholds { minimum: 0.1, good: 0.5, strong: 0.7, duplicate: 0.95 };

/// filters constrain keyword, meaning, expansion and concept candidates before ranking
#[rt::test]
async fn filters_constrain_the_candidates() {
    let f = setup().await;
    f.label_fixture();
    f.search.idle().await;
    let threads = f.find(json!({ "query": "comparison tables competitor pricing", "filters": { "kinds": ["thread"] }, "limit": 25 })).await;
    assert_eq!(sorted(entry_ids(&threads)), sorted([ALT, BILLING]));
    assert!(matched(hit_of(&threads, BILLING)).via.contains(&KnowledgeMatchSignal::Concept));
    for hit in concept_hits(&threads) {
        assert!(hit.entry_ids.iter().all(|id| [ALT, BILLING].contains(&id.as_str())));
    }
    let kevin = f.ids(json!({ "query": "ranking in chatgpt", "filters": { "authors": ["Kevin"] } })).await;
    assert_eq!(kevin, [CLOUDFLARE], "the semantic signal uses the same filter");
    let none = f.find(json!({ "query": "comparison tables", "filters": { "kinds": ["podcast"] } })).await;
    assert_eq!((none.hits, none.total, none.next_cursor), (vec![], Some(0), Some(None)));
    let refused = f.refused(&ALL, json!({ "query": "tables", "filters": { "postedAfter": "yesterday" } })).await;
    assert_eq!(refused.0, KnowledgeErrorCode::Invalid);
    f.search.stop().await;
}

/// hidden entries never leak through examples, expansion, concept hits or facets
#[rt::test]
async fn hidden_entries_never_leak() {
    const TWIN: &str = "ke_hiddentwin12";
    let f = setup().await;
    let seo = seo_only();
    f.label_fixture();
    f.search.idle().await;
    // A hidden example is refused like an unknown one, naming the id.
    let unlike = json!({ "query": "x", "similarTo": [ALT], "unlike": [BILLING] });
    for asked in [json!({ "similarTo": [BILLING] }), unlike, json!({ "similarTo": ["ke_nosuchentry1"] })] {
        let (code, message) = f.refused(&seo, asked).await;
        assert_eq!(code, KnowledgeErrorCode::NotFound);
        assert!(message.contains("ke_"), "{message}");
    }
    // A near-copy of CLOUDFLARE in a collection the profile cannot see.
    let copy = "How Cloudflare got cited by AI answer engines like Perplexity and Gemini.";
    save(&f.store, TWIN, copy, &[SAAS], "Cloudflare case study");
    f.search.index_entries(&strings([TWIN])).await.unwrap();
    assert_eq!(f.ids(json!({ "similarTo": [CLOUDFLARE] })).await[0], TWIN, "the user sees it");
    let like = f.find_as(&seo, json!({ "similarTo": [CLOUDFLARE], "facets": true, "limit": 25 })).await;
    assert!(entry_ids(&like).iter().all(|id| id == ALT));
    assert_eq!(like.searched, [SEO]);
    let facets = like.facets.as_ref().unwrap();
    assert!(facets.collections.iter().all(|facet| facet.value == SEO && facet.label == "SEO"), "no Unfiled, no hidden collection");
    assert_eq!(Some(facets.kinds.iter().map(|facet| facet.count).sum()), like.total);

    let expanded = f.find_as(&seo, json!({ "query": "perplexity", "limit": 25 })).await;
    assert!(has(&entry_ids(&expanded), ALT), "visible expansion remains available without a filter");
    let billing = f.find_as(&seo, json!({ "query": "stripe annual billing", "limit": 25 })).await;
    assert!(!has(&entry_ids(&billing), BILLING));
    // Expansion and concepts under a filter, for a profile.
    for query in ["perplexity", "comparison tables"] {
        let result = f.find_as(&seo, json!({ "query": query, "filters": { "kinds": ["thread"] }, "facets": true, "limit": 25 })).await;
        assert!(entry_ids(&result).iter().all(|id| id == ALT), "{query}");
        for hit in concept_hits(&result) {
            assert_ne!(hit.concept.concept_ref.id, "tool-stripe", "{query}");
            assert_eq!(hit.entry_ids, [ALT], "{query}");
            assert_eq!(hit.entries, Some(vec![KnowledgeEntryTitle { id: ALT.into(), title: "Alternatives pages".into() }]), "{query}");
        }
        let facets = result.facets.unwrap();
        assert!(facets.collections.iter().chain(&facets.kinds).all(|facet| facet.count <= 1), "{query}");
        assert!(facets.collections.iter().all(|facet| facet.value == SEO), "{query}");
    }
    f.search.stop().await;
}

/// a concept merged into a hidden one is shown as itself: search, entry and concept details and the graph never name the hidden one
#[rt::test]
async fn a_concept_merged_into_a_hidden_one_is_shown_as_itself() {
    let f = setup().await;
    let seo = seo_only();
    let stripe =
        json!({ "aliases": ["stripe.com"], "attributes": { "description": { "value": "Payments for SaaS billing", "confidence": 1 } } });
    let nodes = [
        node("tool-stripe", "Stripe", &files(&[BILLING]), stripe),
        node("tool-tables", "Comparison tables tool", &files(&[ALT]), json!({})),
    ];
    f.load(&nodes, &[]).await;
    f.graph.set_concept_merges(vec![fold("cm_tools", "tool", "tool-stripe", "tool-tables", 0.93)]);
    f.search.idle().await;
    let assert_no_leak = |shown: String| assert!(!re!("stripe|payments", "i").test(&shown), "{shown}");
    let shown = KnowledgeConceptRef { id: "tool-tables".into(), name: "Comparison tables tool".into(), r#type: "tool".into() };
    let found = f.find_as(&seo, json!({ "query": "comparison tables tool" })).await;
    let concepts: Vec<&KnowledgeHitConcept> = concept_hits(&found).into_iter().map(|hit| &hit.concept).collect();
    assert_eq!(concepts, [&KnowledgeHitConcept { concept_ref: shown.clone(), description: None }]);
    assert_no_leak(format!("{found:?}"));
    for query in ["stripe", "payments"] {
        assert!(concept_hits(&f.find_as(&seo, json!({ "query": query })).await).is_empty(), "{query}");
    }
    let entry = f.detail(ALT, &seo).await.unwrap();
    assert_eq!(entry.concepts, [shown]);
    assert_no_leak(format!("{entry:?}"));
    let concept = f.concept("tool-tables", &seo).await;
    assert_eq!(concept.concept.concept_ref.id, "tool-tables");
    assert_no_leak(format!("{concept:?}"));
    assert_eq!(f.search.concept_detail("tool-stripe", &seo).await, None);
    assert_no_leak(format!("{:?}", f.search.graph_view(&Default::default(), &seo).unwrap()));
    // The user sees the merge as it is.
    assert_eq!(f.concept("tool-tables", &ALL).await.concept.concept_ref.id, "tool-stripe");
    f.search.stop().await;
}

/// a concept detail lists every visible entry id behind it, merged sources included, newest first, up to 2,000
#[rt::test]
async fn a_concept_detail_lists_every_visible_entry() {
    let many: Vec<String> = (0..2_005).map(|i| format!("ke_many{i:08}")).collect();
    let more = |store: &FakeStore| {
        for id in &many {
            store.put(id, &format!("Note {id} about pricing pages."), &[SEO], |_| {}, true);
        }
    };
    let f = setup_with(None, more).await;
    let behind = |ids: &[String], other: &str| ids.iter().map(String::as_str).chain([other]).map(|id| format!("{id}.md")).collect::<Vec<_>>();
    let nodes = [
        node("tactic-pricing", "Pricing pages", &behind(&many[..1_000], BILLING), json!({})),
        node("tactic-pricing-page", "Pricing page", &behind(&many[1_000..], ALT), json!({})),
        node("tactic-small", "Small", &files(&[CLOUDFLARE, BILLING]), json!({})),
    ];
    f.load(&nodes, &[]).await;
    f.graph.set_concept_merges(vec![fold("cm_pricing", "tactic", "tactic-pricing", "tactic-pricing-page", 0.95)]);
    f.search.idle().await;
    let detail = f.concept("tactic-pricing-page", &seo_only()).await;
    let newest: Vec<String> = many.iter().rev().cloned().collect();
    // Newest first; the hidden BILLING and the oldest past 2,000 left out.
    assert!(detail.entry_ids.as_deref() == Some(&newest[..2_000]), "{:?}", detail.entry_ids.map(|ids| ids.len()));
    assert_eq!(strings(detail.entries.iter().map(|entry| &entry.meta.id)), newest[..50]);
    let small = f.concept("tactic-small", &seo_only()).await.entry_ids;
    assert_eq!(small, Some(strings([CLOUDFLARE])), "a hidden entry is never listed");
    assert_eq!(f.concept("tactic-small", &ALL).await.entry_ids, Some(strings([BILLING, CLOUDFLARE])));
    f.search.stop().await;
}

/// a Person's concept detail lists the entries that person wrote first, then the rest newest first
#[rt::test]
async fn a_persons_own_entries_are_listed_first() {
    const OWN: &str = "ke_jasonpost001";
    const ALIAS: &str = "ke_jasonpost002";
    const NOTES: [&str; 3] = ["ke_claudenote01", "ke_claudenote02", "ke_claudenote03"];
    let more = |store: &FakeStore| {
        let write = |id: &str, body: &str, title: &str, kind: &str, author: &str, handle: Option<&str>| {
            let change = |meta: &mut KnowledgeEntryMeta| {
                (meta.title, meta.kind) = (title.into(), kind.into());
                (meta.author, meta.handle) = (Some(author.into()), handle.map(Into::into));
            };
            store.put(id, body, &[SEO], change, true);
        };
        let post = "heres how to make any phone hit a US audience";
        write(OWN, post, "Make any phone hit a US audience", "post", "jason", Some("jasonugc"));
        // Saved later, under one of the person's aliases and no handle.
        write(ALIAS, "48 hours of warm-up", "Warm-up thread", "thread", "Jason UGC", None);
        // Research notes citing him, all newer than his posts.
        for id in NOTES {
            write(id, "jason recommends an ISP proxy", &format!("Synthesis {id}"), "synthesis", "Claude (research)", None);
        }
    };
    let f = setup_with(None, more).await;
    let [first, second, third] = NOTES;
    let jason = json!({ "type": "Person", "aliases": ["Jason UGC"], "attributes": { "handle": { "value": "jasonugc", "confidence": 1 } } });
    let nodes = [
        node("person-jason", "jason", &files(&[OWN, ALIAS, first, second, third]), jason),
        node("tactic-proxy", "ISP proxy", &files(&[OWN, first, second, third]), json!({})),
    ];
    f.load(&nodes, &[]).await;
    f.search.idle().await;
    let person = f.concept("person-jason", &ALL).await;
    let expected = strings([ALIAS, OWN, third, second, first]);
    assert_eq!(strings(person.entries.iter().map(|entry| &entry.meta.id)), expected);
    assert_eq!(person.entry_ids, Some(expected));
    // Any other concept: newest first, whoever wrote them.
    assert_eq!(f.concept("tactic-proxy", &ALL).await.entry_ids, Some(strings([third, second, first, OWN])));
    f.search.stop().await;
}

const LIKE: &str = "ke_likeseedaaaa";
const UNLIKE: &str = "ke_zunlikeseed1";
const FIRST: &str = "ke_candidateaa1";
const SECOND: &str = "ke_candidatebb1";

/// query by example ranks toward positive and away from negative examples, excluding both
#[rt::test]
async fn query_by_example() {
    let entries = vec![
        (LIKE, "Positive fixture", "source", vec![1.0, 0.0]),
        (UNLIKE, "Negative fixture", "avoid", vec![0.8, 0.6]),
        (FIRST, "Candidate Alpha", "needle", vec![0.8, 0.6]),
        (SECOND, "Candidate Beta", "other", vec![0.8, -0.6]),
    ];
    let f = geometric_search(entries, GEOMETRIC).await;
    let positive = f.find(json!({ "similarTo": [LIKE], "limit": 25 })).await;
    let ids = entry_ids(&positive);
    assert_eq!(ids[0], FIRST, "equal positive cosine starts with the smaller candidate id");
    assert!(!has(&ids, LIKE));
    assert!(concept_hits(&positive).is_empty());
    assert!(entry_hits(&positive).iter().all(|hit| matched(hit).via == [KnowledgeMatchSignal::Similar]));
    let negative = f.ids(json!({ "similarTo": [LIKE], "unlike": [UNLIKE], "limit": 25 })).await;
    assert_eq!(negative, [SECOND, FIRST], "the negative vector changes the ranking, beyond excluding the example");
    let both = f.find(json!({ "query": "needle", "similarTo": [LIKE], "unlike": [UNLIKE], "limit": 25 })).await;
    assert_eq!(entry_ids(&both)[0], FIRST);
    let signals = [KnowledgeMatchSignal::Keyword, KnowledgeMatchSignal::Meaning, KnowledgeMatchSignal::Similar];
    assert_eq!(matched(entry_hits(&both)[0]).via, signals);
    assert!(!has(&f.ids(json!({ "query": "needle", "unlike": [FIRST] })).await, FIRST));
    assert_eq!(f.refused(&ALL, json!({ "similarTo": strings([LIKE; 11]) })).await.0, KnowledgeErrorCode::Invalid);
    assert_eq!(f.refused(&ALL, json!({ "query": "   ", "similarTo": [] })).await.0, KnowledgeErrorCode::Invalid);
    f.search.stop().await;
}

/// query by example with unlike, on a model whose vectors sit in a narrow cone: unlike never empties it or changes what matches
#[rt::test]
async fn query_by_example_in_a_narrow_cone() {
    // Both candidates have cosine 0.91 to the positive example, above the supplied 0.9 floor.
    const UP: f32 = 0.953_939_2;
    let entries = vec![
        (LIKE, "Positive fixture", "source", vec![0.3, 0.0, UP]),
        (UNLIKE, "Negative fixture", "avoid", vec![-0.3, 0.0, UP]),
        (FIRST, "Candidate Alpha", "first", vec![0.0, 0.3, UP]),
        (SECOND, "Candidate Beta", "second", vec![0.0, -0.3, UP]),
    ];
    let cone = KnowledgeVectorThresholds { minimum: 0.9, good: 0.93, strong: 0.96, duplicate: 0.995 };
    let f = geometric_search(entries, cone).await;
    let steered = f.ids(json!({ "similarTo": [LIKE], "unlike": [UNLIKE], "limit": 25 })).await;
    assert_eq!(sorted(steered), [FIRST, SECOND]);
    f.search.stop().await;
}

/// query by example without vectors falls back to BM25 over the examples' titles and openings
#[rt::test]
async fn query_by_example_without_vectors() {
    const PRICING: &str = "ke_pricingpage1";
    let f = setup_with(None, |_| {}).await;
    save(&f.store, PRICING, "Offer annual plans on the pricing page: two months free beats a discount code.", &[SAAS], "Pricing page");
    f.search.index_entries(&strings([PRICING])).await.unwrap();
    let result = f.find(json!({ "similarTo": [BILLING], "limit": 25 })).await;
    let ids = entry_ids(&result);
    assert_eq!(ids[0], PRICING);
    assert!(!has(&ids, BILLING));
    for hit in entry_hits(&result) {
        assert_eq!((&matched(hit).via[..], &matched(hit).passage), (&[KnowledgeMatchSignal::Similar][..], &None));
    }
    f.search.stop().await;
}

/// search pages with a cursor: stable pages, a total, concept hits on the first page only
#[rt::test]
async fn search_pages_with_a_cursor() {
    const QUERY: &str = "tables competitor pricing perplexity";
    let f = setup().await;
    f.search.idle().await;
    let full = f.find(json!({ "query": QUERY, "limit": 25 })).await;
    assert_eq!(full.next_cursor, Some(None));
    assert_eq!(full.total, Some(4));
    let ranking = entry_ids(&full);
    assert_eq!(sorted(&ranking), sorted([ALT, BILLING, CLOUDFLARE, UNFILED_NOTE]));

    let (mut seen, mut concepts, mut pages) = (Vec::new(), 0, 0);
    let mut cursor: Option<String> = None;
    loop {
        let mut asked = json!({ "query": "tables  competitor pricing perplexity ", "limit": 2 });
        if let Some(cursor) = &cursor {
            asked["cursor"] = json!(cursor);
        }
        let page = f.find(asked).await;
        assert_eq!(page.total, full.total);
        assert!(page.hits.len() <= 2);
        assert!(pages == 0 || concept_hits(&page).is_empty(), "concepts only on the first page");
        concepts += concept_hits(&page).len();
        seen.extend(entry_ids(&page));
        pages += 1;
        assert!(pages <= 5, "the cursor must advance through the known result set");
        cursor = page.next_cursor.unwrap();
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(seen, ranking, "pages concatenate to the full ranking");
    assert!(concepts <= 1, "floor(2/3) → at most one concept hit");

    let first = f.find(json!({ "query": QUERY, "limit": 1 })).await;
    let next = first.next_cursor.clone().flatten().unwrap();
    // Another query, sort, filter or visibility.
    for (visibility, asked) in [
        (ALL, json!({ "query": "tables", "limit": 1, "cursor": next })),
        (ALL, json!({ "query": QUERY, "sort": "newest", "cursor": next })),
        (ALL, json!({ "query": QUERY, "filters": { "kinds": ["note"] }, "cursor": next })),
        (seo_only(), json!({ "query": QUERY, "cursor": next })),
    ] {
        assert_eq!(f.refused(&visibility, asked.clone()).await.0, KnowledgeErrorCode::Invalid, "{asked}");
    }
    let forged = |cursor: Value| base64::encode_url(json::stringify(&cursor));
    for bad in ["garbage".to_owned(), forged(json!({ "v": 2, "o": 1, "h": "x" })), forged(json!({ "v": 1, "o": -1, "h": "x" }))] {
        assert_eq!(f.refused(&ALL, json!({ "query": "tables", "cursor": bad })).await.0, KnowledgeErrorCode::Invalid, "{bad}");
    }
    let filtered = f.find(json!({ "query": QUERY, "filters": { "kinds": ["thread", "note"] }, "limit": 1 })).await;
    let filtered = filtered.next_cursor.flatten().unwrap();
    f.find(json!({ "query": QUERY, "filters": { "kinds": ["NOTE", "Thread"] }, "cursor": filtered })).await;
    // The same request with another limit keeps going.
    let rest = f.ids(json!({ "query": QUERY, "limit": 25, "cursor": next })).await;
    let continued = [entry_ids(&first), rest].concat();
    assert_eq!(continued, ranking[..continued.len()]);
    f.search.stop().await;
}

/// The part of the body a hit's passage names, asserting it is inside it and one of several chunks.
fn passage_of<'a>(hit: &KnowledgeEntryHit, body: &'a str) -> (&'a str, KnowledgeMatchPassage) {
    let passage = matched(hit).passage.clone().unwrap();
    assert!(passage.chunks >= 2 && passage.start >= 0 && passage.end <= body.len() as i64 && passage.start < passage.end, "{passage:?}");
    (&body[passage.start as usize..passage.end as usize], passage)
}

/// match explanations: via in order, terms as typed, passage offsets into the body, expansion concepts
#[rt::test]
async fn match_explanations() {
    const LONG: &str = "ke_longlonglong";
    let f = setup().await;
    let filler = (0..200).map(|i| format!("filler{i}")).collect::<Vec<_>>().join(" ");
    let body = format!("{filler}\nRaise the cpc budget only after the campaign learns.");
    save(&f.store, LONG, &body, &[ADS], "Long notes");
    f.search.index_entries(&strings([LONG])).await.unwrap();
    f.search.idle().await;

    let result = f.find(json!({ "query": "CPC Budget", "limit": 25 })).await;
    let hit = hit_of(&result, LONG);
    assert_eq!(matched(hit).via[..2], [KnowledgeMatchSignal::Keyword, KnowledgeMatchSignal::Meaning]);
    assert_eq!(matched(hit).terms, ["cpc", "budget"]);
    let (text, passage) = passage_of(hit, &body);
    assert!(passage.chunk >= 1 && passage.chunk < passage.chunks);
    assert!(text.contains("cpc budget"), "offsets are into the body, never the embedding header");
    assert_eq!(matched(hit).band, KnowledgeMatchBand::Strong);
    assert!(hit.entry.snippet.contains("cpc budget"));

    // A concept-only hit names the seed concepts.
    let expanded = f.find(json!({ "query": "perplexity", "limit": 25 })).await;
    let via_concept = matched(hit_of(&expanded, ALT));
    assert!(via_concept.via.contains(&KnowledgeMatchSignal::Concept));
    assert!(via_concept.concepts.iter().any(|concept| concept.id == "tactic-comparison-tables"));
    assert!(via_concept.terms.is_empty());
    assert_eq!(via_concept.passage, None);
    assert_eq!(via_concept.band, KnowledgeMatchBand::Good, "concept expansion is at least good");
    f.search.stop().await;
}

/// a long entry's passage is the chunk that holds the query's words when it is about as close in meaning as the closest
#[rt::test]
async fn a_long_entrys_passage_holds_the_querys_words() {
    const LONG: &str = "ke_longsurveyaa";
    let f = setup().await;
    // The first window is all ads words (closest to "cpc budget" by meaning, none of its words); the last one names them among other words.
    let ads = (0..200).map(|i| if i % 2 == 0 { "campaign" } else { "ads" }).collect::<Vec<_>>().join(" ");
    let other = (0..60).map(|i| format!("note{i}")).collect::<Vec<_>>().join(" ");
    let body = format!("{ads} {other} raise the cpc budget after learning");
    save(&f.store, LONG, &body, &[ADS], "Ads notes");
    f.search.index_entries(&strings([LONG])).await.unwrap();
    f.search.idle().await;
    let result = f.find(json!({ "query": "cpc budget", "limit": 25 })).await;
    let hit = hit_of(&result, LONG);
    let (text, passage) = passage_of(hit, &body);
    assert_eq!(passage.chunk, passage.chunks - 1);
    assert!(text.contains("cpc budget"));
    assert!(hit.entry.snippet.contains("cpc budget"));
    f.search.stop().await;
}

/// a survey ranks below an entry that matches as well, unless the query asks for a survey
#[rt::test]
async fn a_survey_ranks_below_an_entry_that_matches_as_well() {
    const SURVEY: &str = "ke_aaaasurveyaa";
    const POST: &str = "ke_bbbbpostbbbb";
    let f = setup_with(embedder(), |store| {
        // Ids in the order a tie is broken: the survey first.
        let text = "Raise the ads budget only after the campaign learns.";
        save_as(store, SURVEY, text, ADS, "Ads", "synthesis");
        save_as(store, POST, text, ADS, "Ads", "post");
    })
    .await;
    f.search.idle().await;
    let order = async |query: &str| {
        let mut ids = f.ids(json!({ "query": query, "diverse": false })).await;
        ids.retain(|id| id == SURVEY || id == POST);
        ids
    };
    assert_eq!(order("ads budget campaign").await, [POST, SURVEY]);
    assert_eq!(order("ads budget campaign overview").await, [SURVEY, POST]);
    f.search.stop().await;
}

/// the other side of a checked disagreement the query finds comes up next to it; a consistent check moves nothing
#[rt::test]
async fn the_other_side_of_a_disagreement_comes_up() {
    const GMAIL: &str = "ke_gmailgmailgm";
    const OUTLOOK: &str = "ke_outlookoutlo";
    let f = text_only(|store| {
        let ads = |id: &str, body: &str, title: &str| save(store, id, body, &[ADS], title);
        ads(GMAIL, "Use Gmail: the email provider matters. Gmail is the email provider TikTok trusts.", "Email provider for TikTok");
        ads("ke_fillerfiller", "Which email provider? Any email provider works for newsletters.", "Newsletters");
        ads("ke_fillertwotwo", "An email provider with good deliverability helps cold outreach.", "Cold outreach");
        ads(OUTLOOK, "Make an Outlook or Proton email and sign up with it.", "13 steps");
    })
    .await;
    let order = async || f.ids(json!({ "query": "email provider" })).await;
    let before = order().await;
    assert_eq!(before[0], GMAIL);
    assert!(at(&before, OUTLOOK) > 2, "{before:?}");
    let checks = f.connect_checks(vec![check(GMAIL, OUTLOOK, KnowledgePairCheckVerdict::Consistent, "Both need an email")]);
    assert_eq!(order().await, before);
    let note = "A says only a Gmail email provider is safe, B an Outlook one";
    checks.0.replace(vec![check(GMAIL, OUTLOOK, KnowledgePairCheckVerdict::Contradicts, note)]);
    let after = order().await;
    assert_eq!(after[..2], [GMAIL, OUTLOOK]);
    assert_eq!(sorted(&after), sorted(&before), "the same hits");
    f.search.stop().await;
}

/// a hit another hit brought up still brings up its own other side; a disagreement whose note is not about the query moves nothing
#[rt::test]
async fn a_hit_brought_up_brings_up_its_own_other_side() {
    const JASON: &str = "ke_jasonjasonja";
    const DANIEL: &str = "ke_danieldaniel";
    const EMA: &str = "ke_emaemaemaema";
    const OFF_TOPIC: &str = "ke_offtopicoffo";
    let f = text_only(|store| {
        let ads = |id: &str, body: &str, title: &str| save(store, id, body, &[ADS], title);
        ads(JASON, "VPN or proxy for the account: buy an ISP proxy. Proxy, VPN, account.", "VPN proxy account");
        ads(DANIEL, "Self-host a VPN for the account instead of a shared proxy.", "VPN proxy");
        for i in 0..6 {
            ads(&format!("ke_fillerfill0{i}"), &format!("A VPN or proxy note {i}."), &format!("VPN proxy filler {i}"));
        }
        ads(EMA, "Install a VPN (NordVPN) before you open the app, then keep it on for days and days.", "Seven steps");
        ads(OFF_TOPIC, "The warm-up matters more than the proxy.", "Warm-up");
    })
    .await;
    let order = async || f.ids(json!({ "query": "vpn proxy account", "limit": 20 })).await;
    let before = order().await;
    assert!(at(&before, EMA) > 3 && at(&before, OFF_TOPIC) > 3, "{before:?}");
    let contradicts = |a: &str, b: &str, note: &str| check(a, b, KnowledgePairCheckVerdict::Contradicts, note);
    f.connect_checks(vec![
        contradicts(DANIEL, JASON, "jason buys an ISP proxy for the account; daniel says a shared proxy gets flagged."),
        contradicts(DANIEL, EMA, "Ema uses NordVPN for the account; daniel says a shared VPN gets the account banned."),
        contradicts(JASON, OFF_TOPIC, "jason says set up a proxy first; the other says warm-up comes first."),
    ]);
    let after = order().await;
    // jason brings up daniel (proxy, account); daniel, though brought up, brings up Ema (vpn, account).
    assert_eq!(at(&after, DANIEL), at(&after, JASON) + 1, "{after:?}");
    assert_eq!(at(&after, EMA), at(&after, DANIEL) + 1, "{after:?}");
    // jason and the warm-up post disagree about something the note holds one query word of: it stays put.
    let moved = i64::from(at(&before, EMA) > at(&before, OFF_TOPIC));
    assert_eq!(at(&after, OFF_TOPIC), at(&before, OFF_TOPIC) + moved, "{after:?}");
    f.search.stop().await;
}

/// a query that asks how long: "long" is the question, a stated duration matches and is the passage shown
#[rt::test]
async fn how_long_matches_a_stated_duration() {
    const AS_LONG: &str = "ke_aslongasyoul";
    const HOURS: &str = "ke_fortyeighthh";
    let f = text_only(|store| {
        let long = "Keep posting as long as you like; the account will grow. Warm vibes, long captions.";
        save(store, AS_LONG, long, &[ADS], "Posting for a long time");
        let steps = "Make an account with a fresh email and warm up the account.\nThen warm it up for 48 hours before you post.";
        save(store, HOURS, steps, &[ADS], "Account steps");
    })
    .await;
    let result = f.find(json!({ "query": "how long to warm up an account", "limit": 10 })).await;
    let ids = entry_ids(&result);
    assert!(at(&ids, HOURS) < at(&ids, AS_LONG) || !has(&ids, AS_LONG), "{ids:?}");
    let hit = hit_of(&result, HOURS);
    assert!(hit.entry.snippet.contains("48 hours"));
    assert!(!has(&matched(hit).terms, "long"));
    f.search.stop().await;
}

/// a query word matches the forms and synonyms the entries use: a phone is an iPhone or a device, warm is warming
#[rt::test]
async fn a_query_word_matches_its_forms_and_synonyms() {
    const IPHONE: &str = "ke_iphoneiphone";
    const DEVICE: &str = "ke_devicedevice";
    const WARMING: &str = "ke_warmingwarmi";
    let f = text_only(|store| {
        save(store, IPHONE, "- 5 tiktok accounts on each iphone\n- warm up each account for 3 days", &[ADS], "Zero to app");
        save(store, DEVICE, "Only create 2-3 TikTok accounts maximum per device.", &[ADS], "iPhone setup");
        save(store, WARMING, "8 3-5 days of warming up\n9 Fill a profile", &[ADS], "Super short guide");
    })
    .await;
    let phone = f.find(json!({ "query": "tiktok accounts per phone", "limit": 10 })).await;
    for id in [IPHONE, DEVICE] {
        let terms = &matched(hit_of(&phone, id)).terms;
        assert!(has(terms, "phone") && has(terms, "accounts"), "{id} holds {terms:?}");
    }
    let warm = f.ids(json!({ "query": "warm", "limit": 10 })).await;
    assert!(has(&warm, WARMING) && has(&warm, IPHONE), "{warm:?}");
    let groups = f.search.term_groups(&strings(["warm", "phone"]));
    assert_eq!(groups, [strings(["warm", "warming"]), strings(["phone", "iphone", "device"])], "only forms and synonyms some entry holds");
    f.search.stop().await;
}

/// a query that asks how many: "many" is the question, and the passage shown states a number beside the query's words
#[rt::test]
async fn how_many_shows_a_stated_number() {
    const MANY: &str = "ke_manymanymany";
    let f = text_only(|store| {
        let body = "Accounts on a phone get flagged when you overdo it.\n\nRun 5 accounts on each phone, no more.";
        save(store, MANY, body, &[ADS], "Phone farm");
    })
    .await;
    let many = f.find(json!({ "query": "how many accounts per phone", "limit": 10 })).await;
    let many = hit_of(&many, MANY);
    assert!(many.entry.snippet.starts_with("Run 5 accounts on each phone"), "{}", many.entry.snippet);
    assert!(!has(&matched(many).terms, "many"));
    let plain = f.find(json!({ "query": "accounts per phone", "limit": 10 })).await;
    // Not asked how many: the first passage holding as many words.
    assert!(hit_of(&plain, MANY).entry.snippet.starts_with("Accounts on a phone get flagged"));
    f.search.stop().await;
}

/// a query that asks how long ranks an entry that states no duration beside its subject below one that does
#[rt::test]
async fn how_long_ranks_an_entry_without_a_duration_lower() {
    const NONE: &str = "ke_noduration01";
    const HOURS: &str = "ke_fortyeight01";
    let f = text_only(|store| {
        let body = "Warm up the account properly: warming up matters more than the VPN. Warm, warm, warm.";
        save(store, NONE, body, &[ADS], "Warm-up matters more than VPN; check the account after 60 days");
        save(store, HOURS, "Then warm it up for 48 hours before you post.", &[ADS], "13 steps");
        for i in 0..8 {
            save(store, &format!("ke_filleraccnt{i}"), &format!("An account note {i}."), &[ADS], &format!("Account {i}"));
        }
    })
    .await;
    let plain = f.ids(json!({ "query": "warm up an account", "limit": 10 })).await;
    assert!(at(&plain, NONE) < at(&plain, HOURS), "{plain:?}");
    let long = f.ids(json!({ "query": "how long to warm up an account", "limit": 10 })).await;
    assert!(at(&long, HOURS) < at(&long, NONE), "its 60 days check the account, not the warm-up: {long:?}");
    f.search.stop().await;
}

/// match bands reflect semantic thresholds and lexical coverage through search results
#[rt::test]
async fn match_bands() {
    use KnowledgeMatchBand::{Good, Strong, Weak};
    let far = 0.96_f64.sqrt() as f32;
    let entries = vec![
        ("ke_bandstrong01", "Semantic high", "unrelated", vec![0.8, 0.6]),
        ("ke_bandgood0001", "Semantic medium", "unrelated", vec![0.6, 0.8]),
        ("ke_bandweak0001", "Semantic low", "unrelated", vec![0.2, far]),
        ("ke_bandfull0001", "Lexical full", "needle haystack pin", vec![0.0, 1.0]),
        ("ke_bandhalf0001", "Lexical majority", "needle haystack", vec![0.0, 1.0]),
        ("ke_bandpart0001", "Lexical partial", "needle", vec![0.0, 1.0]),
        ("ke_bandboth0001", "Multiple signals", "needle haystack pin", vec![0.2, far]),
    ];
    let f = geometric_search(entries, GEOMETRIC).await;
    let bands = async || {
        let result = f.find(json!({ "query": "needle haystack pin", "limit": 25 })).await;
        let mut bands: Vec<(String, KnowledgeMatchBand)> =
            entry_hits(&result).into_iter().map(|hit| (hit.entry.meta.id.clone(), matched(hit).band)).collect();
        bands.sort();
        bands
    };
    let expected = |bands: &[(&str, KnowledgeMatchBand)]| -> Vec<(String, KnowledgeMatchBand)> {
        bands.iter().map(|(name, band)| (format!("ke_band{name}"), *band)).collect()
    };
    let every = [("both0001", Strong), ("full0001", Good), ("good0001", Good), ("half0001", Good), ("part0001", Weak), ("strong01", Strong), ("weak0001", Weak)];
    assert_eq!(bands().await, expected(&every));
    f.embedders.set(None);
    assert_eq!(bands().await, expected(&[("both0001", Good), ("full0001", Good), ("half0001", Good), ("part0001", Weak)]));
    f.search.stop().await;
}

/// newest orders matches by save time and recent boosts newer posts
#[rt::test]
async fn newest_and_recent() {
    const OLD: &str = "ke_churnaaaaaaa";
    const NEW: &str = "ke_churnbbbbbbb";
    let f = setup_with(None, |_| {}).await;
    let newest = f.find(json!({ "query": "tables competitor", "sort": "newest", "limit": 25 })).await;
    let saved: Vec<&String> = entry_hits(&newest).into_iter().map(|hit| &hit.entry.meta.saved_at).collect();
    assert!(saved.is_sorted_by(|a, b| a >= b), "{saved:?}");
    assert!(saved.len() >= 3);

    time::mock_now(date::parse("2026-10-27T00:00:00.000Z") as i64);
    // Identical text: relevance keeps id order (the old post first); recent prefers the new post.
    for (id, days) in [(OLD, 720), (NEW, 1)] {
        let posted = date::iso(time::now_ms() - days * 86_400_000);
        let change = |meta: &mut KnowledgeEntryMeta| {
            meta.title = "Churn interviews".into();
            meta.posted_at = Some(posted);
        };
        f.store.put(id, "Churn interviews: call every cancelled customer within a week.", &[SAAS], change, true);
    }
    f.search.index_entries(&strings([OLD, NEW])).await.unwrap();
    assert_eq!(f.ids(json!({ "query": "churn interviews", "diverse": false })).await, [OLD, NEW]);
    assert_eq!(f.ids(json!({ "query": "churn interviews", "sort": "recent", "diverse": false })).await, [NEW, OLD]);

    // An unknown sort is refused where the request is read: `KnowledgeSearchRequest` holds known ones only.
    assert!(json::from_value::<KnowledgeSearchRequest>(json!({ "query": "x", "sort": "oldest" })).is_err());
    f.search.stop().await;
}

/// diversity (MMR) spreads near-identical results apart, deterministically
#[rt::test]
async fn diversity_spreads_near_copies_apart() {
    const A: &str = "ke_dupaaaaaaaaa";
    const B: &str = "ke_dupbbbbbbbbb";
    const OTHER: &str = "ke_otherccccccc";
    let store = FakeStore::new();
    store.collection(ADS, "Ads");
    save(&store, A, "Ads budget campaign spend tips.", &[ADS], "Ads tips");
    save(&store, B, "Ads budget campaign spend tips.", &[ADS], "Ads tips");
    save(&store, OTHER, "Ads budget for an iOS app store launch, screenshots first.", &[ADS], "Launch ads");
    let f = searching(store, embedder()).await;
    f.search.start().await;
    f.search.idle().await;
    assert_eq!(f.ids(json!({ "query": "ads budget", "diverse": false })).await, [A, B, OTHER]);
    for _ in 0..2 {
        assert_eq!(f.ids(json!({ "query": "ads budget" })).await, [A, OTHER, B], "the same request, the same order");
    }
    assert_eq!(f.ids(json!({ "query": "ads budget", "sort": "newest" })).await, [OTHER, B, A], "newest is never diversified");
    f.search.stop().await;
}

/// search facets count the complete match set before paging and only when requested
#[rt::test]
async fn facets_count_the_complete_match_set() {
    let f = setup_with(None, |_| {}).await;
    f.label_fixture();
    let result = f.find(json!({ "query": "tables competitor pricing", "limit": 1, "facets": true })).await;
    assert_eq!(result.hits.len(), 1);
    assert_eq!(result.total, Some(4));
    let facets = result.facets.unwrap();
    let count = |value: &str, count: i64| KnowledgeFacetCount { value: value.into(), label: value.into(), count };
    assert_eq!(facets.kinds, [count("thread", 2), count("Case Study", 1), count("note", 1)]);
    assert_eq!(facets.years, [count("2026", 3), count("2025", 1)]);
    assert!(facets.collections.iter().any(|facet| facet.value == "unfiled" && facet.count == 1));
    assert_eq!(f.find(json!({ "query": "tables" })).await.facets, None);
    f.search.stop().await;
}

/// entry lists take the search filters
#[rt::test]
async fn entry_lists_take_the_search_filters() {
    let f = setup_with(None, |_| {}).await;
    f.label_fixture();
    let saved_after = f.store.entries.borrow()[ADSPOST].meta.saved_at.clone();
    let expected: [(Value, &[&str]); 7] = [
        (json!({ "kinds": "thread" }), &[BILLING, ALT]),
        (json!({ "kinds": "thread,case study" }), &[BILLING, ALT, CLOUDFLARE]),
        (json!({ "authors": "@kev, Hridoy Rehman" }), &[ALT, CLOUDFLARE]),
        (json!({ "years": "2025" }), &[CLOUDFLARE]),
        (json!({ "postedAfter": "2026-01-01" }), &[ALT]),
        (json!({ "savedAfter": saved_after }), &[UNFILED_NOTE, ADSPOST]),
        (json!({ "kinds": "thread", "collection": SAAS }), &[BILLING]),
    ];
    for (query, ids) in expected {
        assert_eq!(f.listed(query.clone(), &ALL).await, ids, "{query}");
    }
    assert_eq!(f.listed(json!({ "kinds": "thread" }), &seo_only()).await, [ALT]);
    assert_eq!(refusal(f.list(json!({ "postedBefore": "soon" }), &ALL).await).0, KnowledgeErrorCode::Invalid);
    f.search.stop().await;
}

/// entry cursors retain timestamp ties and collection filters across every page
#[rt::test]
async fn entry_cursors_retain_ties_and_filters() {
    const A: &str = "ke_pageaaaaaaaa";
    const C: &str = "ke_pageaaaaaaac";
    const E: &str = "ke_pageaaaaaaae";
    let f = setup_with(None, |store| {
        let put = |id: &str, body: &str, collection: &str, kind: &str, day: u32| {
            let change = |meta: &mut KnowledgeEntryMeta| {
                meta.kind = kind.into();
                meta.saved_at = format!("2026-10-0{day}T00:00:00.000Z");
            };
            store.put(id, body, &[collection], change, true);
        };
        // Import order differs from save order, and C/A share a timestamp. Hidden entries and a different kind fall between them in the unfiltered
        // ordering.
        put(C, "Third", SEO, "note", 2);
        put("ke_pageaaaaaaab", "Hidden", SAAS, "note", 3);
        put(A, "First", SEO, "note", 2);
        put("ke_pageaaaaaaad", "Other kind", SEO, "post", 2);
        put(E, "Fifth", SEO, "note", 4);
    })
    .await;
    let mut ids = Vec::new();
    let mut cursor: Option<String> = None;
    for page in 0..5 {
        let query = KnowledgeEntriesQuery { collection: Some(SEO.into()), kinds: Some("note".into()), limit: Some(1), cursor, ..Default::default() };
        let result = f.search.list_entries(&query, &ALL).await.unwrap();
        assert_eq!(result.entries.len(), 1);
        ids.push(result.entries[0].meta.id.clone());
        assert_eq!(result.next_cursor.is_some(), page < 4);
        cursor = result.next_cursor;
    }
    assert_eq!(ids, [E, C, A, ALT, CLOUDFLARE]);
    f.search.stop().await;
}

/// a title edit re-embeds an entry; a relabel or a postedAt edit does not
#[rt::test]
async fn a_title_edit_re_embeds_an_entry() {
    let model = embedder().unwrap();
    let f = setup_with(Some(model.clone()), |_| {}).await;
    f.search.idle().await;
    let texts = model.texts.get();

    // Relabel: collections change, nothing is embedded.
    f.label(ALT, |meta| meta.collections = strings([SEO, SAAS]));
    f.store.emit(&KnowledgeEntryChange { kind: KnowledgeEntryChangeKind::Relabelled, entry_ids: strings([ALT]) });
    f.search.idle().await;
    assert_eq!(model.texts.get(), texts);

    // posted_at is not in the embedding header.
    let alt = f.store.entries.borrow()[ALT].clone();
    let posted = |meta: &mut KnowledgeEntryMeta| {
        meta.title = alt.meta.title.clone();
        meta.posted_at = Some("2026-01-01".into());
    };
    f.store.put(ALT, &alt.body, &[SEO, SAAS], posted, false);
    f.search.idle().await;
    assert_eq!(model.texts.get(), texts);

    // A title edit changes the cache key: embedded again, vectors changed.
    f.store.put(ALT, &alt.body, &[SEO, SAAS], |meta| meta.title = "Competitor comparison pages".into(), false);
    f.search.idle().await;
    assert_eq!(model.texts.get(), texts + 1);
    // The new title is searchable at once.
    assert_eq!(f.ids(json!({ "query": "competitor comparison pages" })).await[0], ALT);
    f.search.stop().await;
}
