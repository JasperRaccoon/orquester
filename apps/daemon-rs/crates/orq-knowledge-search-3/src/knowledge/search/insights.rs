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
use indexmap::IndexSet;
use orq_api_5::api_pkg::{KnowledgeConceptRef, KnowledgeEntryMeta, KnowledgeEntrySummary, KnowledgeInsightsResponse};
use orq_knowledge_linking_1::knowledge::ports::{KnowledgePairChecksPort, KnowledgeVectorIndex};
use orq_knowledge_search_1::knowledge::search::contradictions::KnowledgeContradictionFound;
use orq_knowledge_search_1::knowledge::search::graph::KnowledgeGraph;
use orq_knowledge_search_1::knowledge::search::visibility::KnowledgeScope;
use orq_knowledge_search_2::knowledge::search::similarity::{KnowledgeSimilarity, KnowledgeSimilarityStore};
use std::rc::{Rc, Weak};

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

/// Contradictions, bridges, single-source claims and link gaps (see the module header).
pub struct KnowledgeInsights {
    options: KnowledgeInsightsOptions,
    /// Shared computations outlive the call that starts them.
    this: Weak<Self>,
}
impl KnowledgeInsights {
    pub fn new(options: KnowledgeInsightsOptions) -> Rc<Self> {
        Rc::new_cyclic(|this| Self { options, this: this.clone() })
    }
    /// Contradictions, bridges, single-source concepts and link gaps over what `scope` lets through. Dropping the future does not stop a computation
    /// others share.
    pub async fn list(&self, query: KnowledgeInsightsListOptions, scope: &KnowledgeScope) -> KnowledgeInsightsResponse {
        todo!()
    }
}

/// How central a concept is to an entry: the share of the entry's concepts that are it or one of its neighbours (0..1). A concept tied into most of
/// what an entry says is what it is about; one tied to nothing else in a 150-concept guide is a side remark.
pub fn concept_centrality(concept_id: &str, entry_concepts: &IndexSet<String>, neighbours: &dyn Fn(&str) -> Rc<[String]>) -> f64 {
    todo!()
}

/// Whether a concept (its name and type) is a metric that states no claim: no number and no direction, only what is measured ("Payment conversion rate").
pub fn states_no_claim(name: &str, r#type: &str) -> bool {
    todo!()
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
    todo!()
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
    todo!()
}
