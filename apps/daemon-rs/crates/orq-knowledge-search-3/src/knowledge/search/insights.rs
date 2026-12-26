//! Port of apps/daemon/src/knowledge/search/insights.ts
//!
//! Insights (phase 2 spec docs/superpowers/specs/2026-10-27-knowledge-phase2-cross-graph-design.md, "Cross-graph derivations and insights"): what
//! crossing the concept graph with the similarity graph shows that neither shows alone, over the entries a scope lets through.
//! - Contradictions: [`find_contradictions`] over every visible pair, strongest first: checked ones; then a note that is not vague
//!   ([`note_strength`]: figures that meet, "a few days"); saved posts by different authors before a note's side ([`sides_tier`]); concrete
//!   opposing claims (figures apart, "only Gmail", "not to use NordVPN") before the rest; then by closeness in meaning plus [`CENTRALITY_WEIGHT`]
//!   × how central the contradicting concepts are to both entries ([`concept_centrality`]). 126 real entries: "Alex (1–2 days) vs Erikas (a few
//!   days)" was first, now Outlook vs Gmail; 5–7 vs 3–5 days last. One that makes the same point against the same entry as one ranked above it
//!   ([`same_point`]) is folded into it as `also`, each entry once, and by the side it joins (`also_joins`): the side it does not disagree with
//!   as well (an entry that disagrees with both sides joins neither, and its disagreements are shown).
//! - Bridges: entries (never a survey: [`is_survey_entry`]) whose distinctive concepts (`distinctive_limit`, by id and by name in any type; never
//!   a person, an organization, a product or an app: a named example) are shared with non-survey entries in at least 2 other clusters of two or
//!   more, each cluster tied by a strong claim ([`bridge_strong`]: advice, or a result with a figure), or else by two concepts; most clusters
//!   first, then most such concepts, then newest. 126 real entries: 36 bridges, the first eight surveys or hubs, many tied by "iOS" or "CAC"
//!   alone; 6 after.
//! - Single-source claims worth verifying: claims ([`SINGLE_SOURCE_TYPES`]) linked to exactly one visible entry (not a survey:
//!   [`is_survey_entry`]) that sits in a cluster of 3 or more, that no other visible entry backs in other words
//!   (`KnowledgeGraph::backing_concepts`), states the figure of (`stating`) or answers the same question of (`KnowledgeGraph::same_question`, or
//!   for a compound claim its main step: `answered_elsewhere_test`; 126 real entries: 73 → 58, "Create a new iCloud account with fresh Gmail and
//!   Apple ID" gone, its iCloud account step being Ema's too), that do not name the entry's or its cluster's topic (`names_topic`: its title, the
//!   cluster's label, a concept most of the cluster's entries link to) nor are a metric that states nothing ([`states_no_claim`]), and whose
//!   topic other entries of that cluster discuss: at least [`SINGLE_SOURCE_MIN_PEERS`] and [`SINGLE_SOURCE_MIN_SHARE`] of its other (non-survey)
//!   entries link to a concept the claim is linked to (never a person or an organization, nor a concept on most entries). Peers that discuss the
//!   topic and do not back the claim are what makes it worth checking. Ranked by what they came from (a saved post, thread or article before a
//!   note: [`note_tier`]), then centrality: the share of the cluster's peers that discuss its topic; taken one per entry in turn (entries by
//!   their most central claim), so one prolific entry does not fill the list.
//! - Link gaps: [`find_link_gaps`] at the model's `strong` threshold over non-survey entries, and once concept vectors are ready only pairs a
//!   claim of one is close to a claim of the other (`KnowledgeInsights::claims_close`); `queued` from the re-linker.
//!
//! Clusters are those of the similarity graph over the most recent [`KNOWLEDGE_SIMILARITY_GRAPH_MAX_NODES`] embedded entries (the default `k`;
//! the same clusters and labels as the Similarity layer while the base is under its default node count). Every list is counted before `limit`.
//! Cached per scope, limit, model, index generation, graph revision, pair checks and the visible entries; link gaps (the costly part, independent
//! of pair checks and `limit`) are cached on their own. Yields to the event loop while it computes.
use super::gaps::{FindLinkGapsOptions, KnowledgeLinkGapPair, find_link_gaps, link_gap_concept_key};
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    KNOWLEDGE_SIMILARITY_GRAPH_MAX_NODES, KnowledgeBridge, KnowledgeConceptPair, KnowledgeConceptRef, KnowledgeContradiction, KnowledgeContradictionJoins,
    KnowledgeContradictionSource, KnowledgeEntryMeta, KnowledgeEntrySummary, KnowledgeInsightsResponse, KnowledgeInsightsTotals, KnowledgeLinkGap,
    KnowledgeSingleSource,
};
use orq_knowledge_linking_1::knowledge::ports::{KnowledgePairCheckVerdict, KnowledgePairChecksPort, KnowledgeVectorIndex, KnowledgeVectorThresholds};
use orq_knowledge_search_1::knowledge::search::contradictions::{
    FindContradictionsOptions, KnowledgeContradictionFound, find_contradictions, is_survey_entry, pair_key_of,
};
use orq_knowledge_search_1::knowledge::search::graph::KnowledgeGraph;
use orq_knowledge_search_1::knowledge::search::same_question::{AnsweredElsewhereTest, SameQuestion, answered_elsewhere_test, concepts_by_type, names_topic};
use orq_knowledge_search_1::knowledge::search::visibility::{KnowledgeScope, entry_in_scope};
use orq_knowledge_search_2::knowledge::search::similarity::{
    KnowledgeClusterRef, KnowledgeSimilarity, KnowledgeSimilarityGraphOptions, KnowledgeSimilarityStore, NON_TOPIC_CONCEPT_TYPES, distinctive_limit, dot,
    newest_first, round, scope_key, yielder,
};
use orq_knowledge_transfer_1::knowledge::search::text::tokenize;
use rt::{Promise, crypto, json, num, re, sort, str16};
use serde_json::json;
use std::cell::{OnceCell, RefCell};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::rc::{Rc, Weak};
use std::sync::LazyLock;

pub const KNOWLEDGE_INSIGHTS_DEFAULT_LIMIT: usize = 20;
pub const KNOWLEDGE_INSIGHTS_MAX_LIMIT: usize = 50;
/// How insights are derived; part of the cache key.
const INSIGHTS_ALGORITHM: &str = "insights-v5";
/// Insights responses (and, separately, link-gap lists) kept.
const INSIGHTS_CACHE_SIZE: usize = 8;
/// Other clusters a bridge's distinctive concepts must reach.
const BRIDGE_MIN_CLUSTERS: usize = 2;
/// Concepts named per bridge.
const BRIDGE_CONCEPTS_MAX: usize = 5;
/// Concept types that name an example (a product or an app a post is about) rather than a topic: they tie no bridge.
const BRIDGE_EXAMPLE_TYPES: &[&str] = &["product", "app"];
/// Claims whose single source is worth checking: what someone did and what it gave. Not rules or guidelines: those restate a platform's policy, one
/// reference note per rule by design (126 real entries: 20 of the first 50 single-source items were App Store Preflight rules, each the only note on
/// its rule), and the policy is checked against the platform, not against other entries.
const SINGLE_SOURCE_TYPES: &[&str] = &["tactic", "result", "metric"];
/// Claims a link gap's topical test compares (126 real entries, 12 gaps at `strong`: in the 4 where a tactic of one has a close one in the other, the
/// two name one practice twice, such as "Post twice a day then once a day" and "2 posts per account per day"; the 8 without are neighbours by genre:
/// "Claude prompt to find your aha moment" ~ "polling and v2 fallbacks", whose closest concepts are "Downloads" ~ "Podcast downloads" or "ChatGPT" ~
/// "TikTok"). Not metrics or named things: siblings of one kind score as close as one thing does.
const GAP_CLAIM_TYPES: &[&str] = &["tactic", "rule", "guideline", "result"];
/// The cluster size from which an unbacked claim counts (peers that could have said it and did not).
const SINGLE_SOURCE_MIN_CLUSTER: i64 = 3;
/// Other entries of its cluster that must discuss a single-source claim's topic: at least 2, and at least a quarter of them (126 real entries: 2,298
/// claims on one entry, 456 whose topic two peers discuss, 208 whose topic a quarter of the cluster does).
const SINGLE_SOURCE_MIN_PEERS: usize = 2;
const SINGLE_SOURCE_MIN_SHARE: f64 = 0.25;
/// A topic concept linked to more than this share of the visible entries ("TikTok" on a third of them) says nothing about what a claim is about: it does
/// not make a peer discuss its topic.
const TOPIC_MAX_SHARE: f64 = 0.15;
/// What how central the contradicting concepts are to their entries ([`concept_centrality`], 0..1) weighs against closeness in meaning when
/// contradictions are ranked: 0.1 lets a pair whose concepts are what both entries are about pass a pair up to 0.05 closer whose concepts are a side
/// remark; meaning still decides between pairs further apart.
const CENTRALITY_WEIGHT: f64 = 0.1;
/// How much of the shorter note's words (the sides' names and the words every note uses aside) the other must hold for two disagreements with one entry
/// to make the same point. 126 real entries: the two research notes against daniel's self-hosted VPN ("a self-hosted Hetzner VPS makes TikTok see a
/// normal US home user" vs "IP-intelligence vendors label it datacenter", and vs "a residential-looking IP beats a datacenter one") share 0.6; jason's
/// ISP proxy and Ema's NordVPN against daniel share 0.3 or less with them.
const SAME_POINT_NOTE_OVERLAP: f64 = 0.5;
/// The share of the folded note's words the kept one must hold when a pair check found the two entries against the one consistent (they agree). 126 real
/// entries: Claude (research)'s note against yanme's 5 accounts per device has 0.46 of its words in Alex Nguyen's (which also speaks of warm-up); Alex's
/// two-point note against yanme is not folded into Evgeniy's one-point warm-up note.
const SAME_POINT_AGREED_OVERLAP: f64 = 0.4;

/// Options of [`KnowledgeInsights::new`]. Their functions must not hold a strong reference to it.
#[derive(Clone)]
pub struct KnowledgeInsightsOptions {
    pub store: Rc<dyn KnowledgeSimilarityStore>,
    pub graph: Rc<KnowledgeGraph>,
    /// Its `graph` and `cluster_labels_revision` are read.
    pub similarity: Rc<KnowledgeSimilarity>,
    /// The vector index, read per call; `None` while there is none.
    pub index: Rc<dyn Fn() -> Option<Rc<dyn KnowledgeVectorIndex>>>,
    /// An entry as the read views show it.
    pub summary: Rc<dyn Fn(&KnowledgeEntryMeta, &KnowledgeScope) -> KnowledgeEntrySummary>,
    /// Linking's LLM pair checks, read per call; `None` or answering `None`: none.
    pub pair_checks: Option<Rc<dyn Fn() -> Option<Rc<dyn KnowledgePairChecksPort>>>>,
    /// Moves whenever the pair checks change; `None`: never.
    pub pair_checks_revision: Option<Rc<dyn Fn() -> i64>>,
    /// Whether the re-linker has queued both entries of a link gap (read per response); `None`: never.
    pub link_gap_queued: Option<Rc<dyn Fn(&str, &str) -> bool>>,
    /// The entries whose text states a claim's figure (`KnowledgeSearch::entries_stating`), unscoped: a figure another visible entry states is no single
    /// source. `None`: none.
    pub stating: Option<Rc<dyn Fn(&str) -> Vec<String>>>,
}

/// The query of [`KnowledgeInsights::list`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KnowledgeInsightsListOptions {
    /// Items per list: 1..[`KNOWLEDGE_INSIGHTS_MAX_LIMIT`] (clamped), [`KNOWLEDGE_INSIGHTS_DEFAULT_LIMIT`] when `None`.
    pub limit: Option<i64>,
}

/// What insights compute and cache: the response with its gaps' `queued` still unset, and each gap's pair.
struct Computed {
    response: KnowledgeInsightsResponse,
    pairs: Vec<KnowledgeLinkGapPair>,
}

type GapPairs = Rc<[KnowledgeLinkGapPair]>;

/// Computations by key, the least recently used first.
type Cache<T> = RefCell<IndexMap<String, Promise<T>>>;

fn remember<T: Clone>(cache: &Cache<T>, key: String, make: impl FnOnce() -> Promise<T>) -> Promise<T> {
    let found = cache.borrow_mut().shift_remove(&key);
    let made = found.unwrap_or_else(make);
    let mut cache = cache.borrow_mut();
    cache.insert(key, made.clone());
    while cache.len() > INSIGHTS_CACHE_SIZE {
        cache.shift_remove_index(0);
    }
    made
}

/// `Number(a) - Number(b)` the other way round: what holds goes first.
fn first(x: bool, y: bool) -> Ordering {
    y.cmp(&x)
}

/// Highest first.
fn highest(x: f64, y: f64) -> Ordering {
    y.partial_cmp(&x).unwrap_or(Ordering::Equal)
}

/// A contradiction and what it is ranked by.
struct RankedContradiction {
    found: KnowledgeContradictionFound,
    similarity: Option<f64>,
    rank: f64,
    sides: i64,
    strength: NoteStrength,
    /// The entries folded into it, by the side they join.
    joins_a: Vec<String>,
    joins_b: Vec<String>,
}

/// A cluster a bridge reaches: the concepts that tie it, and whether one of them does so alone.
#[derive(Default)]
struct Tie {
    concepts: IndexSet<String>,
    strong: bool,
}

struct Bridge {
    meta: Rc<KnowledgeEntryMeta>,
    own: i64,
    /// The other clusters, those tied by the most concepts first.
    reached: Vec<i64>,
    concepts: Vec<KnowledgeConceptRef>,
}

/// An entry's single-source claims, most central first.
struct SingleSources {
    meta: Rc<KnowledgeEntryMeta>,
    cluster: i64,
    concepts: Vec<KnowledgeConceptRef>,
    best: f64,
}

/// A link gap's topical test ([`KnowledgeInsights::claims_close`]).
struct ClaimsClose {
    graph: Rc<KnowledgeGraph>,
    scope: KnowledgeScope,
    claims: RefCell<HashMap<String, Rc<[String]>>>,
    near: RefCell<HashMap<String, Rc<[String]>>>,
}
impl ClaimsClose {
    /// An entry's claims ([`GAP_CLAIM_TYPES`]), by the graph's own ids.
    fn claims_of(&self, id: &str) -> Rc<[String]> {
        if let Some(known) = self.claims.borrow().get(id) {
            return known.clone();
        }
        let concepts = self.graph.concepts_of_entry(id, &self.scope).into_iter().filter(|c| GAP_CLAIM_TYPES.contains(&c.r#type.to_lowercase().as_str()));
        let list: Rc<[String]> = concepts.map(|c| self.graph.canonical_concept_id(&c.id)).collect();
        self.claims.borrow_mut().insert(id.to_owned(), list.clone());
        list
    }
    fn near_of(&self, concept_id: &str) -> Rc<[String]> {
        if let Some(known) = self.near.borrow().get(concept_id) {
            return known.clone();
        }
        let list: Rc<[String]> = self.graph.similar_concept_ids(concept_id).unwrap_or_default().into();
        self.near.borrow_mut().insert(concept_id.to_owned(), list.clone());
        list
    }
    fn close(&self, x: &str, y: &str) -> bool {
        let theirs = self.claims_of(y);
        self.claims_of(x).iter().any(|id| self.near_of(id).iter().any(|other| theirs.contains(other)))
    }
}

/// Contradictions, bridges, single-source claims and link gaps (see the module header).
pub struct KnowledgeInsights {
    options: KnowledgeInsightsOptions,
    cache: Cache<Rc<Computed>>,
    gap_cache: Cache<GapPairs>,
    /// Shared computations outlive the call that starts them.
    this: Weak<Self>,
}
impl KnowledgeInsights {
    pub fn new(options: KnowledgeInsightsOptions) -> Rc<Self> {
        Rc::new_cyclic(|this| Self { options, cache: RefCell::default(), gap_cache: RefCell::default(), this: this.clone() })
    }
    /// Contradictions, bridges, single-source concepts and link gaps over what `scope` lets through. Dropping the future does not stop a computation
    /// others share.
    pub async fn list(&self, query: KnowledgeInsightsListOptions, scope: &KnowledgeScope) -> KnowledgeInsightsResponse {
        let limit = query.limit.map_or(KNOWLEDGE_INSIGHTS_DEFAULT_LIMIT, |limit| limit.clamp(1, KNOWLEDGE_INSIGHTS_MAX_LIMIT as i64) as usize);
        let options = &self.options;
        let visible: Rc<[Rc<KnowledgeEntryMeta>]> = options.store.list_meta().iter().filter(|meta| entry_in_scope(meta, scope)).cloned().collect();
        let vectors = (options.index)().and_then(|index| index.thresholds().map(|thresholds| (index, thresholds)));
        let mut fingerprint = crypto::sha256();
        for meta in visible.iter() {
            fingerprint.push(format!("{}\0{}\0{}\u{1}", meta.id, meta.updated_at, meta.collections.join(",")));
        }
        let base = json!([
            INSIGHTS_ALGORITHM,
            scope_key(scope),
            vectors.as_ref().and_then(|(index, _)| index.model_id()),
            vectors.as_ref().map(|(_, thresholds)| thresholds),
            vectors.as_ref().map(|(index, _)| index.generation()),
            options.graph.revision(),
            fingerprint.digest_base64(),
        ]);
        // Concept vectors (what the gaps' topical test and backing read) are part of both keys.
        let gaps_key = json::stringify(&json!([base, options.graph.backing_revision()]));
        // The clusters' LLM names are part of what insights show (a cluster ref's label).
        let key = json::stringify(&json!([
            base,
            limit,
            options.pair_checks_revision.as_ref().map_or(0, |revision| revision()),
            options.similarity.cluster_labels_revision(),
            options.graph.backing_revision(),
        ]));
        let Some(this) = self.this.upgrade() else { return KnowledgeInsightsResponse::default() };

        let index = vectors.as_ref().map(|(index, _)| index.clone());
        let gaps = match vectors {
            Some((index, thresholds)) => remember(&self.gap_cache, gaps_key, || self.find_gaps(&visible, scope, index, thresholds)),
            None => Promise::resolved(Rc::from([])),
        };
        let computed = remember(&self.cache, key, || {
            let (visible, scope) = (visible.clone(), scope.clone());
            rt::spawn(async move { Rc::new(this.compute(&visible, &scope, limit, index, gaps).await) })
        });
        let computed = computed.await;
        let mut response = computed.response.clone();
        for (gap, pair) in response.gaps.iter_mut().zip(&computed.pairs) {
            gap.queued = self.options.link_gap_queued.as_ref().is_some_and(|queued| queued(&pair.a, &pair.b));
        }
        response
    }

    fn find_gaps(
        &self,
        visible: &[Rc<KnowledgeEntryMeta>],
        scope: &KnowledgeScope,
        index: Rc<dyn KnowledgeVectorIndex>,
        thresholds: KnowledgeVectorThresholds,
    ) -> Promise<GapPairs> {
        // A survey is close to what it surveys and links its own concepts: never a side of a gap.
        let ids: Vec<String> = visible.iter().filter(|meta| !is_survey_entry(&meta.kind, &meta.title)).map(|meta| meta.id.clone()).collect();
        let (graph, scope, close) = (self.options.graph.clone(), scope.clone(), self.claims_close(scope));
        rt::spawn(async move {
            let concepts_of = |id: &str| graph.concepts_of_entry(id, &scope).iter().map(|concept| link_gap_concept_key(&concept.name)).collect();
            let related = close.map(|close| move |a: &str, b: &str| close.close(a, b) || close.close(b, a));
            let options = FindLinkGapsOptions {
                ids: &ids,
                index: &*index,
                concepts_of: &concepts_of,
                minimum: thresholds.strong,
                limit: usize::MAX,
                exclude: None,
                neighbours: None,
                related: related.as_ref().map(|related| related as &dyn Fn(&str, &str) -> bool),
            };
            find_link_gaps(options).await.into()
        })
    }

    /// A link gap's topical test: a claim of one entry ([`GAP_CLAIM_TYPES`]) has a concept close in meaning (`KnowledgeGraph::similar_concept_ids`)
    /// among the other's. Two entries merely close in meaning ("polling and v2 fallbacks" and "Reddit's push budgeter": both app engineering) pass no
    /// claim of theirs between them. `None` (every pair) while concept vectors are not ready.
    fn claims_close(&self, scope: &KnowledgeScope) -> Option<ClaimsClose> {
        let graph = self.options.graph.clone();
        graph.concept_vectors_ready().then(|| ClaimsClose { graph, scope: scope.clone(), claims: RefCell::default(), near: RefCell::default() })
    }

    async fn compute(
        &self,
        visible: &[Rc<KnowledgeEntryMeta>],
        scope: &KnowledgeScope,
        limit: usize,
        index: Option<Rc<dyn KnowledgeVectorIndex>>,
        gaps_ready: Promise<GapPairs>,
    ) -> Computed {
        let pause = yielder();
        let graph = &self.options.graph;
        let meta_of: IndexMap<&str, &Rc<KnowledgeEntryMeta>> = visible.iter().map(|meta| (meta.id.as_str(), meta)).collect();
        let summary_of = |id: &str| meta_of.get(id).map(|meta| (self.options.summary)(meta, scope)).unwrap_or_default();
        let is_survey = |meta: &KnowledgeEntryMeta| is_survey_entry(&meta.kind, &meta.title);

        // The similarity clusters (none without vectors).
        let drawn = match index {
            Some(_) => {
                let query = KnowledgeSimilarityGraphOptions { k: None, limit: Some(KNOWLEDGE_SIMILARITY_GRAPH_MAX_NODES as i64) };
                Some(self.options.similarity.graph(query, scope).await)
            }
            None => None,
        };
        let cluster_of: HashMap<&str, i64> = drawn.iter().flat_map(|drawn| &drawn.nodes).map(|node| (node.id.as_str(), node.cluster)).collect();
        let drawn_cluster = |cluster: i64| drawn.as_ref().and_then(|drawn| drawn.clusters.get(cluster as usize));
        let cluster_ref =
            |cluster: i64| drawn_cluster(cluster).map(|found| KnowledgeClusterRef { label: found.label.clone(), size: found.size }).unwrap_or_default();
        let cluster_size = |cluster: i64| drawn_cluster(cluster).map_or(0, |found| found.size);

        // Each visible entry's concepts and each concept's visible entries.
        let mut concepts_of: IndexMap<&str, Rc<[KnowledgeConceptRef]>> = IndexMap::new();
        let mut entries_of: HashMap<String, Vec<&str>> = HashMap::new();
        for meta in visible {
            let concepts: Rc<[KnowledgeConceptRef]> = graph.concepts_of_entry(&meta.id, scope).into();
            for concept in concepts.iter() {
                entries_of.entry(concept.id.clone()).or_default().push(&meta.id);
            }
            concepts_of.insert(&meta.id, concepts);
            pause().await;
        }
        let concepts = |id: &str| concepts_of.get(id).cloned().unwrap_or_default();
        let entries_behind = |concept_id: &str| entries_of.get(concept_id).map(Vec::as_slice).unwrap_or_default();
        let most = distinctive_limit(visible.len());

        // Contradictions.
        let vector_of = |id: &str| index.as_ref().and_then(|index| index.entry_vector(id));
        let neighbours = graph.neighbour_lookup(scope);
        let own_concepts: RefCell<HashMap<String, Rc<IndexSet<String>>>> = RefCell::default();
        let own_of = |id: &str| -> Rc<IndexSet<String>> {
            if let Some(known) = own_concepts.borrow().get(id) {
                return known.clone();
            }
            let set: Rc<IndexSet<String>> = Rc::new(graph.concept_ids_of_entry(id).iter().cloned().collect());
            own_concepts.borrow_mut().insert(id.to_owned(), set.clone());
            set
        };
        let centrality =
            |concept_id: &str, entry_id: &str| concept_centrality(&graph.canonical_concept_id(concept_id), &own_of(entry_id), &|id: &str| neighbours(id));
        let pair_checks = self.options.pair_checks.as_ref().and_then(|pair_checks| pair_checks());
        let entry_meta = |id: &str| meta_of.get(id).map(|meta| (*meta).clone());
        let found = find_contradictions(FindContradictionsOptions {
            graph: &**graph,
            scope,
            pair_checks: pair_checks.as_deref(),
            accept: &|id| meta_of.contains_key(id),
            entry_id: None,
            entry_meta: Some(&entry_meta),
        });
        let rank = |found: KnowledgeContradictionFound| -> RankedContradiction {
            let similarity = vector_of(&found.a).zip(vector_of(&found.b)).map(|(x, y)| dot(&x, &y));
            // The best of its concept pairs, each as central as it is to the less engaged of the two entries.
            let mut central = 0.0_f64;
            for pair in &found.pairs {
                let from_a = own_of(&found.a).contains(&graph.canonical_concept_id(&pair.from.id));
                let (of_a, of_b) = if from_a { (&pair.from.id, &pair.to.id) } else { (&pair.to.id, &pair.from.id) };
                central = central.max(centrality(of_a, &found.a).min(centrality(of_b, &found.b)));
            }
            let sides = meta_of.get(found.a.as_str()).zip(meta_of.get(found.b.as_str())).map_or(0, |(a, b)| sides_tier(a, b));
            RankedContradiction {
                similarity,
                rank: similarity.unwrap_or(0.0) + CENTRALITY_WEIGHT * central,
                sides,
                strength: note_strength(found.note.as_deref()),
                found,
                joins_a: Vec::new(),
                joins_b: Vec::new(),
            }
        };
        let mut contradictions: Vec<RankedContradiction> = found.into_values().map(rank).collect();
        // Strongest first ([`note_strength`], [`sides_tier`]): checked, not vague, saved posts by different authors before notes, concrete opposing
        // claims before the rest; then the closest.
        sort::sort_by(&mut contradictions, |x, y| {
            let checked = |item: &RankedContradiction| item.found.source == KnowledgeContradictionSource::Checked;
            first(checked(x), checked(y))
                .then_with(|| first(x.strength != NoteStrength::Vague, y.strength != NoteStrength::Vague))
                .then_with(|| x.sides.cmp(&y.sides))
                .then_with(|| first(x.strength == NoteStrength::Concrete, y.strength == NoteStrength::Concrete))
                .then_with(|| first(x.similarity.is_some(), y.similarity.is_some()))
                .then_with(|| highest(x.rank, y.rank))
                .then_with(|| str16::compare(&x.found.a, &y.found.a))
                .then_with(|| str16::compare(&x.found.b, &y.found.b))
        });
        // The same point against the same entry, made by several: shown once, the others as "also". `found` (X against O) joins a kept pair (S against
        // O) on S's side only when X does not disagree with S too: an entry that disagrees with both sides joins neither (its own disagreements are
        // shown as they are). A pair check that found X and S consistent says they agree: then it is the same point when X's note is mostly in S's
        // ([`same_point`]'s `agreed`).
        let disagree: HashSet<String> = contradictions.iter().map(|item| pair_key_of(&item.found.a, &item.found.b)).collect();
        let agreed = |x: &str, y: &str| {
            pair_checks.as_ref().and_then(|checks| checks.get(x, y)).is_some_and(|check| check.verdict == KnowledgePairCheckVerdict::Consistent)
        };
        let mut shown: Vec<RankedContradiction> = Vec::new();
        for item in contradictions {
            let found = &item.found;
            let mut folded = false;
            for twin in &mut shown {
                let shared = if twin.found.a == found.a || twin.found.a == found.b {
                    twin.found.a.clone()
                } else if twin.found.b == found.a || twin.found.b == found.b {
                    twin.found.b.clone()
                } else {
                    continue;
                };
                let other = if found.a == shared { &found.b } else { &found.a };
                let joined = if shared == twin.found.a { &twin.found.b } else { &twin.found.a };
                if disagree.contains(&pair_key_of(other, joined)) {
                    continue;
                }
                if !same_point(&twin.found, found, &entry_meta, SamePointOptions { agreed: agreed(other, joined) }) {
                    continue;
                }
                let side = if *joined == twin.found.a { &mut twin.joins_a } else { &mut twin.joins_b };
                if !side.contains(other) {
                    side.push(other.clone());
                }
                folded = true;
                break;
            }
            if !folded {
                shown.push(item);
            }
        }
        pause().await;

        // Bridges.
        let mut bridges: Vec<Bridge> = Vec::new();
        if drawn.is_some() {
            // Entries linked to a concept's name in any type ("iOS" as a Channel and as a Platform).
            let mut entries_by_name: HashMap<Rc<str>, HashSet<&str>> = HashMap::new();
            // Each name's key, worked out once: a name is on several entries.
            let mut key_of: HashMap<&str, Rc<str>> = HashMap::new();
            for (id, concepts) in &concepts_of {
                for concept in concepts.iter() {
                    let key = key_of.entry(&concept.name).or_insert_with(|| link_gap_concept_key(&concept.name).into());
                    entries_by_name.entry(key.clone()).or_default().insert(id);
                }
            }
            let survey_of: HashMap<&str, bool> = visible.iter().map(|meta| (meta.id.as_str(), is_survey(meta))).collect();
            let surveys = |id: &str| survey_of.get(id).copied().unwrap_or(false);
            for meta in visible {
                // A survey restates its sources: it ties clusters by construction, it bridges nothing.
                let Some(own) = cluster_of.get(meta.id.as_str()).copied().filter(|_| !surveys(&meta.id)) else { continue };
                let mut reached: IndexMap<i64, Tie> = IndexMap::new();
                let mut tying: Vec<KnowledgeConceptRef> = Vec::new();
                for concept in concepts(&meta.id).iter() {
                    // A named example (a product, an app, a person, an organization) is no shared topic.
                    let r#type = concept.r#type.to_lowercase();
                    if NON_TOPIC_CONCEPT_TYPES.contains(&r#type.as_str()) || BRIDGE_EXAMPLE_TYPES.contains(&r#type.as_str()) {
                        continue;
                    }
                    let others = entries_behind(&concept.id);
                    let named = || key_of.get(concept.name.as_str()).and_then(|key| entries_by_name.get(key)).map_or(0, HashSet::len);
                    if others.len() < 2 || others.len() as f64 > most || named() as f64 > most {
                        continue;
                    }
                    let strong = bridge_strong(concept);
                    let mut ties = false;
                    for other in others {
                        let cluster = if *other == meta.id || surveys(other) { None } else { cluster_of.get(other).copied() };
                        let Some(cluster) = cluster.filter(|cluster| *cluster != own && cluster_size(*cluster) >= 2) else { continue };
                        let tie = reached.entry(cluster).or_default();
                        tie.concepts.insert(concept.id.clone());
                        tie.strong |= strong;
                        ties = true;
                    }
                    if ties {
                        tying.push(concept.clone());
                    }
                }
                // A cluster reached through one weak concept alone ("CAC") is no bridge to it.
                let mut kept: Vec<(i64, Tie)> = reached.into_iter().filter(|(_, tie)| tie.strong || tie.concepts.len() >= 2).collect();
                if kept.len() >= BRIDGE_MIN_CLUSTERS {
                    sort::sort_by(&mut kept, |x, y| y.1.concepts.len().cmp(&x.1.concepts.len()).then_with(|| x.0.cmp(&y.0)));
                    tying.retain(|concept| kept.iter().any(|(_, tie)| tie.concepts.contains(&concept.id)));
                    sort::sort_by(&mut tying, |x, y| first(bridge_strong(x), bridge_strong(y)));
                    bridges.push(Bridge { meta: meta.clone(), own, reached: kept.into_iter().map(|(cluster, _)| cluster).collect(), concepts: tying });
                }
                pause().await;
            }
            sort::sort_by(&mut bridges, |x, y| {
                let most = y.reached.len().cmp(&x.reached.len()).then_with(|| y.concepts.len().cmp(&x.concepts.len()));
                most.then_with(|| newest_first(&x.meta, &y.meta))
            });
        }

        // Single-source claims whose topic the entry's cluster discusses, one per entry in turn.
        let mut per_entry: Vec<SingleSources> = Vec::new();
        let mut single_source_total = 0;
        if drawn.is_some() {
            let mut members: HashMap<i64, Vec<&str>> = HashMap::new();
            for meta in visible {
                if let Some(cluster) = cluster_of.get(meta.id.as_str())
                    && !is_survey(meta)
                {
                    members.entry(*cluster).or_default().push(&meta.id);
                }
            }
            let topic_max = (SINGLE_SOURCE_MIN_PEERS as f64).max(visible.len() as f64 * TOPIC_MAX_SHARE);
            let topic: RefCell<HashMap<String, bool>> = RefCell::default();
            // Whether a concept says what a claim is about: not who said it, not on most entries.
            let is_topic = |concept_id: &String| -> bool {
                if let Some(known) = topic.borrow().get(concept_id) {
                    return *known;
                }
                let r#type = graph.concept_type(concept_id).map(|r#type| r#type.to_lowercase());
                let is = r#type.is_some_and(|r#type| {
                    !NON_TOPIC_CONCEPT_TYPES.contains(&r#type.as_str()) && graph.visible_entries_of(concept_id, scope).len() as f64 <= topic_max
                });
                topic.borrow_mut().insert(concept_id.clone(), is);
                is
            };
            // What each cluster is about: its label, and the concepts (not people) most of its entries link to.
            let cluster_topics: RefCell<HashMap<i64, Rc<[String]>>> = RefCell::default();
            let topics_of = |cluster: i64| -> Rc<[String]> {
                if let Some(known) = cluster_topics.borrow().get(&cluster) {
                    return known.clone();
                }
                let mut list: Vec<String> = cluster_ref(cluster).label.into_iter().filter(|label| !label.is_empty()).collect();
                let ids = members.get(&cluster).map(Vec::as_slice).unwrap_or_default();
                let mut counts: IndexMap<String, (String, usize)> = IndexMap::new();
                for id in ids {
                    for concept in concepts(id).iter() {
                        if !NON_TOPIC_CONCEPT_TYPES.contains(&concept.r#type.to_lowercase().as_str()) {
                            counts.entry(concept.id.clone()).or_insert_with(|| (concept.name.clone(), 0)).1 += 1;
                        }
                    }
                }
                list.extend(counts.into_values().filter(|(_, count)| count * 2 > ids.len()).map(|(name, _)| name));
                let list: Rc<[String]> = list.into();
                cluster_topics.borrow_mut().insert(cluster, list.clone());
                list
            };
            // Another visible entry answering a claim's question: any concept of the visible entries linked to one other than the claim's.
            let answered: OnceCell<AnsweredElsewhereTest> = OnceCell::new();
            let answered_test = || {
                answered.get_or_init(|| {
                    let same_question = graph.answers_same_questions().then(|| {
                        let graph = graph.clone();
                        let same: SameQuestion = Rc::new(move |a, b| graph.same_question(a, b));
                        same
                    });
                    answered_elsewhere_test(concepts_by_type(meta_of.keys(), |id| concepts(id).to_vec(), None), same_question, graph.common_concept_words())
                })
            };
            for meta in visible {
                let Some(cluster) = cluster_of.get(meta.id.as_str()).copied() else { continue };
                if cluster_size(cluster) < SINGLE_SOURCE_MIN_CLUSTER || is_survey(meta) {
                    continue;
                }
                let peers: Vec<&str> = members.get(&cluster).into_iter().flatten().copied().filter(|id| *id != meta.id).collect();
                if peers.len() < SINGLE_SOURCE_MIN_PEERS {
                    continue;
                }
                let elsewhere = |ids: &[String]| ids.iter().any(|id| *id != meta.id && meta_of.contains_key(id.as_str()));
                let mut scored: Vec<(KnowledgeConceptRef, usize)> = Vec::new();
                let topics_named = topics_of(cluster);
                for concept in concepts(&meta.id).iter() {
                    if !SINGLE_SOURCE_TYPES.contains(&concept.r#type.to_lowercase().as_str()) || entries_behind(&concept.id).len() != 1 {
                        continue;
                    }
                    // The entry's or its cluster's topic ("Start an app from zero with $300…" on that title), or a metric it only names ("Payment
                    // conversion rate").
                    if std::iter::once(&meta.title).chain(topics_named.iter()).any(|topic| names_topic(&concept.name, topic))
                        || states_no_claim(&concept.name, &concept.r#type)
                    {
                        continue;
                    }
                    let near = neighbours(&graph.canonical_concept_id(&concept.id));
                    let topics: Vec<&String> = near.iter().filter(|id| is_topic(id)).collect();
                    if topics.is_empty() {
                        continue;
                    }
                    let discusses = |peer: &&&str| {
                        let own = own_of(peer);
                        topics.iter().any(|id| own.contains(*id))
                    };
                    let discussing = peers.iter().filter(discusses).count();
                    if (discussing as f64) < (SINGLE_SOURCE_MIN_PEERS as f64).max(SINGLE_SOURCE_MIN_SHARE * peers.len() as f64) {
                        continue;
                    }
                    // Another entry says it in other words: backed, not single-source.
                    if graph.backing_concepts(&concept.id).iter().any(|other| elsewhere(&graph.visible_entries_of(other, scope))) {
                        continue;
                    }
                    // Another entry states its figure in its text ("Candy Crush (231 configurable settings)").
                    if self.options.stating.as_ref().is_some_and(|stating| elsewhere(&stating(&concept.name))) {
                        continue;
                    }
                    // Another entry answers the same question, or names a compound's main step ("Create a new iCloud account …").
                    if answered_test()(concept, Some(&|other: &KnowledgeConceptRef| entries_behind(&other.id).iter().any(|id| *id != meta.id))) {
                        continue;
                    }
                    scored.push((concept.clone(), discussing));
                }
                sort::sort_by(&mut scored, |x, y| y.1.cmp(&x.1));
                let Some((_, best)) = scored.first() else { continue };
                let best = *best as f64 / peers.len() as f64;
                single_source_total += scored.len() as i64;
                per_entry.push(SingleSources { meta: meta.clone(), cluster, concepts: scored.into_iter().map(|(concept, _)| concept).collect(), best });
                pause().await;
            }
            sort::sort_by(&mut per_entry, |x, y| {
                note_tier(&x.meta)
                    .cmp(&note_tier(&y.meta))
                    .then_with(|| highest(x.best, y.best))
                    .then_with(|| cluster_size(y.cluster).cmp(&cluster_size(x.cluster)))
                    .then_with(|| newest_first(&x.meta, &y.meta))
            });
        }
        let mut single_source: Vec<KnowledgeSingleSource> = Vec::new();
        let mut turn = 0;
        while single_source.len() < limit && per_entry.iter().any(|item| item.concepts.len() > turn) {
            for item in &per_entry {
                let Some(concept) = item.concepts.get(turn) else { continue };
                single_source.push(KnowledgeSingleSource {
                    concept: concept.clone(),
                    entry: summary_of(&item.meta.id),
                    cluster: Some(cluster_ref(item.cluster)),
                });
                if single_source.len() >= limit {
                    break;
                }
            }
            turn += 1;
        }
        pause().await;

        let gaps = gaps_ready.await;
        let totals = KnowledgeInsightsTotals {
            contradictions: shown.len() as i64,
            bridges: bridges.len() as i64,
            single_source: single_source_total,
            gaps: gaps.len() as i64,
        };
        let summaries = |ids: &[String]| ids.iter().map(|id| summary_of(id)).collect::<Vec<_>>();
        let contradiction = |item: RankedContradiction| {
            let joined = !item.joins_a.is_empty() || !item.joins_b.is_empty();
            let also = item.joins_a.iter().chain(&item.joins_b).collect::<IndexSet<_>>().into_iter().map(|id| summary_of(id));
            KnowledgeContradiction {
                a: summary_of(&item.found.a),
                b: summary_of(&item.found.b),
                similarity: item.similarity.map(round),
                source: item.found.source,
                also: joined.then(|| also.collect()),
                also_joins: joined.then(|| KnowledgeContradictionJoins { a: summaries(&item.joins_a), b: summaries(&item.joins_b) }),
                pairs: item.found.pairs,
                note: item.found.note,
            }
        };
        let bridge = |mut bridge: Bridge| {
            bridge.concepts.truncate(BRIDGE_CONCEPTS_MAX);
            KnowledgeBridge {
                entry: summary_of(&bridge.meta.id),
                clusters: std::iter::once(bridge.own).chain(bridge.reached).map(cluster_ref).collect(),
                concepts: bridge.concepts,
            }
        };
        let seen = |pair: &&KnowledgeLinkGapPair| meta_of.contains_key(pair.a.as_str()) && meta_of.contains_key(pair.b.as_str());
        let pairs: Vec<KnowledgeLinkGapPair> = gaps.iter().filter(seen).take(limit).cloned().collect();
        let gap = |pair: &KnowledgeLinkGapPair| KnowledgeLinkGap {
            a: summary_of(&pair.a),
            b: summary_of(&pair.b),
            similarity: round(pair.similarity),
            queued: false,
        };
        let response = KnowledgeInsightsResponse {
            contradictions: shown.into_iter().take(limit).map(contradiction).collect(),
            bridges: bridges.into_iter().take(limit).map(bridge).collect(),
            single_source,
            gaps: pairs.iter().map(gap).collect(),
            totals,
        };
        Computed { response, pairs }
    }
}

/// How central a concept is to an entry: the share of the entry's concepts that are it or one of its neighbours (0..1). A concept tied into most of
/// what an entry says is what it is about; one tied to nothing else in a 150-concept guide is a side remark.
pub fn concept_centrality(concept_id: &str, entry_concepts: &IndexSet<String>, neighbours: &dyn Fn(&str) -> Rc<[String]>) -> f64 {
    if entry_concepts.is_empty() {
        return 0.0;
    }
    let near = neighbours(concept_id);
    let near = near.iter().collect::<HashSet<_>>().into_iter().filter(|id| entry_concepts.contains(*id)).count();
    (near + usize::from(entry_concepts.contains(concept_id))) as f64 / entry_concepts.len() as f64
}

/// Whether a concept ties two entries on its own: a strong claim, advice (a tactic or guideline) or a result that states a figure ("Views on a new IG
/// account" states none). A rule (one App Store rule cited by a teardown and a checklist), a metric, a thing or a screen ("Screen 6") is common
/// ground, not a topic: it ties a bridge's cluster only beside another concept. 126 real entries: "83% beats 80%" tied to the App Store cluster by
/// "Screen 6" and "Penelope's pregnancy app", the $100k/day teardown by one review-gating Rule.
fn bridge_strong(concept: &KnowledgeConceptRef) -> bool {
    match concept.r#type.to_lowercase().as_str() {
        "tactic" | "guideline" => true,
        "result" => re!(r"\d").test(&concept.name),
        _ => false,
    }
}

/// Words that give a metric a direction ("Paywall conversion up 20%", "Churn lower on annual plans").
const DIRECTION_WORDS: &str = "up down more less fewer higher lower increase increases increased decrease decreases decreased rise rises rose fall falls fell drop drops \
     dropped grow grows grew raise raises raised cut cuts lift lifts double doubles doubled triple tripled beat beats better worse best worst \
     improve improves improved outperform outperforms above below over under vs versus";

/// Whether a concept (its name and type) is a metric that states no claim: no number and no direction, only what is measured ("Payment conversion rate").
pub fn states_no_claim(name: &str, r#type: &str) -> bool {
    if r#type.to_lowercase() != "metric" || re!(r"\d|%").test(name) {
        return false;
    }
    !re!(r"[^\p{L}\p{N}]+", "u").split(&name.to_lowercase()).into_iter().any(|word| DIRECTION_WORDS.split(' ').any(|direction| direction == word))
}

/// A contradiction's sides, strongest first: 0 for two saved sources ([`note_tier`] 0) by different authors, 1 for one note (or one author's two
/// posts), 2 for two notes.
fn sides_tier(a: &KnowledgeEntryMeta, b: &KnowledgeEntryMeta) -> i64 {
    let notes = note_tier(a) + note_tier(b);
    if notes > 0 {
        return notes;
    }
    let who = |meta: &KnowledgeEntryMeta| {
        let name = meta.handle.as_deref().or(meta.author.as_deref())?;
        Some(re!("^@+").replace(str16::trim(name), "").to_lowercase()).filter(|name| !name.is_empty())
    };
    let who_a = who(a);
    i64::from(who_a.is_some() && who_a == who(b))
}

/// The unit a figure is compared in: time (in hours), and counts of one kind of thing.
fn unit_of(word: &str) -> Option<(&'static str, f64)> {
    let word = word.to_lowercase();
    Some(match word.strip_suffix('s').unwrap_or(&word) {
        "h" | "hr" | "hour" => ("time", 1.0),
        "d" | "day" => ("time", 24.0),
        "week" => ("time", 168.0),
        "month" => ("time", 720.0),
        "min" | "minute" => ("minute", 1.0),
        "account" => ("account", 1.0),
        "video" | "post" => ("post", 1.0),
        "device" | "phone" | "iphone" => ("device", 1.0),
        _ => return None,
    })
}

rt::string_enum! {
    /// What [`note_strength`] answers.
    pub enum NoteStrength {
        /// Two figures of one unit are apart ("48 hours" and "3 days"; "2-3 accounts" and "5 accounts"), or a side's claim is opposing in words ("use
        /// only Gmail", "not to use NordVPN").
        Concrete = "concrete",
        /// Anything else, no note included.
        Plain = "plain",
        /// No two of its figures of one unit are apart, and two meet or overlap ("5-7 days" and "3-5 days") or it says an amount without a figure ("a
        /// few days").
        Vague = "vague",
    }
}

/// How clearly a contradiction's note opposes two claims.
pub fn note_strength(note: Option<&str>) -> NoteStrength {
    let Some(note) = json::non_empty(note) else { return NoteStrength::Plain };
    // A number or a range of two ("3-5", "1–2", "5 to 7") before a unit, up to one word apart ("2-3 TikTok accounts", "48h", "3-day").
    let figure = re!(
        r"(?<![\p{L}\p{N}.])(\d+(?:\.\d+)?)(?:\s*(?:-|–|—|to)\s*(\d+(?:\.\d+)?))?(?:\s*-\s*|\s*)(?:(?!(?:per|a|an|each|every|in|of|on|or|and)\b)([\p{L}]+)\s+)?(hours?|hrs?|h|days?|d|weeks?|months?|minutes?|mins?|accounts?|videos?|posts?|devices?|iphones?|phones?)\b",
        "giu"
    );
    let mut by_unit: IndexMap<&str, Vec<(f64, f64)>> = IndexMap::new();
    for found in figure.match_all(note) {
        let Some((unit, scale)) = unit_of(found.str(4)) else { continue };
        let low = num::number(found.str(1)) * scale;
        let high = found.get(2).map_or(low, |high| num::number(high) * scale);
        let list = by_unit.entry(unit).or_default();
        if !list.contains(&(low, high)) {
            list.push((low.min(high), low.max(high)));
        }
    }
    let mut apart = false;
    let mut meet = false;
    for list in by_unit.values() {
        for (i, (a, b)) in list.iter().enumerate() {
            for (c, d) in &list[i + 1..] {
                if b < c || d < a {
                    apart = true;
                } else {
                    meet = true;
                }
            }
        }
    }
    // An amount said without a figure ("a few days", "several accounts", "some time").
    let vague = re!(
        r"\b(a few|several|a couple(?: of)?|some)\s+(?:[\p{L}-]+\s+)?(hours?|days?|weeks?|months?|minutes?|time|times|videos?|posts?|accounts?|devices?)\b",
        "iu"
    );
    if !apart && (meet || vague.test(note)) {
        return NoteStrength::Vague;
    }
    // A side's opposing claim in words: "only X", "never", "avoid", "not to use", "advises against".
    let opposing = re!(
        r"\b(only|never|avoid|advises? against|not to (?:use|run|buy|post|create|install|connect)|(?:don['’]t|do not|does not|should not|shouldn['’]t) (?:use|run|buy|post|create|install|connect))\b",
        "i"
    );
    if apart || opposing.test(note) { NoteStrength::Concrete } else { NoteStrength::Plain }
}

/// Where a single-source claim ranks by what it came from: 0 for a source someone saved (a post, a thread, an article, a video: a practitioner's
/// claim, the one worth checking), 1 for a note (a research or reference note: already a check, or a restated policy).
fn note_tier(meta: &KnowledgeEntryMeta) -> i64 {
    i64::from(re!(r"^(research[ _-]?|reference[ _-]?)?notes?$", "i").test(str16::trim(&meta.kind)))
}

/// Words every note uses to say who claims what: no part of the point.
static NOTE_FILLER: LazyLock<HashSet<String>> = LazyLock::new(|| {
    let words = "say says said claim claims recommend recommends argue argues state states report reports note research entry side both while whereas";
    tokenize(words).into_iter().collect()
});

/// A note's words as [`same_point`] compares them: tokens of 3+ characters, -ing and -ed folded, filler and `names` left out.
fn point_words(note: &str, names: &HashSet<String>) -> HashSet<String> {
    let mut out = HashSet::new();
    for token in tokenize(note) {
        let length = str16::len(&token);
        if length < 3 || NOTE_FILLER.contains(&token) || names.contains(&token) {
            continue;
        }
        let root = match token.strip_suffix("ing").filter(|_| length > 5) {
            Some(root) => root,
            None => token.strip_suffix("ed").filter(|_| length > 4).unwrap_or(&token),
        };
        out.insert(root.to_owned());
    }
    out
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SamePointOptions {
    /// A pair check found their other two entries consistent.
    pub agreed: bool,
}

/// Whether two contradictions (their `a`, `b`, `pairs` and `note`) make the same point against the same entry: they share exactly one side, and either
/// share a concept pair (the same two concepts, either way round) or their notes say much the same ([`SAME_POINT_NOTE_OVERLAP`], the four entries'
/// authors' and handles' words aside; or, when `agreed`, `x`'s note holds [`SAME_POINT_AGREED_OVERLAP`] of `y`'s words).
pub fn same_point(
    x: &KnowledgeContradictionFound,
    y: &KnowledgeContradictionFound,
    meta_of: &dyn Fn(&str) -> Option<Rc<KnowledgeEntryMeta>>,
    options: SamePointOptions,
) -> bool {
    if [&x.a, &x.b].into_iter().filter(|id| **id == y.a || **id == y.b).count() != 1 {
        return false;
    }
    let same_concepts = |x: &KnowledgeConceptPair, y: &KnowledgeConceptPair| {
        (x.from.id == y.from.id && x.to.id == y.to.id) || (x.from.id == y.to.id && x.to.id == y.from.id)
    };
    if y.pairs.iter().any(|theirs| x.pairs.iter().any(|ours| same_concepts(ours, theirs))) {
        return true;
    }
    let (Some(note_x), Some(note_y)) = (&x.note, &y.note) else { return false };
    let mut names = HashSet::new();
    for id in [&x.a, &x.b, &y.a, &y.b] {
        let meta = meta_of(id);
        let of = |name: fn(&KnowledgeEntryMeta) -> &Option<String>| meta.as_deref().and_then(|meta| name(meta).as_deref()).unwrap_or_default();
        names.extend(tokenize(&format!("{} {}", of(|meta| &meta.author), of(|meta| &meta.handle))));
    }
    let (words_x, words_y) = (point_words(note_x, &names), point_words(note_y, &names));
    if words_x.is_empty() || words_y.is_empty() {
        return false;
    }
    let shared = words_x.intersection(&words_y).count() as f64;
    if shared >= SAME_POINT_NOTE_OVERLAP * words_x.len().min(words_y.len()) as f64 {
        return true;
    }
    // Agreeing: `y`'s note is mostly in `x`'s (never `y`'s second point lost in `x`'s one).
    options.agreed && shared >= SAME_POINT_AGREED_OVERLAP * words_y.len() as f64
}

#[cfg(test)]
#[path = "insights_test.rs"]
mod insights_test;
