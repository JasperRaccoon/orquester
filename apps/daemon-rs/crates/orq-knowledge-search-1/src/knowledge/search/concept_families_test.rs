//! Port of apps/daemon/src/knowledge/search/concept-families.test.ts
use super::{
    ConceptFamiliesInput, ConceptFamily, E5_SMALL_FAMILY_PARAMS, FamilyConcept, FamilyVocabulary, KnowledgeConceptFamilies, KnowledgeConceptFamiliesOptions,
    KnowledgeConceptFamiliesPort, KnowledgeConceptFamilyLookup, concept_family_id, family_concepts_of, family_vocabulary_of, family_words,
    plan_concept_families,
};
use crate::knowledge::search::concept_vectors::{ConceptPause, ConceptVectorSet};
use crate::knowledge::search::graph::{GraphConcept, GraphConceptMerge, GraphConceptSource};
use indexmap::IndexMap;
use orq_api_5::api_pkg::{KnowledgeConcept, KnowledgeConceptRef};
use orq_knowledge_linking_1::knowledge::install::pins::EMBEDDING_MODEL_ID;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const DIMS: usize = 64;

/// A unit vector around `base` (an axis per question), `spread` along its own axis: same-base pairs score 1/(1+spread²). An `own` axis past the last one
/// is left out, as a write past a typed array's end is.
fn around(base: usize, own: usize, similarity: f64) -> Rc<[f32]> {
    let t = (1.0 / similarity - 1.0).sqrt();
    let mut v = [0.0_f32; DIMS];
    v[base] = 1.0;
    if let Some(x) = v.get_mut(own) {
        *x = t as f32;
    }
    let norm = 1.0_f64.hypot(t);
    v.map(|x| (f64::from(x) / norm) as f32).into()
}

#[derive(Clone)]
struct Item {
    concept: FamilyConcept,
    vector: Rc<[f32]>,
}
#[derive(Default)]
struct Options<'a> {
    r#type: Option<&'a str>,
    entries: Option<&'a [&'a str]>,
    similarity: Option<f64>,
    id: Option<&'a str>,
}
fn similarity(similarity: f64) -> Options<'static> {
    Options { similarity: Some(similarity), ..Options::default() }
}
fn typed(r#type: &str) -> Options<'_> {
    Options { r#type: Some(r#type), ..Options::default() }
}

/// The concepts of a test, each with an axis of its own: TS counts them over the whole file, so each test starts where the one before it ends there.
struct Axis(Cell<usize>);
impl Axis {
    fn from(first: usize) -> Self {
        Self(Cell::new(first))
    }
    fn concept(&self, name: &str, base: usize) -> Item {
        self.concept_with(name, base, Options::default())
    }
    fn concept_with(&self, name: &str, base: usize, options: Options) -> Item {
        let slug = || format!("tactic-{}", rt::re!("[^a-z0-9]+", "g").replace(&name.to_lowercase(), "-"));
        let id = options.id.map_or_else(slug, str::to_owned);
        let entry_ids = match options.entries {
            Some(entries) => entries.iter().map(|id| (*id).to_owned()).collect(),
            None => vec![format!("ke_{}", rt::str16::slice_from(&id, -12))],
        };
        let own = self.0.replace(self.0.get() + 1);
        Item {
            concept: FamilyConcept {
                id: id.clone(),
                r#type: options.r#type.unwrap_or("Tactic").to_owned(),
                name: name.to_owned(),
                names: vec![name.to_owned()],
                entry_ids,
                vector_ids: vec![id],
            },
            vector: around(base, own, options.similarity.unwrap_or(0.9)),
        }
    }
}

fn vocabulary(counts: &[(&str, i64)], total: i64) -> FamilyVocabulary {
    family_vocabulary_of(counts.iter().map(|(word, count)| ((*word).to_owned(), *count)).collect(), total)
}
/// No word is common: every shared topic word links.
fn rare() -> FamilyVocabulary {
    vocabulary(&[], 3000)
}

fn input(items: &[Item], vocabulary: FamilyVocabulary) -> ConceptFamiliesInput {
    ConceptFamiliesInput {
        concepts: items.iter().map(|item| item.concept.clone()).collect(),
        vectors: Rc::new(items.iter().map(|item| (item.concept.id.clone(), item.vector.clone())).collect()),
        params: E5_SMALL_FAMILY_PARAMS,
        vocabulary,
    }
}
fn at_once() -> ConceptPause {
    Rc::new(|| Box::pin(async {}))
}
async fn families(items: &[Item]) -> Vec<ConceptFamily> {
    families_with(items, &rare()).await
}
async fn families_with(items: &[Item], vocabulary: &FamilyVocabulary) -> Vec<ConceptFamily> {
    plan_concept_families(input(items, vocabulary.clone()), Some(at_once())).await
}
fn sorted<S: Into<String>>(list: impl IntoIterator<Item = S>) -> Vec<String> {
    let mut list = list.into_iter().map(Into::into).collect();
    rt::sort::sort(&mut list);
    list
}
fn names(items: &[Item], result: &[ConceptFamily]) -> Vec<Vec<String>> {
    let name_of = |id: &String| items.iter().find(|item| item.concept.id == *id).unwrap().concept.name.clone();
    result.iter().map(|family| sorted(family.concepts.iter().map(name_of))).collect()
}

/// "topic words: no glue, generic words, numbers or roman numerals; stems and synonyms"
#[test]
fn topic_words() {
    let words = |name: &str| sorted(family_words(name));
    assert_eq!(words("Warm up the account for 48 hours before posting"), ["account", "hour", "post", "warm"]);
    assert_eq!(words("3-5 days of warming up"), ["day", "warm"]);
    assert_eq!(words("TikTok account warmup"), ["account", "tiktok", "warm"]);
    // "erased" and "factory reset" name one thing; an iPhone is a device.
    assert_eq!(words("Use an erased iPhone"), ["devic", "reset"]);
    assert_eq!(words("Factory reset the iPhone"), ["devic", "factory", "reset"]);
    assert_eq!(family_words("Remove entitlements you don't actively use").into_iter().collect::<Vec<_>>(), ["entitlement"]);
    assert_eq!(family_words("Guideline 2.4.5(ii)").into_iter().collect::<Vec<_>>(), ["guidelin"]);
    assert_eq!(words("Always pick US/EU servers plus one"), ["eu", "server", "us"]);
}

/// "close concepts sharing a topic word form a family; the same closeness with only a generic word does not"
#[rt::test]
async fn close_concepts_sharing_a_topic_word_form_a_family() {
    let axis = Axis::from(10);
    let items = [
        axis.concept("Warm up the account for 48 hours", 0),
        axis.concept("Warm up each account for 3 days", 0),
        axis.concept("3-5 days of warming up", 0),
    ];
    assert_eq!(
        names(&items, &families(&items).await),
        [["3-5 days of warming up", "Warm up each account for 3 days", "Warm up the account for 48 hours"]]
    );
    // "Remove entitlements you don't actively use" ~ "Use an erased iPhone" at 0.93: only "use" in common.
    let look_alikes = [
        axis.concept_with("Remove entitlements you don't actively use", 1, similarity(0.93)),
        axis.concept_with("Use an erased iPhone", 1, similarity(0.93)),
    ];
    assert_eq!(families(&look_alikes).await, []);
}

/// "below the bar, no family"
#[rt::test]
async fn below_the_bar_no_family() {
    let axis = Axis::from(15);
    let items = [
        axis.concept_with("No SIM in the phone", 2, similarity(0.86)),
        axis.concept_with("Never keep a foreign SIM in the phone", 2, similarity(0.86)),
    ];
    assert_eq!(families(&items).await, []);
    let close =
        [axis.concept_with("No SIM in the phone", 3, similarity(0.88)), axis.concept_with("Never keep a foreign SIM", 3, similarity(0.88))];
    assert_eq!(families(&close).await.len(), 1);
}

/// "common words link only two at a time, with nothing else in the shorter name; frequent ones never"
#[rt::test]
async fn common_words_link_only_two_at_a_time() {
    let axis = Axis::from(19);
    let vocabulary = vocabulary(&[("account", 79), ("devic", 101), ("tiktok", 63), ("guidelin", 143), ("lock", 2), ("chargeback", 2)], 2979);
    let device = [
        axis.concept("One device per account", 4),
        axis.concept("2–3 accounts per device", 4),
        axis.concept("5 TikTok accounts on each iPhone", 4),
    ];
    assert_eq!(
        names(&device, &families_with(&device, &vocabulary).await),
        [["2–3 accounts per device", "5 TikTok accounts on each iPhone", "One device per account"]]
    );
    // One common word ("account"), however close: no link.
    let lone = [
        axis.concept_with("One device per account", 5, similarity(0.95)),
        axis.concept_with("Locking accounts after chargebacks", 5, similarity(0.95)),
    ];
    assert_eq!(families_with(&lone, &vocabulary).await, []);
    // Two common words, but the shorter name says more ("lock", "chargeback"): no link.
    let more = [
        axis.concept_with("TikTok account device", 6, similarity(0.95)),
        axis.concept_with("Lock TikTok account chargeback", 6, similarity(0.95)),
    ];
    assert_eq!(families_with(&more, &vocabulary).await, []);
    let guideline = |name| axis.concept_with(name, 7, Options { r#type: Some("Guideline"), similarity: Some(0.97), ..Options::default() });
    let guidelines = [guideline("Guideline 1.4"), guideline("Guideline 2.2")];
    assert_eq!(families_with(&guidelines, &vocabulary).await, []);
}

/// "common words: each name may have one word the other lacks; more, and no link"
#[rt::test]
async fn common_words_each_name_may_have_one_word_the_other_lacks() {
    let axis = Axis::from(28);
    let vocabulary = vocabulary(&[("account", 79), ("devic", 101), ("tiktok", 63), ("us", 78), ("number", 25)], 2979);
    let swap = [
        axis.concept("Create TikTok accounts (2–3 maximum per device)", 40),
        axis.concept("Start with used iPhones and TikTok accounts from zero", 40),
    ];
    assert_eq!(families_with(&swap, &vocabulary).await.len(), 1, "maximum ~ zero: one word each");
    let more = [
        axis.concept("Create TikTok accounts (2–3 maximum per device)", 41),
        axis.concept("One new device for each US number/TikTok account", 41),
    ];
    assert_eq!(families_with(&more, &vocabulary).await, [], "maximum ~ us, number: the longer says two things more");
}

/// "a concept left in a group of one guide's steps still joins the family it links best to"
#[rt::test]
async fn a_concept_left_in_a_group_of_one_guide_still_joins_a_family() {
    // Two steps of Alex's guide pair up first (0.99, "account"), a group of one entry; the others pair (0.95, "warm"); the warm-up step links to both of
    // them (0.986), the VPN step to neither.
    let axis = Axis::from(32);
    let unit = |parts: &[(usize, f64)]| -> Rc<[f32]> {
        let mut v = [0.0_f32; DIMS];
        for (i, x) in parts {
            v[*i] = *x as f32;
        }
        let norm = v.iter().map(|x| f64::from(*x) * f64::from(*x)).sum::<f64>().sqrt();
        v.map(|x| (f64::from(x) / norm) as f32).into()
    };
    let item = |name, entry: &str, vector| {
        let concept = axis.concept(name, 0).concept;
        Item { concept: FamilyConcept { entry_ids: vec![entry.to_owned()], ..concept }, vector }
    };
    let items = [
        item("Warm up the account before posting", "ke_alex", unit(&[(50, 1.0), (51, 0.1), (52, 0.1)])),
        item("Keep a VPN on during the account setup", "ke_alex", unit(&[(50, 1.0), (51, 0.2)])),
        item("Warm up for 3 days", "ke_yanme", unit(&[(50, 1.0), (52, 0.2), (53, 0.1)])),
        item("Warm up for 48 hours", "ke_jason", unit(&[(50, 1.0), (52, 0.2), (54, 0.1)])),
    ];
    assert_eq!(names(&items, &families(&items).await), [["Warm up for 3 days", "Warm up for 48 hours", "Warm up the account before posting"]]);
}

/// "a family needs two entries; only claim types; never across types"
#[rt::test]
async fn a_family_needs_two_entries_and_one_claim_type() {
    let axis = Axis::from(36);
    let entries = || Options { entries: Some(&["ke_one"]), ..Options::default() };
    let one = [axis.concept_with("No SIM in the phone", 8, entries()), axis.concept_with("Never keep a foreign SIM", 8, entries())];
    assert_eq!(families(&one).await, []);
    let persons = [axis.concept_with("Alex warm", 9, typed("Person")), axis.concept_with("Alex warm up", 9, typed("Person"))];
    assert_eq!(families(&persons).await, []);
    let mixed = [axis.concept_with("Scamalytics", 10, typed("Tool")), axis.concept("Check a Scamalytics score", 10)];
    assert_eq!(families(&mixed).await, []);
    for r#type in ["Tactic", "Tool", "Metric", "Result", "Guideline"] {
        let member = |letter: &str| {
            let id = format!("{type}-{letter}");
            axis.concept_with(&format!("Scamalytics {type} {letter}"), 11, Options { r#type: Some(r#type), id: Some(&id), ..Options::default() })
        };
        let pair = [member("a"), member("b")];
        assert_eq!(families(&pair).await.len(), 1, "{type}");
    }
}

/// "average linkage: one shared word does not chain two questions together"
#[rt::test]
async fn one_shared_word_does_not_chain_two_questions() {
    let axis = Axis::from(52);
    // A–B share "sim", B–C share "vpn", A–C nothing: B joins one side only.
    let items = [
        axis.concept("No SIM in the phone", 12),
        axis.concept("Remove the SIM card and stay on VPN", 12),
        axis.concept("Keep the VPN active", 12),
    ];
    let result = names(&items, &families(&items).await);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].len(), 2);
    // A group joins another only when most pairs across them link.
    let two = [
        axis.concept("Warm up for 48 hours", 13),
        axis.concept("Warm up for 3 days", 13),
        axis.concept("No SIM in the phone", 13),
        axis.concept("Never keep a foreign SIM", 13),
    ];
    let mut groups = names(&two, &families(&two).await);
    groups.sort_by_key(|group| group.join(","));
    assert_eq!(groups, [["Never keep a foreign SIM", "No SIM in the phone"], ["Warm up for 3 days", "Warm up for 48 hours"]]);
}

/// "a family has at most maxSize concepts"
#[rt::test]
async fn a_family_has_at_most_max_size_concepts() {
    let axis = Axis::from(59);
    let max = E5_SMALL_FAMILY_PARAMS.max_size;
    let items: Vec<Item> =
        ('a'..).take(max + 3).map(|letter| axis.concept_with(&format!("Warm up variant {letter}"), 14, similarity(0.95))).collect();
    let result = families(&items).await;
    assert!(result.iter().all(|family| family.concepts.len() <= max));
    assert_eq!(result[0].concepts.len(), max);
}

/// "deterministic: the same families whatever the input order; the id follows the first member"
#[rt::test]
async fn deterministic_whatever_the_input_order() {
    let axis = Axis::from(74);
    let items = [
        axis.concept("Warm up for 48 hours", 15),
        axis.concept("Warm up for 3 days", 15),
        axis.concept("No SIM in the phone", 16),
        axis.concept("Never keep a foreign SIM", 16),
        axis.concept("Warm up for 5-7 days", 15),
    ];
    let forward = families(&items).await;
    let reversed: Vec<Item> = items.iter().rev().cloned().collect();
    assert_eq!(families(&reversed).await, forward);
    for family in &forward {
        assert_eq!(family.id, concept_family_id(&family.r#type, &family.concepts));
    }
    let id = |members: &[&str]| concept_family_id("Tactic", &members.iter().map(|id| (*id).to_owned()).collect::<Vec<_>>());
    assert_eq!(id(&["b", "a", "c"]), id(&["a", "z"]));
    // Members by entries, most first; every entry listed once.
    let warm = forward.iter().find(|family| family.concepts.len() == 3).unwrap();
    assert_eq!(warm.entry_ids.len(), 3);
}

fn tactic(id: &str, name: &str) -> KnowledgeConcept {
    KnowledgeConcept {
        concept_ref: KnowledgeConceptRef { id: id.to_owned(), name: name.to_owned(), r#type: "Tactic".to_owned() },
        confidence: 1.0,
        ..KnowledgeConcept::default()
    }
}
fn graph_concept(id: &str, name: &str, entry_id: &str, merge: &[(&str, &str)]) -> Rc<GraphConcept> {
    let entry_ids = vec![entry_id.to_owned()];
    let source = |(id, name): &(&str, &str)| Rc::new(GraphConceptSource { concept: tactic(id, name), entry_ids: entry_ids.clone() });
    let sources: Vec<_> = merge.iter().map(source).collect();
    Rc::new(GraphConcept {
        concept: tactic(id, name),
        merge: (!sources.is_empty()).then(|| GraphConceptMerge { id: id.to_owned(), sources }),
        entry_ids,
    })
}
type Vectors = IndexMap<String, Rc<[f32]>>;
fn vectors_of<const N: usize>(vectors: [(&str, Rc<[f32]>); N]) -> Vectors {
    vectors.into_iter().map(|(id, vector)| (id.to_owned(), vector)).collect()
}

/// "a merged concept reads its sources' names and vectors"
#[rt::test]
async fn a_merged_concept_reads_its_sources() {
    let merged = graph_concept("tactic-a", "Kept name", "ke_a", &[("tactic-a", "Kept name"), ("tactic-b", "Warm up for 3 days")]);
    let mut concepts = family_concepts_of(&[merged]);
    assert_eq!(concepts[0].names, ["Kept name", "Warm up for 3 days"]);
    assert_eq!(concepts[0].vector_ids, ["tactic-a", "tactic-b"]);
    let vectors = vectors_of([("tactic-a", around(20, 21, 0.5)), ("tactic-b", around(22, 23, 0.9)), ("tactic-c", around(22, 24, 0.9))]);
    concepts.extend(family_concepts_of(&[graph_concept("tactic-c", "Warm up for 48 hours", "ke_c", &[])]));
    let input = ConceptFamiliesInput { concepts, vectors: Rc::new(vectors), params: E5_SMALL_FAMILY_PARAMS, vocabulary: rare() };
    let result = plan_concept_families(input, Some(at_once())).await;
    let members: Vec<Vec<String>> = result.iter().map(|family| sorted(family.concepts.iter().cloned())).collect();
    assert_eq!(members, [["tactic-a", "tactic-c"]]);
}

/// "the live families: computed on update, by the vectors' model, answered for merged ids, recomputed when the graph moves"
#[rt::test]
async fn the_live_families() {
    struct World {
        concepts: RefCell<Vec<Rc<GraphConcept>>>,
        vectors: RefCell<Vectors>,
        model_id: RefCell<String>,
        revision: Cell<i64>,
        changes: Cell<usize>,
    }
    let world = Rc::new(World {
        concepts: RefCell::new(vec![
            graph_concept("tactic-warm-48", "Warm up for 48 hours", "ke_1", &[]),
            graph_concept("tactic-warm-3", "Warm up for 3 days", "ke_2", &[]),
            graph_concept("tactic-sim", "No SIM", "ke_3", &[]),
        ]),
        vectors: RefCell::new(vectors_of([
            ("tactic-warm-48", around(30, 31, 0.9)),
            ("tactic-warm-3", around(30, 32, 0.9)),
            ("tactic-sim", around(33, 34, 0.9)),
        ])),
        model_id: RefCell::new(EMBEDDING_MODEL_ID.to_owned()),
        revision: Cell::new(1),
        changes: Cell::new(0),
    });
    let (concepts, revision, vectors, changed) = (world.clone(), world.clone(), world.clone(), world.clone());
    let live = KnowledgeConceptFamilies::new(KnowledgeConceptFamiliesOptions {
        concepts: Rc::new(move || concepts.concepts.borrow().clone().into()),
        canonical: Rc::new(|id| if id == "tactic-folded" { "tactic-warm-3".to_owned() } else { id.to_owned() }),
        revision: Some(Rc::new(move || revision.revision.get())),
        vectors: Rc::new(move || {
            Some(Rc::new(ConceptVectorSet { model_id: vectors.model_id.borrow().clone(), vectors: Rc::new(vectors.vectors.borrow().clone()) }))
        }),
        pause: Some(at_once()),
    });
    let _ = live.on_change(Rc::new(move || changed.changes.set(changed.changes.get() + 1)));
    let family_of = |id: &str| live.family_of(id).map(|members| sorted(members.iter().cloned()));
    assert!(live.families().is_empty());
    assert_eq!(family_of("tactic-warm-48"), None);
    live.update();
    live.idle().await;
    assert_eq!(world.changes.get(), 1);
    let warm = Some(sorted(["tactic-warm-3", "tactic-warm-48"]));
    assert_eq!(family_of("tactic-warm-48"), warm);
    assert_eq!(family_of("tactic-folded"), warm);
    assert_eq!(family_of("tactic-sim"), None);
    assert_eq!(live.revision(), 1);
    // The same families again: no change announced.
    live.update();
    live.idle().await;
    assert_eq!(world.changes.get(), 1);
    // The graph moved (a merge undone): a read computes them again.
    world.concepts.borrow_mut().push(graph_concept("tactic-warm-5", "Warm up for 5-7 days", "ke_4", &[]));
    world.vectors.borrow_mut().insert("tactic-warm-5".to_owned(), around(30, 35, 0.9));
    world.revision.set(2);
    family_of("tactic-warm-48");
    live.idle().await;
    assert_eq!(family_of("tactic-warm-48").unwrap().len(), 3);
    assert_eq!(world.changes.get(), 2);
    // Another model's vectors: no families.
    *world.model_id.borrow_mut() = "some/other-model".to_owned();
    live.update();
    live.idle().await;
    assert!(live.families().is_empty());
    live.stop().await;
}
