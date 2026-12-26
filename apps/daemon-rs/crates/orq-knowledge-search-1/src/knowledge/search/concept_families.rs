//! Port of apps/daemon/src/knowledge/search/concept-families.ts
//!
//! Concept families (quality round 5, `KnowledgeConceptDetail::family`). myKG splits one question across many concepts of one type, each one guide's
//! answer: "Warm up the account for 48 hours before posting" (jason), "Warm up each account for 3 days" (yanme), "3-5 days of warming up" (Evgeniy). They
//! are not duplicates (merges keep them apart: their numbers differ) and each concept's summary sees only its own entries, so the spread across guides was
//! never put together. A family groups them: concepts of one claim type ([`FAMILY_TYPES`]) that answer the same question.
//!
//! - The rule ([`families_of`], deterministic): two concepts of one type are linked when their vectors are close ([`ConceptFamilyParams::near`], below the
//!   merge and similar-concept bars) AND their names share a topic word ([`family_words`]: no glue or generic words, no numbers). A word on many names
//!   ([`family_vocabulary`]: "account", "tiktok", "device") links only with a second one, when the names say little else (the shorter nothing more, or each
//!   one word the other lacks), at [`ConceptFamilyParams::common_near`]; a word on very many ("app", "guideline") never. A link is worth its cosine, less
//!   when what the names share is not specific ([`ConceptFamilyParams::specific`]). Concepts are then grouped by average linkage over the links (a missing
//!   link counts 0): two groups join, best first, while the mean over every pair across them is at least [`ConceptFamilyParams::link`], up to
//!   [`ConceptFamilyParams::max_size`] concepts, so one shared word cannot chain two questions together. A family has at least 2 concepts and 2 different
//!   entries; a concept left out (alone, or in a group of one guide's steps) joins the family it links best to on average, at `link`.
//! - Over the current graph (after the merge overlay); a merged concept's vector is the closest of its sources', its words those of every source's name.
//! - [`KnowledgeConceptFamilies`]: computed in the background after every complete vector computation and merge change;
//!   [`KnowledgeConceptFamilyLookup::family_of`] answers the member ids.
use super::concept_vectors::{ConceptPause, ConceptVectorMap, ConceptVectorSet};
use super::graph::GraphConcept;
use indexmap::{IndexMap, IndexSet};
use orq_knowledge_linking_1::knowledge::install::pins::EMBEDDING_MODEL_ID;
use orq_knowledge_linking_1::knowledge::store::errors::KnowledgeLogger;
use rt::events::Subscription;
use std::rc::{Rc, Weak};

/// Types grouped into families: claims and the things claims are about (concept summaries' `CLAIM_TYPES`).
pub const FAMILY_TYPES: &[&str] = &["Tactic", "Tool", "Metric", "Result", "Guideline"];

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ConceptFamilyParams {
    /// Cosine at or above which two concepts sharing a topic word are linked.
    pub near: f64,
    /// Cosine at or above which two concepts sharing only common words are linked.
    pub common_near: f64,
    /// Average linkage: two groups join while the mean link over every pair across them is at least this.
    pub link: f64,
    /// Concepts in one family at most.
    pub max_size: usize,
    /// The specificity ([`FamilyVocabulary::weight`], summed over the shared words) at which a link is worth its whole cosine; below it, that share of it.
    /// One word on 6 names ("Scamalytics") is worth 7.1, on 20 ("IP") 6.0, "device" + "account" 9.1.
    pub specific: f64,
}

/// multilingual-e5-small, calibrated on the live graph of 2026-10-28 (2,979 concepts after 256 merges; 1,841 of the family types):
///
/// - The audit's groups sit at 0.85–0.98 within ("3-5 days of warming up" ~ "Warm up each account for 3 days" 0.979, "Factory reset the iPhone" ~ "Use an
///   erased iPhone" 0.893), below `similar` (0.93) and `merge` (0.91): cosine alone cannot tell them from look-alikes ("Remove entitlements you don't
///   actively use" ~ "Use an erased iPhone" 0.931, sharing only "use"). → `near` 0.87; `common_near` 0.88 (0.90 lost "2–3 accounts per device" ~ "5 TikTok
///   accounts on each iPhone" 0.889).
/// - Common words alone at 0.90 (one sufficing) made 433 families, "Guideline 1.4" ~ "Guideline 2.2" among them; requiring two, with little else in the
///   names, removed those.
/// - Average linkage at 0.6 with a link worth its cosine let "IP" (20 names) pull "One trial per IP" into the Scamalytics checks and split them; `specific`
///   6.5 lets the two-word and rarer links merge first. `link` 0.65: 0.6 and 0.7 gave the same audit groups with 5 more or 7 fewer concepts in families.
/// - Result: 365 families over 1,147 concepts (171 of 2, 1 of 11, none larger; 0.3 s).
pub const E5_SMALL_FAMILY_PARAMS: ConceptFamilyParams = ConceptFamilyParams { near: 0.87, common_near: 0.88, link: 0.65, max_size: 12, specific: 6.5 };

/// The bars of a calibrated model; another model's vectors make no families.
pub fn family_params_for(model_id: &str) -> Option<ConceptFamilyParams> {
    (model_id == EMBEDDING_MODEL_ID).then_some(E5_SMALL_FAMILY_PARAMS)
}

/// The topic words of a name: `concept_name_tokens` without numbers, roman numerals or generic words, stemmed, synonyms folded.
pub fn family_words(name: &str) -> IndexSet<String> {
    todo!()
}

/// How often topic words occur on the graph's names: what one shared word is worth.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FamilyVocabulary {
    /// On more than [`FAMILY_COMMON_SHARE`] of the names: one alone links nothing.
    pub common: IndexSet<String>,
    /// On more than [`FAMILY_FREQUENT_SHARE`] of the names: says nothing ("app", "guideline").
    pub frequent: IndexSet<String>,
    /// How many names have each word.
    counts: IndexMap<String, i64>,
    /// How many names there are, [`FAMILY_VOCABULARY_MIN_NAMES`] at least.
    names: i64,
}
impl FamilyVocabulary {
    /// How specific a word is (inverse document frequency over the names).
    pub fn weight(&self, word: &str) -> f64 {
        todo!()
    }
}

/// A topic word on more than this share of names is common ("account", "tiktok", "device", "post" on the live graph: 1–3%).
pub const FAMILY_COMMON_SHARE: f64 = 0.01;
/// … and frequent above this share ("app" 9%, "guideline" 4.8% on the live graph).
pub const FAMILY_FREQUENT_SHARE: f64 = 0.04;

/// The [`FamilyVocabulary`] of a graph's names (every concept's, of every type).
pub fn family_vocabulary(names: impl IntoIterator<Item = impl AsRef<str>>) -> FamilyVocabulary {
    todo!()
}

/// The [`FamilyVocabulary`] of `total` names on which each topic word occurs `counts` times (fixtures mirroring a graph).
pub fn family_vocabulary_of(counts: IndexMap<String, i64>, total: i64) -> FamilyVocabulary {
    todo!()
}

/// Word shares and weights are taken over at least this many names (the calibration graph's 2,979): in a knowledge base of 100 concepts, "warm" on 7 names
/// is no more common than on 13 of 2,979, and a link's [`ConceptFamilyParams::specific`] would otherwise be out of reach.
pub const FAMILY_VOCABULARY_MIN_NAMES: i64 = 3_000;

/// A concept as families read it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FamilyConcept {
    pub id: String,
    pub r#type: String,
    pub name: String,
    /// Every name it goes by that says what it is (a merge's sources' names).
    pub names: Vec<String>,
    pub entry_ids: Vec<String>,
    /// The ids its vectors are stored under (a merge's sources; else its own id).
    pub vector_ids: Vec<String>,
}

/// A family: concepts of one type answering one question.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConceptFamily {
    /// Stable while its first member (by id) stays in it.
    pub id: String,
    pub r#type: String,
    /// Member concept ids (the graph's after the overlay), most entries first.
    pub concepts: Rc<[String]>,
    /// Every entry behind a member, sorted.
    pub entry_ids: Rc<[String]>,
}

#[derive(Clone, Default)]
pub struct ConceptFamiliesInput {
    pub concepts: Vec<FamilyConcept>,
    pub vectors: ConceptVectorMap,
    /// [`E5_SMALL_FAMILY_PARAMS`] when `None`.
    pub params: Option<ConceptFamilyParams>,
    /// [`family_vocabulary`] of every concept name; `None`: computed from `concepts`.
    pub vocabulary: Option<FamilyVocabulary>,
}

/// The family id of a member set ([`ConceptFamily::id`]).
pub fn concept_family_id(r#type: &str, members: &[String]) -> String {
    todo!()
}

/// The families of a set of concepts (see the module header), largest first; deterministic. For other modules that need the rule itself; the live families
/// are [`KnowledgeConceptFamilies`]'.
pub fn families_of(input: ConceptFamiliesInput) -> Vec<ConceptFamily> {
    todo!()
}

/// [`families_of`], a turn of the event loop (or `pause`) every few rows (the daemon's background computation).
pub async fn plan_concept_families(input: ConceptFamiliesInput, pause: Option<ConceptPause>) -> Vec<ConceptFamily> {
    todo!()
}

/// The current graph's concepts as families read them (a merge: its sources' names and vectors).
pub fn family_concepts_of(concepts: &[Rc<GraphConcept>]) -> Vec<FamilyConcept> {
    todo!()
}

/// TS `Pick<KnowledgeConceptFamiliesPort, "familyOf" | "revision">`: what the concept graph reads. An `Rc<KnowledgeConceptFamilies>` or an
/// `Rc<dyn KnowledgeConceptFamiliesPort>` coerces to an `Rc` of it.
pub trait KnowledgeConceptFamilyLookup {
    /// The member concept ids of the family `concept_id` (or the concept it was merged into) belongs to, itself included; `None` when none.
    fn family_of(&self, concept_id: &str) -> Option<Rc<[String]>>;
    /// Moves whenever the families change.
    fn revision(&self) -> i64;
}

/// What other modules read (novelty, single-source claims, contradiction candidates, search, concept details).
pub trait KnowledgeConceptFamiliesPort: KnowledgeConceptFamilyLookup {
    /// Every family now, largest first (none until concept vectors from a calibrated model are complete).
    fn families(&self) -> Rc<[Rc<ConceptFamily>]>;
    /// The family itself; `None` when none.
    fn family(&self, concept_id: &str) -> Option<Rc<ConceptFamily>>;
}

/// Options of [`KnowledgeConceptFamilies::new`].
#[derive(Clone)]
pub struct KnowledgeConceptFamiliesOptions {
    /// The graph's concepts after the merge overlay (`KnowledgeGraph::current_concepts`).
    pub concepts: Rc<dyn Fn() -> Rc<[Rc<GraphConcept>]>>,
    /// A concept's id after the overlay (`KnowledgeGraph::canonical_concept_id`).
    pub canonical: Rc<dyn Fn(&str) -> String>,
    /// Moves when the concepts may have changed (`KnowledgeGraph::revision`): a read then computes the families again.
    pub revision: Option<Rc<dyn Fn() -> i64>>,
    /// Every concept's vector (myKG's ids, before the overlay), complete; `None` until then (`ConceptVectors::current`).
    pub vectors: Rc<dyn Fn() -> Option<Rc<ConceptVectorSet>>>,
    /// The bars (tests); default [`family_params_for`] the vectors' model (none: no families).
    pub params: Option<ConceptFamilyParams>,
    pub pause: Option<ConceptPause>,
    /// `console` when `None`.
    pub logger: Option<Rc<dyn KnowledgeLogger>>,
}

/// The families of the current graph: [`Self::update`] (after a complete vector computation, a graph load or a merge change) recomputes them in the
/// background; readers get the last complete set (and, when the graph moved since, set off a new computation).
pub struct KnowledgeConceptFamilies {
    options: KnowledgeConceptFamiliesOptions,
    logger: Rc<dyn KnowledgeLogger>,
    this: Weak<Self>,
}
impl KnowledgeConceptFamilies {
    pub fn new(options: KnowledgeConceptFamiliesOptions) -> Rc<Self> {
        todo!()
    }
    /// Called after the families changed.
    pub fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription {
        todo!()
    }
    /// The concepts or their vectors may have changed: recompute in the background.
    pub fn update(&self) {
        todo!()
    }
    /// Resolves once no computation is running or queued (tests, shutdown).
    pub async fn idle(&self) {
        todo!()
    }
    pub async fn stop(&self) {
        todo!()
    }
}
impl KnowledgeConceptFamilyLookup for KnowledgeConceptFamilies {
    fn family_of(&self, concept_id: &str) -> Option<Rc<[String]>> {
        self.family(concept_id).map(|family| family.concepts.clone())
    }
    fn revision(&self) -> i64 {
        todo!()
    }
}
impl KnowledgeConceptFamiliesPort for KnowledgeConceptFamilies {
    fn families(&self) -> Rc<[Rc<ConceptFamily>]> {
        todo!()
    }
    fn family(&self, concept_id: &str) -> Option<Rc<ConceptFamily>> {
        todo!()
    }
}
