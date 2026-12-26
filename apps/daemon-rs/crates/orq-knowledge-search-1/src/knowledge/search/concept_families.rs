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
use super::concept_merges::concept_name_tokens;
use super::concept_vectors::{ConceptPause, ConceptVectorMap, ConceptVectorSet, dot, pause_with};
use super::graph::GraphConcept;
use indexmap::{IndexMap, IndexSet};
use orq_knowledge_linking_1::knowledge::install::pins::EMBEDDING_MODEL_ID;
use orq_knowledge_linking_1::knowledge::store::errors::KnowledgeLogger;
use rt::crypto::sha256_hex;
use rt::events::{Emitter, Subscription};
use rt::promise::after_microtasks;
use rt::sort::{sort, sort_by};
use rt::{Promise, str16};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::rc::{Rc, Weak};
use std::sync::LazyLock;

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

/// A word's stem: "warming" and "warm-up"/"warmup" → "warm", "erased"/"erase" → "eras". ASCII, as name tokens are.
fn base_stem(word: &str) -> &str {
    let mut w = word;
    if w.len() >= 6 && w.ends_with("up") {
        w = &w[..w.len() - 2];
    }
    if w.len() >= 6 && w.ends_with("ing") {
        w = &w[..w.len() - 3];
    } else if w.len() >= 5 && w.ends_with("ed") {
        w = &w[..w.len() - 2];
    }
    if w.len() >= 5 && w.ends_with('e') {
        w = &w[..w.len() - 1];
    }
    w
}

/// Words that say nothing about which question a name answers: verbs any step has, quantifiers, prepositions and negations ("Use an erased iPhone" and
/// "Remove entitlements you don't actively use" share "use"; "One device per account" and "One fresh Apple ID per device" share "one"), as
/// [`family_words`] reads them.
static GENERIC_WORDS: LazyLock<HashSet<String>> = LazyLock::new(|| {
    let words = concept_name_tokens(concat!(
        "use using used create make get set add do keep take run stay put go give have need want try start check ",
        "one two three new each per every first last all any only more less most many much few some other same own ",
        "up down on in off out over under into onto via than rather then when if after before during while about like just also plus versus vs instead ",
        "not no never always dont don without avoid can should must will may might ",
        "way thing step real actual actively good best better big small high low ",
        "pick choose build write find show publish treat turn call ask let send fix make take remove replace include explain test track mine"
    ));
    words.iter().flat_map(|token| [token.clone(), base_stem(token).to_owned()]).collect()
});

/// Stems that name one thing ("Use an erased iPhone" and "Factory reset the iPhone"; "5 TikTok accounts on each iPhone" and "2–3 accounts per device").
fn synonym(stem: &str) -> Option<&'static str> {
    match stem {
        "iphon" | "phon" | "smartphon" => Some("devic"),
        "eras" | "wipe" => Some("reset"),
        _ => None,
    }
}

/// The topic words of a name: `concept_name_tokens` without numbers, roman numerals or generic words, stemmed, synonyms folded.
pub fn family_words(name: &str) -> IndexSet<String> {
    let mut out = IndexSet::new();
    for token in concept_name_tokens(name) {
        if token.len() < 2
            || token.starts_with(|c: char| c.is_ascii_digit())
            || token.bytes().all(|byte| matches!(byte, b'i' | b'v' | b'x'))
            || GENERIC_WORDS.contains(&token)
        {
            continue;
        }
        let stem = base_stem(&token);
        if !GENERIC_WORDS.contains(stem) {
            out.insert(synonym(stem).unwrap_or(stem).to_owned());
        }
    }
    out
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
        let count = self.counts.get(word).copied().unwrap_or(0);
        ((self.names + 1) as f64 / (count + 1) as f64).ln() + 1.0
    }
}

/// A topic word on more than this share of names is common ("account", "tiktok", "device", "post" on the live graph: 1–3%).
pub const FAMILY_COMMON_SHARE: f64 = 0.01;
/// … and frequent above this share ("app" 9%, "guideline" 4.8% on the live graph).
pub const FAMILY_FREQUENT_SHARE: f64 = 0.04;
/// A word on at most this many names is never common, however small the graph.
const COMMON_MIN_NAMES: i64 = 3;

/// The [`FamilyVocabulary`] of a graph's names (every concept's, of every type).
pub fn family_vocabulary(names: impl IntoIterator<Item = impl AsRef<str>>) -> FamilyVocabulary {
    let mut counts: IndexMap<String, i64> = IndexMap::new();
    let mut total = 0;
    for name in names {
        total += 1;
        for word in family_words(name.as_ref()) {
            *counts.entry(word).or_default() += 1;
        }
    }
    family_vocabulary_of(counts, total)
}

/// The [`FamilyVocabulary`] of `total` names on which each topic word occurs `counts` times (fixtures mirroring a graph).
pub fn family_vocabulary_of(counts: IndexMap<String, i64>, total: i64) -> FamilyVocabulary {
    // A smaller graph is read as if it had the calibration graph's size: its words are as telling.
    let names = total.max(FAMILY_VOCABULARY_MIN_NAMES);
    let mut common = IndexSet::new();
    let mut frequent = IndexSet::new();
    for (word, count) in &counts {
        if *count <= COMMON_MIN_NAMES {
            continue;
        }
        if *count as f64 > FAMILY_FREQUENT_SHARE * names as f64 {
            frequent.insert(word.clone());
        } else if *count as f64 > FAMILY_COMMON_SHARE * names as f64 {
            common.insert(word.clone());
        }
    }
    FamilyVocabulary { common, frequent, counts, names }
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
    let anchor = members.iter().min_by(|a, b| str16::compare(a, b)).map_or("", String::as_str);
    format!("family-{}", &sha256_hex(format!("{type}\0{anchor}"))[..12])
}

struct Prepared<'a> {
    concept: &'a FamilyConcept,
    words: IndexSet<String>,
    vectors: Vec<&'a Rc<[f32]>>,
}

/// The concepts families are made of, by type, each type's sorted by id.
fn prepare(input: &ConceptFamiliesInput) -> IndexMap<&str, Vec<Prepared<'_>>> {
    let mut by_type: IndexMap<&str, Vec<Prepared>> = IndexMap::new();
    for concept in &input.concepts {
        if !FAMILY_TYPES.contains(&concept.r#type.as_str()) || concept.entry_ids.is_empty() {
            continue;
        }
        let vectors: Vec<&Rc<[f32]>> = concept.vector_ids.iter().filter_map(|id| input.vectors.get(id)).collect();
        if vectors.is_empty() {
            continue;
        }
        let words: IndexSet<String> = std::iter::once(&concept.name).chain(&concept.names).flat_map(|name| family_words(name)).collect();
        if words.is_empty() {
            continue;
        }
        by_type.entry(&concept.r#type).or_default().push(Prepared { concept, words, vectors });
    }
    for list in by_type.values_mut() {
        sort_by(list, |a, b| str16::compare(&a.concept.id, &b.concept.id));
    }
    by_type
}

/// The link of two concepts (0: none); see the module header.
fn link_of(a: &Prepared, b: &Prepared, params: &ConceptFamilyParams, vocabulary: &FamilyVocabulary) -> f64 {
    let mut rare = false;
    let mut common = 0;
    let mut specificity = 0.0;
    for word in &a.words {
        if !b.words.contains(word) || vocabulary.frequent.contains(word) {
            continue;
        }
        if vocabulary.common.contains(word) {
            common += 1;
        } else {
            rare = true;
        }
        specificity += vocabulary.weight(word);
    }
    if !rare {
        if common < 2 {
            return 0.0;
        }
        // Common words only: the names say little else: the shorter nothing the longer does not, or each one word the other lacks ("2–3 maximum per
        // device" ~ "one per device").
        let only = |x: &IndexSet<String>, y: &IndexSet<String>| x.iter().filter(|word| !vocabulary.frequent.contains(*word) && !y.contains(*word)).count();
        let (small, large) = if a.words.len() <= b.words.len() { (&a.words, &b.words) } else { (&b.words, &a.words) };
        let extra = only(small, large);
        if extra > 1 || (extra == 1 && only(large, small) > 1) {
            return 0.0;
        }
    }
    let mut similarity = -1.0;
    for x in &a.vectors {
        for y in &b.vectors {
            similarity = rt::num::max(similarity, dot(x, y));
        }
    }
    if similarity < (if rare { params.near } else { params.common_near }) {
        return 0.0;
    }
    similarity * (specificity / params.specific).min(1.0)
}

/// One type's links: index → index → link (both directions).
type Links = IndexMap<usize, IndexMap<usize, f64>>;

/// Two groups, or a concept and a group, that may join.
struct BestPair {
    a: usize,
    b: usize,
    mean: f64,
}

/// Average linkage over one type's links (see the module header).
fn cluster(items: &[Prepared], links: &Links, params: &ConceptFamilyParams) -> Vec<Vec<usize>> {
    // Groups by their smallest member index; sums of links between groups.
    let mut members: IndexMap<usize, Vec<usize>> = links.keys().map(|i| (*i, vec![*i])).collect();
    let mut sums = links.clone();
    loop {
        let mut best: Option<BestPair> = None;
        for (&a, row) in &sums {
            let size_a = members[&a].len();
            for (&b, sum) in row {
                if b <= a {
                    continue;
                }
                let size_b = members[&b].len();
                if size_a + size_b > params.max_size {
                    continue;
                }
                let mean = sum / (size_a * size_b) as f64;
                if mean < params.link {
                    continue;
                }
                let better = best.as_ref().is_none_or(|best| {
                    mean > best.mean + 1e-12 || ((mean - best.mean).abs() <= 1e-12 && (a < best.a || (a == best.a && b < best.b)))
                });
                if better {
                    best = Some(BestPair { a, b, mean });
                }
            }
        }
        // `a` is the smaller of the two.
        let Some(BestPair { a: keep, b: drop, .. }) = best else { break };
        let dropped = members.shift_remove(&drop).unwrap_or_default();
        members[&keep].extend(dropped);
        let row_drop = sums.shift_remove(&drop).unwrap_or_default();
        sums[&keep].shift_remove(&drop);
        for (other, sum) in row_drop {
            if other == keep {
                continue;
            }
            *sums[&keep].entry(other).or_insert(0.0) += sum;
            let row_other = &mut sums[&other];
            *row_other.entry(keep).or_insert(0.0) += sum;
            row_other.shift_remove(&drop);
        }
    }
    // A group of one guide's steps is no family; its concepts (and those left alone) may still join one: each, in order, the family it links best to on
    // average, at `link` or more.
    let entries_of = |group: &[usize]| group.iter().flat_map(|i| &items[*i].concept.entry_ids).collect::<HashSet<_>>().len();
    let mut families: Vec<Vec<usize>> = members.into_values().filter(|group| group.len() >= 2 && entries_of(group) >= 2).collect();
    let placed: HashSet<usize> = families.iter().flatten().copied().collect();
    let mut left: Vec<usize> = links.keys().copied().filter(|i| !placed.contains(i)).collect();
    left.sort_unstable();
    for i in left {
        let row = &links[&i];
        let mut best: Option<(usize, f64)> = None;
        for (at, group) in families.iter().enumerate() {
            if group.len() >= params.max_size {
                continue;
            }
            let sum = group.iter().fold(0.0, |sum, member| sum + row.get(member).copied().unwrap_or(0.0));
            let mean = sum / group.len() as f64;
            if mean >= params.link && best.is_none_or(|(_, best)| mean > best + 1e-12) {
                best = Some((at, mean));
            }
        }
        if let Some((at, _)) = best {
            families[at].push(i);
        }
    }
    families
}

/// The links of the concepts at `rows` with every later one, into `links`.
fn links_of(items: &[Prepared], params: &ConceptFamilyParams, vocabulary: &FamilyVocabulary, rows: Range<usize>, links: &mut Links) {
    for i in rows {
        for j in i + 1..items.len() {
            let link = link_of(&items[i], &items[j], params, vocabulary);
            if link <= 0.0 {
                continue;
            }
            links.entry(i).or_default().insert(j, link);
            links.entry(j).or_default().insert(i, link);
        }
    }
}

fn families_from(r#type: &str, items: &[Prepared], groups: Vec<Vec<usize>>) -> Vec<ConceptFamily> {
    let mut out = Vec::new();
    for group in groups {
        let mut concepts: Vec<&FamilyConcept> = group.into_iter().map(|i| items[i].concept).collect();
        let entries: HashSet<&String> = concepts.iter().flat_map(|concept| &concept.entry_ids).collect();
        if concepts.len() < 2 || entries.len() < 2 {
            continue;
        }
        sort_by(&mut concepts, |a, b| b.entry_ids.len().cmp(&a.entry_ids.len()).then_with(|| str16::compare(&a.id, &b.id)));
        let ids: Vec<String> = concepts.into_iter().map(|concept| concept.id.clone()).collect();
        let mut entry_ids: Vec<String> = entries.into_iter().cloned().collect();
        sort(&mut entry_ids);
        out.push(ConceptFamily { id: concept_family_id(r#type, &ids), r#type: r#type.to_owned(), concepts: ids.into(), entry_ids: entry_ids.into() });
    }
    out
}

/// Largest first.
fn sort_families(families: &mut Vec<ConceptFamily>) {
    sort_by(families, |a, b| b.concepts.len().cmp(&a.concepts.len()).then_with(|| str16::compare(&a.id, &b.id)));
}

/// The bars and vocabulary an input is read with.
fn rule_of(input: &ConceptFamiliesInput) -> (ConceptFamilyParams, Cow<'_, FamilyVocabulary>) {
    let vocabulary = match &input.vocabulary {
        Some(vocabulary) => Cow::Borrowed(vocabulary),
        None => Cow::Owned(family_vocabulary(input.concepts.iter().map(|concept| &concept.name))),
    };
    (input.params.unwrap_or(E5_SMALL_FAMILY_PARAMS), vocabulary)
}

const PAUSE_EVERY_ROWS: usize = 32;

/// The families of a set of concepts (see the module header), largest first; deterministic. For other modules that need the rule itself; the live families
/// are [`KnowledgeConceptFamilies`]'.
pub fn families_of(input: ConceptFamiliesInput) -> Vec<ConceptFamily> {
    let (params, vocabulary) = rule_of(&input);
    let mut out = Vec::new();
    for (r#type, items) in prepare(&input) {
        let mut links = Links::new();
        links_of(&items, &params, &vocabulary, 0..items.len(), &mut links);
        out.extend(families_from(r#type, &items, cluster(&items, &links, &params)));
    }
    sort_families(&mut out);
    out
}

/// [`families_of`], a turn of the event loop (or `pause`) every few rows (the daemon's background computation).
pub async fn plan_concept_families(input: ConceptFamiliesInput, pause: Option<ConceptPause>) -> Vec<ConceptFamily> {
    let (params, vocabulary) = rule_of(&input);
    let mut out = Vec::new();
    for (r#type, items) in prepare(&input) {
        let mut links = Links::new();
        for from in (0..items.len()).step_by(PAUSE_EVERY_ROWS) {
            links_of(&items, &params, &vocabulary, from..items.len().min(from + PAUSE_EVERY_ROWS), &mut links);
            pause_with(pause.as_ref()).await;
        }
        out.extend(families_from(r#type, &items, cluster(&items, &links, &params)));
    }
    sort_families(&mut out);
    out
}

/// The current graph's concepts as families read them (a merge: its sources' names and vectors).
pub fn family_concepts_of(concepts: &[Rc<GraphConcept>]) -> Vec<FamilyConcept> {
    let read = concepts.iter().filter(|concept| FAMILY_TYPES.contains(&concept.concept_type())).map(|concept| {
        let sources = concept.merge.as_ref().map(|merge| merge.sources.as_slice()).unwrap_or_default();
        let (names, vector_ids) = if sources.is_empty() {
            (vec![concept.name().to_owned()], vec![concept.id().to_owned()])
        } else {
            sources.iter().map(|source| (source.name().to_owned(), source.id().to_owned())).unzip()
        };
        FamilyConcept {
            id: concept.id().to_owned(),
            r#type: concept.concept_type().to_owned(),
            name: concept.name().to_owned(),
            names,
            entry_ids: concept.entry_ids.clone(),
            vector_ids,
        }
    });
    read.collect()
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
    list: RefCell<Rc<[Rc<ConceptFamily>]>>,
    by_concept: RefCell<HashMap<String, Rc<ConceptFamily>>>,
    rev: Cell<i64>,
    /// The graph revision the families were computed at.
    computed_at: Cell<Option<i64>>,
    running: RefCell<Option<Promise<()>>>,
    dirty: Cell<bool>,
    stopped: Cell<bool>,
    listeners: Emitter<()>,
    this: Weak<Self>,
}
impl KnowledgeConceptFamilies {
    pub fn new(options: KnowledgeConceptFamiliesOptions) -> Rc<Self> {
        let logger = options.logger.clone().unwrap_or_else(rt::console::console);
        Rc::new_cyclic(|this| Self {
            options,
            logger,
            list: RefCell::default(),
            by_concept: RefCell::default(),
            rev: Cell::new(0),
            computed_at: Cell::new(None),
            running: RefCell::default(),
            dirty: Cell::new(false),
            stopped: Cell::new(false),
            listeners: Emitter::new(),
            this: this.clone(),
        })
    }
    /// Called after the families changed.
    pub fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription {
        self.listeners.on(move |()| listener())
    }
    /// The concepts or their vectors may have changed: recompute in the background.
    pub fn update(&self) {
        if self.stopped.get() {
            return;
        }
        self.dirty.set(true);
        if self.running.borrow().is_some() {
            return;
        }
        let Some(this) = self.this.upgrade() else { return };
        let run = rt::spawn(async move {
            while this.dirty.get() && !this.stopped.get() {
                this.dirty.set(false);
                this.compute().await;
            }
            this.running.take();
        });
        // One that settled at once (no vectors: no families) has cleared `running` already.
        if !run.is_settled() {
            *self.running.borrow_mut() = Some(run);
        }
    }
    /// Resolves once no computation is running or queued (tests, shutdown).
    pub async fn idle(&self) {
        loop {
            let running = self.running.borrow().clone();
            let Some(running) = running else { return };
            running.await;
        }
    }
    pub async fn stop(&self) {
        self.stopped.set(true);
        self.idle().await;
    }

    /// The graph moved since the families were computed (a merge undone): compute them again, in the background.
    fn refresh(&self) {
        let revision = self.options.revision.as_ref().map(|revision| revision());
        if revision.is_some() && revision != self.computed_at.get() && self.running.borrow().is_none() {
            self.update();
        }
    }

    async fn compute(&self) {
        self.computed_at.set(self.options.revision.as_ref().map(|revision| revision()));
        let set = (self.options.vectors)();
        let calibrated = set.and_then(|set| Some((self.options.params.or_else(|| family_params_for(&set.model_id))?, set)));
        let mut families = Vec::new();
        if let Some((params, set)) = calibrated {
            let concepts = (self.options.concepts)();
            let input = ConceptFamiliesInput {
                concepts: family_concepts_of(&concepts),
                vectors: set.vectors.clone(),
                params: Some(params),
                vocabulary: Some(family_vocabulary(concepts.iter().map(|concept| concept.name()))),
            };
            families = plan_concept_families(input, self.options.pause.clone()).await;
            // Never published inside the caller of `update`, even with a `pause` that is over at once.
            after_microtasks(1).await;
        }
        // A newer graph or set of vectors arrived meanwhile: the next pass replaces this one.
        if self.stopped.get() || self.dirty.get() {
            return;
        }
        let families: Rc<[Rc<ConceptFamily>]> = families.into_iter().map(Rc::new).collect();
        let by_concept = families.iter().flat_map(|family| family.concepts.iter().map(|id| (id.clone(), family.clone())));
        self.by_concept.replace(by_concept.collect());
        if self.list.replace(families.clone()) == families {
            return;
        }
        self.rev.set(self.rev.get() + 1);
        self.listeners.emit(&());
    }
}
impl KnowledgeConceptFamilyLookup for KnowledgeConceptFamilies {
    fn family_of(&self, concept_id: &str) -> Option<Rc<[String]>> {
        self.family(concept_id).map(|family| family.concepts.clone())
    }
    fn revision(&self) -> i64 {
        self.rev.get()
    }
}
impl KnowledgeConceptFamiliesPort for KnowledgeConceptFamilies {
    fn families(&self) -> Rc<[Rc<ConceptFamily>]> {
        self.refresh();
        self.list.borrow().clone()
    }
    fn family(&self, concept_id: &str) -> Option<Rc<ConceptFamily>> {
        self.refresh();
        let known = self.by_concept.borrow().get(concept_id).cloned();
        known.or_else(|| {
            let canonical = (self.options.canonical)(concept_id);
            self.by_concept.borrow().get(&canonical).cloned()
        })
    }
}

#[cfg(test)]
#[path = "concept_families_model_test.rs"]
mod concept_families_model_test;
#[cfg(test)]
#[path = "concept_families_test.rs"]
mod concept_families_test;
