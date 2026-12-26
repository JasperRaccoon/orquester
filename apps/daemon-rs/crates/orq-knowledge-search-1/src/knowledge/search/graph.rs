//! Port of apps/daemon/src/knowledge/search/graph.ts
use super::concept_families::KnowledgeConceptFamilyLookup;
use super::contradictions::ContradictionGraph;
use super::same_question::{SameQuestion, SameQuestionConcept};
use super::visibility::KnowledgeScope;
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    KnowledgeConcept, KnowledgeConceptNeighbor, KnowledgeConceptRef, KnowledgeEdge, KnowledgeEntryMeta, KnowledgeGraphResponse, KnowledgeGraphTotals,
    KnowledgeSimilarConcept,
};
use orq_config_3::config_pkg::KnowledgeConceptMergeRecord;
use orq_knowledge_linking_1::knowledge::ports::KnowledgeGraphPort;
use orq_knowledge_linking_1::knowledge::store::errors::KnowledgeLogger;
use rt::Result;
use rt::events::Subscription;
use serde::{Deserialize, Serialize};
use std::ops::Deref;
use std::rc::{Rc, Weak};

/// A concept as held in memory: the contract's fields (it derefs to them) plus the entries it came from.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GraphConcept {
    pub concept: KnowledgeConcept,
    /// Entry ids from the node's `source_files` (only files named `<entryId>.md`).
    pub entry_ids: Vec<String>,
    /// Set on a concept other concepts were merged into (phase 2 spec, "Concept merges"). A scoped caller is shown only what the sources a visible
    /// entry backs say (their names, descriptions, attributes, aliases, confidence): the fields above are the unions, read by unscoped callers
    /// only.
    pub merge: Option<GraphConceptMerge>,
}
impl GraphConcept {
    pub fn id(&self) -> &str {
        &self.concept.concept_ref.id
    }
    pub fn name(&self) -> &str {
        &self.concept.concept_ref.name
    }
    /// Its `type`.
    pub fn concept_type(&self) -> &str {
        &self.concept.concept_ref.r#type
    }
}
impl Deref for GraphConcept {
    type Target = KnowledgeConcept;
    fn deref(&self) -> &KnowledgeConcept {
        &self.concept
    }
}

/// [`GraphConcept::merge`]: every concept of the merge as myKG wrote it, the kept one first, each with the entries it came from.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GraphConceptMerge {
    pub id: String,
    pub sources: Vec<Rc<GraphConceptSource>>,
}

/// One concept of a merge as myKG wrote it: what it brought (it derefs to it), and the entries behind it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GraphConceptSource {
    pub concept: KnowledgeConcept,
    pub entry_ids: Vec<String>,
}
impl GraphConceptSource {
    pub fn id(&self) -> &str {
        &self.concept.concept_ref.id
    }
    pub fn name(&self) -> &str {
        &self.concept.concept_ref.name
    }
}
impl Deref for GraphConceptSource {
    type Target = KnowledgeConcept;
    fn deref(&self) -> &KnowledgeConcept {
        &self.concept
    }
}

/// One of myKG's edges a merged-graph edge stands for (a merge folds repeated edges into one).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GraphEdgeSource {
    pub id: String,
    pub confidence: f64,
    pub entry_ids: Option<Vec<String>>,
    pub context: Option<String>,
}

/// An edge as held in memory (it derefs to the contract's fields).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GraphEdge {
    pub edge: KnowledgeEdge,
    /// Entry ids from the edge's `source_files`, or `None` when the edge carries no provenance at all (then it is visible iff both ends are). An
    /// edge whose files map to no entry has an empty list and is never visible.
    pub entry_ids: Option<Vec<String>>,
    /// myKG's `context` attribute of a `contradicts` edge (what the two disagree on); `None` otherwise.
    pub context: Option<String>,
    /// Set when a merge folded repeated edges into this one: each with its own provenance, so a scoped caller gets the id, confidence and context
    /// of the ones it can see only (the fields above are the first one's id and the unions).
    pub sources: Option<Vec<GraphEdgeSource>>,
}
impl Deref for GraphEdge {
    type Target = KnowledgeEdge;
    fn deref(&self) -> &KnowledgeEdge {
        &self.edge
    }
}

/// A merge the overlay applies (`concept-merges.json`, phase 2 spec "Concept merges"): `merged` concepts of `type` folded into `into`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ConceptMergeOverlay {
    pub id: String,
    pub r#type: String,
    pub into: String,
    pub merged: Vec<String>,
    pub similarity: f64,
    pub created_at: String,
}
impl From<&KnowledgeConceptMergeRecord> for ConceptMergeOverlay {
    fn from(record: &KnowledgeConceptMergeRecord) -> Self {
        Self {
            id: record.id.clone(),
            r#type: record.r#type.clone(),
            into: record.into.clone(),
            merged: record.merged.clone(),
            similarity: record.similarity,
            created_at: record.created_at.clone(),
        }
    }
}

/// A merge in effect on the current graph: only its concepts that exist (at least one folded one).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EffectiveConceptMerge {
    pub id: String,
    pub r#type: String,
    pub into: KnowledgeConceptRef,
    pub merged: Vec<KnowledgeConceptRef>,
    pub similarity: f64,
    pub created_at: String,
}

/// A concept (by the graph's id) and how close it is.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SimilarConceptHit {
    pub id: String,
    pub similarity: f64,
}

/// Similar concepts of a concept (by meaning), best first; ids of concepts in the current graph.
pub type SimilarConceptsProvider = Rc<dyn Fn(&str) -> Vec<SimilarConceptHit>>;
/// Where [`KnowledgeGraph::backing_concepts`] reads from.
pub type BackingConceptsProvider = Rc<dyn Fn(&str) -> Rc<[String]>>;
/// Two concepts' cosine from a calibrated model's concept vectors; `None` when either has none.
pub type ConceptSimilarityProvider = Rc<dyn Fn(&str, &str) -> Option<f64>>;

/// Whether a name is a machine slug with the shape of a myKG id of this type ("person-personematotaro": the name of a Person myKG gave none,
/// folded in by a merge): never shown as an alias.
pub fn is_machine_slug(name: &str, r#type: &str) -> bool {
    todo!()
}

/// What names a Person ([`person_author_keys`]): its names and handles as compared.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PersonAuthorKeys {
    pub names: IndexSet<String>,
    pub handles: IndexSet<String>,
}

/// A Person's names and handles (every source of a merge): its `handle` attribute, a handle-shaped name or alias, and its names and aliases;
/// machine slugs ("person-personematotaro") are no names.
pub fn person_author_keys(person: &GraphConcept) -> PersonAuthorKeys {
    todo!()
}

/// Whether a Person wrote an entry: its handle is one of the Person's handles, or its author one of the Person's names or handles unless the
/// entry's handle is another one (a different account under the same display name is someone else).
pub fn authored_by_person(meta: &KnowledgeEntryMeta, keys: &PersonAuthorKeys) -> bool {
    todo!()
}

/// Whether two concepts' names are related: a shared topic word (names and aliases), or one name containing the other.
pub fn names_related(a: &KnowledgeConcept, b: &KnowledgeConcept) -> bool {
    todo!()
}

/// Options of [`KnowledgeGraph::new`].
#[derive(Clone)]
pub struct KnowledgeGraphOptions {
    /// Entry metadata (collections) for visibility: the store's `get_meta`.
    pub entries: Rc<dyn Fn(&str) -> Option<Rc<KnowledgeEntryMeta>>>,
    /// `console` when `None`.
    pub logger: Option<Rc<dyn KnowledgeLogger>>,
}

/// What [`KnowledgeGraph::concept`] answers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct KnowledgeConceptView {
    pub concept: KnowledgeConcept,
    pub collections: Vec<String>,
    /// Visible entries behind it, in the graph's order.
    pub entry_ids: Vec<String>,
    pub neighbors: Vec<KnowledgeConceptNeighbor>,
    /// Concepts merged into it that a visible entry backs.
    pub merged_from: Vec<KnowledgeConceptRef>,
    /// Visible concepts close in meaning (not merged with it), best first, up to 5; with a short name on either side, only related names (a shared
    /// topic word) or a very high similarity; with longer names, related ones or a high similarity.
    pub similar_concepts: Vec<KnowledgeSimilarConcept>,
}

/// Options of [`KnowledgeGraph::graph`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KnowledgeGraphWalkOptions {
    /// A concept or entry id.
    pub focus: Option<String>,
    /// Hops around `focus`: 1..3, 2 by default.
    pub depth: Option<i64>,
    /// 1..`KNOWLEDGE_GRAPH_MAX_NODES` (the default).
    pub limit: Option<i64>,
}

/// What [`KnowledgeGraph::concept_ref`] answers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct KnowledgeConceptRefDetail {
    pub concept_ref: KnowledgeConceptRef,
    pub description: Option<String>,
}

/// One entry of [`KnowledgeGraph::related_entries`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RelatedEntry {
    pub id: String,
    /// Concepts in common.
    pub shared: usize,
}

/// One concept of [`KnowledgeGraph::search_concepts`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ConceptSearchHit {
    /// The graph's own id.
    pub id: String,
    pub score: f64,
    /// The share of the query's distinct terms its name or aliases (as the scope sees them) hold.
    pub named: f64,
}

/// myKG's graph in memory (spec "Querying"), with every query scoped while it walks: hidden entries never make a concept, an edge or a path
/// visible. `load` swaps in a new snapshot atomically; a query holds the snapshot it started with.
///
/// The concept-merge overlay (phase 2 spec, "Concept merges") is applied to every load, and [`Self::set_concept_merges`] re-applies a changed one
/// over the graph last loaded.
///
/// Snapshots are immutable and shared (`Rc`): every list answered as an `Rc` is the snapshot's own.
pub struct KnowledgeGraph {
    entries: Rc<dyn Fn(&str) -> Option<Rc<KnowledgeEntryMeta>>>,
    logger: Rc<dyn KnowledgeLogger>,
    this: Weak<Self>,
}
impl KnowledgeGraph {
    pub fn new(options: KnowledgeGraphOptions) -> Rc<Self> {
        todo!()
    }
    /// Reads `nodes.jsonl` / `edges.jsonl` from `output_dir` (or its `output/`). Fails when there is no nodes file.
    pub async fn load(&self, output_dir: &str) -> Result<KnowledgeGraphTotals> {
        todo!()
    }
    /// Replace the merge overlay and re-apply it over the graph last loaded now (the revision moves). Applied in order: a concept already claimed
    /// by an earlier merge is left out of a later one.
    pub fn set_concept_merges(&self, merges: Vec<ConceptMergeOverlay>) {
        todo!()
    }
    /// The merges in effect on the current graph.
    pub fn concept_merges(&self) -> Rc<[EffectiveConceptMerge]> {
        todo!()
    }
    /// myKG's concepts as last loaded, before the merge overlay (what concept vectors and merges are computed over).
    pub fn base_concepts(&self) -> Rc<[Rc<GraphConcept>]> {
        todo!()
    }
    /// The concepts of the current graph, after the merge overlay (a merged concept under its kept id, with every source's entries and names);
    /// unscoped. What concept summaries are written for.
    pub fn current_concepts(&self) -> Rc<[Rc<GraphConcept>]> {
        todo!()
    }
    /// myKG's edges as last loaded, before the merge overlay (the concept checks' neighbour anchors).
    pub fn base_edges(&self) -> Rc<[Rc<GraphEdge>]> {
        todo!()
    }
    /// Moves with every load swapped in (not with the overlay).
    pub fn load_revision(&self) -> i64 {
        todo!()
    }
    /// Moves only when what the graph says may have changed: a load of files that differ from the last ones loaded, or a change of the merges in
    /// effect (a reload of the same files does not).
    pub fn content_revision(&self) -> i64 {
        todo!()
    }
    /// Called after every load swapped in a graph.
    pub fn on_load(&self, listener: Rc<dyn Fn()>) -> Subscription {
        todo!()
    }
    /// Where concept details read similar concepts from (`None`: none).
    pub fn set_similar_concepts(&self, provider: Option<SimilarConceptsProvider>) {
        todo!()
    }
    /// Where [`Self::backing_concepts`] reads from (`None`: none), and whether concept vectors are ready (what [`Self::similar_concept_ids`] needs
    /// to answer; `None`: never).
    pub fn set_backing_concepts(&self, provider: Option<BackingConceptsProvider>, ready: Option<Rc<dyn Fn() -> bool>>) {
        todo!()
    }
    /// Where [`Self::concept_family`] reads concept families from (`concept_families.rs`; `None`: none). Families then answer "same question"
    /// (novelty, single source, the numbers tier); a concept in no family falls back to the vector rule. Read live, so later family changes count
    /// too.
    pub fn set_concept_families(&self, families: Option<Rc<dyn KnowledgeConceptFamilyLookup>>) {
        todo!()
    }
    /// The member concept ids (the graph's, itself included) of the family `concept_id` belongs to: concepts of its type answering the same
    /// question; unscoped. `None` when it has none, or before families are computed.
    pub fn concept_family(&self, concept_id: &str) -> Option<Rc<[String]>> {
        todo!()
    }
    /// Moves whenever the families change (a cache key next to [`Self::revision`]).
    pub fn families_revision(&self) -> i64 {
        todo!()
    }
    /// Whether concept vectors from a calibrated model are complete ([`Self::set_backing_concepts`]'s `ready`).
    pub fn concept_vectors_ready(&self) -> bool {
        todo!()
    }
    /// Same-type concepts close in meaning to `concept_id` (the similar concepts of a concept detail, without its name rules), as the graph's ids,
    /// never itself; unscoped. `None` while concept vectors are not ready (no calibrated model, or not computed yet): unknown, not "none".
    pub fn similar_concept_ids(&self, concept_id: &str) -> Option<Vec<String>> {
        todo!()
    }
    /// Where two concepts' closeness is read from (concept merges: the cosine of their vectors from a calibrated model); `None`: nowhere (the
    /// fallback "same question" rule then finds none).
    pub fn set_concept_similarity(&self, provider: Option<ConceptSimilarityProvider>) {
        todo!()
    }
    /// The rule [`Self::same_question`] answers with (concept families: `same_question_with_families` over [`Self::same_question_fallback`]);
    /// `None`: the fallback alone.
    pub fn set_same_question(&self, rule: Option<SameQuestion>) {
        todo!()
    }
    /// Whether two concepts answer the same question (`same_question.rs`): an entry's novelty and insights' single-source claims count such a
    /// concept on another entry as backing, pair checks' numbers tier pairs their different figures. By the injected rule, else
    /// [`Self::same_question_fallback`].
    pub fn same_question(&self, a: &SameQuestionConcept, b: &SameQuestionConcept) -> bool {
        todo!()
    }
    /// Whether [`Self::same_question`] can find two different concepts answering one question: a rule is injected, or concept merges give the
    /// fallback its vectors. Callers skip asking otherwise.
    pub fn answers_same_questions(&self) -> bool {
        todo!()
    }
    /// The fallback rule (`same_question_by_vectors`): concept vectors close, a telling name word in common; none without vectors.
    pub fn same_question_fallback(&self, a: &SameQuestionConcept, b: &SameQuestionConcept) -> bool {
        todo!()
    }
    /// The words of many of the loaded concept names (`common_name_words`: "tiktok", "account"), remembered per load.
    pub fn common_concept_words(&self) -> Rc<IndexSet<String>> {
        todo!()
    }
    /// What the backing provider answers may have changed (its vectors were computed).
    pub fn backing_moved(&self) {
        todo!()
    }
    /// Moves with every change [`Self::backing_moved`] announces, and with the families, which change what backs a concept (a cache key next to
    /// [`Self::revision`]).
    pub fn backing_revision(&self) -> i64 {
        todo!()
    }
    /// Concepts that say what `concept_id` says in other words (concept merges' `backing`: same type, close in meaning and in wording), as the
    /// graph's ids, never itself; unscoped (callers ask which entries they can see link one). None without a provider.
    pub fn backing_concepts(&self, concept_id: &str) -> Vec<String> {
        todo!()
    }
    /// The concept a folded concept was merged into, or the id itself.
    pub fn canonical_concept_id(&self, id: &str) -> String {
        todo!()
    }
    pub fn counts(&self) -> KnowledgeGraphTotals {
        todo!()
    }
    /// Concept types → how many concepts each has.
    pub fn concept_types(&self) -> IndexMap<String, i64> {
        todo!()
    }
    /// Moves whenever a load or [`Self::set_concept_merges`] swaps in a snapshot (even one of the same size).
    pub fn revision(&self) -> i64 {
        todo!()
    }
    pub fn has_concept(&self, id: &str) -> bool {
        todo!()
    }
    /// The visible graph, or the neighbourhood of `focus` (`None` when it is not visible) out to `depth` hops; truncated to the `limit` most
    /// connected nodes.
    pub fn graph(&self, scope: &KnowledgeScope, options: KnowledgeGraphWalkOptions) -> Option<KnowledgeGraphResponse> {
        todo!()
    }
    /// A visible concept with its visible collections, entries and neighbours, the concepts merged into it and similar ones; `None` when hidden or
    /// unknown. The id of a concept merged into another answers that one (links to it keep working) while that folded concept is visible. A merged
    /// concept says only what its visible sources say. A Person's links that only surveys make are not among the neighbours, on either end.
    pub fn concept(&self, requested: &str, scope: &KnowledgeScope) -> Option<KnowledgeConceptView> {
        todo!()
    }
    /// The merges in effect whose concept the scope can see, as it sees them: `into` is the merged concept under the name it goes by here, `merged`
    /// its other visible sources (a merge with none of those is left out). Hidden concepts are never named.
    pub fn visible_concept_merges(&self, scope: &KnowledgeScope) -> Vec<EffectiveConceptMerge> {
        todo!()
    }
    /// A visible concept's ref (and description) as the scope sees it; a folded concept's id answers its merge. `None` when not visible.
    pub fn concept_ref(&self, id: &str, scope: &KnowledgeScope) -> Option<KnowledgeConceptRefDetail> {
        todo!()
    }
    /// A concept's type (unscoped: the same for every source of a merge); `None` when unknown.
    pub fn concept_type(&self, id: &str) -> Option<String> {
        todo!()
    }
    /// For a Person (any id of it), whether it wrote an entry: the entry's handle or author is one of its handles, names or aliases
    /// ([`authored_by_person`]); `None` for any other concept.
    pub fn person_authorship(&self, id: &str) -> Option<Rc<dyn Fn(&KnowledgeEntryMeta) -> bool>> {
        todo!()
    }
    /// The concepts linked to an entry as the scope sees them (all visible whenever the entry is: each has it as a source; a merged one under the
    /// name it goes by there).
    pub fn concepts_of_entry(&self, entry_id: &str, scope: &KnowledgeScope) -> Vec<KnowledgeConceptRef> {
        todo!()
    }
    /// The graph's own ids of the concepts linked to an entry (for walking the graph; never shown as such).
    pub fn concept_ids_of_entry(&self, entry_id: &str) -> Rc<[String]> {
        todo!()
    }
    /// How many concepts the entry links to (what `link_count` shows for a visible entry).
    pub fn link_count(&self, entry_id: &str) -> usize {
        todo!()
    }
    /// Other visible entries sharing concepts with `entry_id`, most shared first.
    pub fn related_entries(&self, entry_id: &str, scope: &KnowledgeScope, limit: usize) -> Vec<RelatedEntry> {
        todo!()
    }
    /// BM25 over visible concepts' names, aliases, attribute values and descriptions; a merged concept matches on what its visible sources say
    /// only.
    pub fn search_concepts(&self, terms: &[String], scope: &KnowledgeScope, limit: usize) -> Vec<ConceptSearchHit> {
        todo!()
    }
    /// For one scope: a visible concept's visible neighbours by any relation (the graph's own ids), none when it is not visible; a folded concept's
    /// id answers its merge. Memoized per lookup, which keeps the snapshot of the moment.
    pub fn neighbour_lookup(&self, scope: &KnowledgeScope) -> Rc<dyn Fn(&str) -> Rc<[String]>> {
        todo!()
    }
    /// Visible entries behind a concept (the one-hop expansion); a folded concept's id answers its merge.
    pub fn visible_entries_of(&self, concept_id: &str, scope: &KnowledgeScope) -> Vec<String> {
        todo!()
    }
    /// Visible edges of one relation type, compared without case (`contradicts` for the phase 2 spec's "Contradictions"), with whatever attributes
    /// the snapshot keeps; `around`: only those touching one of these concepts. Each as the scope sees it (a folded edge's id, confidence and
    /// context are its visible sources'), with the graph's own ids as `from`/`to`.
    pub fn visible_edges_of_type(&self, r#type: &str, scope: &KnowledgeScope, around: Option<&IndexSet<String>>) -> Vec<GraphEdge> {
        todo!()
    }
}
#[async_trait(?Send)]
impl KnowledgeGraphPort for KnowledgeGraph {
    async fn load(&self, output_dir: &str) -> Result<KnowledgeGraphTotals> {
        KnowledgeGraph::load(self, output_dir).await
    }
    fn counts(&self) -> KnowledgeGraphTotals {
        KnowledgeGraph::counts(self)
    }
    fn concept_types(&self) -> IndexMap<String, i64> {
        KnowledgeGraph::concept_types(self)
    }
}
impl ContradictionGraph for KnowledgeGraph {
    fn visible_edges_of_type(&self, r#type: &str, scope: &KnowledgeScope, around: Option<&IndexSet<String>>) -> Vec<GraphEdge> {
        KnowledgeGraph::visible_edges_of_type(self, r#type, scope, around)
    }
    fn visible_entries_of(&self, concept_id: &str, scope: &KnowledgeScope) -> Vec<String> {
        KnowledgeGraph::visible_entries_of(self, concept_id, scope)
    }
    fn concept_ref(&self, id: &str, scope: &KnowledgeScope) -> Option<KnowledgeConceptRefDetail> {
        KnowledgeGraph::concept_ref(self, id, scope)
    }
    fn concept_ids_of_entry(&self, entry_id: &str) -> Rc<[String]> {
        KnowledgeGraph::concept_ids_of_entry(self, entry_id)
    }
}
