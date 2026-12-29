//! Port of apps/daemon/src/knowledge/linking/context.test.ts
use crate::knowledge::search::fake_vector_index::{FakeVectorIndex, around, axis};
use orq_api_5::api_pkg::{KnowledgeConceptRef, KnowledgeEntryMeta, knowledge_worker_text_size};
use orq_knowledge_linking_1::knowledge::linking::context::{
    CONTEXT_CONCEPTS_MAX, CONTEXT_HEADING, EntryDocumentLocator, KnowledgeLinkGraphView, LINK_CONTEXT_VERSION, WINDOW_MIN_CHARS, document_of,
    link_context_provider, nearest_neighbours, neighbour_context_block,
};
use orq_knowledge_linking_1::knowledge::linking::inbox::InboxTaskEnvelope;
use orq_knowledge_linking_1::knowledge::ports::{KnowledgeEntryMirror, KnowledgeVectorIndex};
use rt::re;
use rt::testing::{TempDir, temp_dir};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

const DIMS: usize = 16;

fn concept(r#type: &str, name: &str) -> KnowledgeConceptRef {
    let id = format!("{}-{}", r#type.to_lowercase(), re!(r"\W+", "g").replace(&name.to_lowercase(), "-"));
    KnowledgeConceptRef { id, name: name.into(), r#type: r#type.into() }
}

struct GraphView {
    index: Rc<FakeVectorIndex>,
    concepts: HashMap<String, Rc<[KnowledgeConceptRef]>>,
    reads: Cell<usize>,
}
impl KnowledgeLinkGraphView for GraphView {
    fn vectors(&self) -> Rc<dyn KnowledgeVectorIndex> {
        self.index.clone()
    }
    fn concepts_of(&self, entry_id: &str) -> Rc<[KnowledgeConceptRef]> {
        self.reads.set(self.reads.get() + 1);
        self.concepts.get(entry_id).cloned().unwrap_or_default()
    }
    fn contradicting(&self, _concept_id: &str) -> Vec<String> {
        Vec::new()
    }
}

fn view(index: &Rc<FakeVectorIndex>, concepts: impl IntoIterator<Item = (impl Into<String>, Vec<KnowledgeConceptRef>)>) -> Rc<GraphView> {
    let concepts = concepts.into_iter().map(|(id, list)| (id.into(), list.into())).collect();
    Rc::new(GraphView { index: index.clone(), concepts, reads: Cell::new(0) })
}

/// ke_t and seven entries around it, closest first: n1 (0.99) … n7 (0.9); `far` is unrelated.
fn corpus() -> Rc<FakeVectorIndex> {
    let index = FakeVectorIndex::new();
    index.set("ke_t", [axis(DIMS, 0)]);
    for (i, cos) in [0.99, 0.98, 0.97, 0.96, 0.95, 0.94, 0.9].into_iter().enumerate() {
        index.set(&format!("ke_n{}", i + 1), [around(DIMS, 0, i + 1, cos)]);
    }
    index.set("ke_far", [axis(DIMS, 15)]);
    Rc::new(index)
}

/// Twelve concepts for each of the five nearest neighbours.
fn many(suffix: &str) -> Vec<(String, Vec<KnowledgeConceptRef>)> {
    (1..=5).map(|i| (format!("ke_n{i}"), (0..12).map(|j| concept("Tactic", &format!("n{i} concept {j}{suffix}"))).collect())).collect()
}

fn listed(block: &str) -> Vec<&str> {
    block.split('\n').filter(|line| line.starts_with("- ")).collect()
}

/// lists the concepts of the 5 nearest neighbours that have any, shared ones first, as `type: name` after a heading
#[test]
fn lists_the_concepts_of_the_nearest_neighbours() {
    let index = corpus();
    let shared = concept("Tactic", "Alternatives pages");
    let v = view(
        &index,
        [
            ("ke_t", vec![concept("Tactic", "Own concept")]),
            ("ke_n1", vec![]), // nearest, but nothing to offer: skipped
            ("ke_n2", vec![concept("Tool", "Ahrefs"), shared.clone()]),
            ("ke_n3", vec![shared, concept("Metric", "Conversion rate")]),
            ("ke_n4", vec![concept("Person", "Om Patel")]),
            ("ke_n5", vec![concept("Rule", "One page per competitor")]),
            ("ke_n6", vec![concept("Result", "2x signups")]),
            ("ke_n7", vec![concept("Tool", "Too far down")]), // the 6th neighbour with concepts
            ("ke_far", vec![concept("Tool", "Unrelated")]),
        ],
    );
    let near = nearest_neighbours(&*index, "ke_t", 5, 0.3, &|id| !v.concepts_of(id).is_empty());
    assert_eq!(near.iter().map(|n| n.entry_id.as_str()).collect::<Vec<_>>(), ["ke_n2", "ke_n3", "ke_n4", "ke_n5", "ke_n6"]);
    let block = neighbour_context_block("ke_t", &*v, None).unwrap();
    assert_eq!(block.split('\n').next(), Some(CONTEXT_HEADING));
    // A listed name is reused only for the same thing at the same specificity (version 1 folded a 48-hour warm-up into a listed 1-2 day one); a
    // listed concept is never extracted unmentioned.
    assert_eq!(LINK_CONTEXT_VERSION, 2);
    assert!(block.contains("Reuse a listed type and name only when the document states the same thing at the same specificity"));
    assert!(re!(r"Keep a concept of its own[^\n]*when the document states a different number, duration, quantity, tool or condition").test(&block));
    assert!(block.contains("Never reuse a listed name whose claim differs from the document's"));
    assert!(block.contains("never extract a listed concept the document does not mention."));
    assert_eq!(
        listed(&block),
        [
            "- Tactic: Alternatives pages",
            "- Tool: Ahrefs",
            "- Metric: Conversion rate",
            "- Person: Om Patel",
            "- Rule: One page per competitor",
            "- Result: 2x signups",
        ]
    );
    assert!(!block.contains("Unrelated") && !block.contains("Too far down") && !block.contains("Own concept"));
}

/// caps the list at 40 concepts, and has nothing to say without neighbours, vectors or a model
#[test]
fn caps_the_list_and_may_have_nothing_to_say() {
    let index = corpus();
    let full = view(&index, many(""));
    assert_eq!(listed(&neighbour_context_block("ke_t", &*full, None).unwrap()).len(), CONTEXT_CONCEPTS_MAX);
    assert_eq!(neighbour_context_block("ke_t", &*view(&index, Vec::<(String, _)>::new()), None), None, "no neighbour has concepts");
    assert_eq!(neighbour_context_block("ke_missing", &*full, None), None, "no vectors for the entry");
    index.limits.set(None);
    assert_eq!(neighbour_context_block("ke_t", &*full, None), None, "no model");
}

/// fits the room it is given by leaving out the lowest-ranked concepts, and is null when not one fits
#[test]
fn fits_the_room_it_is_given() {
    let v = view(&corpus(), many(" – é"));
    let block = |room: Option<usize>| neighbour_context_block("ke_t", &*v, room);
    let full = block(None).unwrap();
    assert_eq!(block(Some(knowledge_worker_text_size(&full))).as_ref(), Some(&full), "exactly its size: the whole block");
    let concept_lines = listed(&full);
    let lines: Vec<&str> = full.split('\n').collect();
    let head = lines[..lines.len() - concept_lines.len()].join("\n");
    for keep in [1, 7, CONTEXT_CONCEPTS_MAX - 1] {
        let kept = format!("{head}\n{}", concept_lines[..keep].join("\n"));
        let room = knowledge_worker_text_size(&kept);
        for r in [room, room + 1] {
            let block = block(Some(r)).unwrap();
            assert_eq!(block, kept, "room {r}: the {keep} highest-ranked concepts");
            assert!(knowledge_worker_text_size(&block) <= r);
        }
        let fewer = block(Some(room - 1));
        assert_eq!(fewer.map_or(0, |fewer| listed(&fewer).len()), keep - 1, "one byte less: one concept fewer (none: no block)");
    }
    assert_eq!(block(Some(knowledge_worker_text_size(&head) + 2)), None, "the heading alone is no block");
    assert_eq!(block(Some(0)), None);
}

/// A store of mirror files: what a locator reads.
struct Mirrors {
    dir: TempDir,
    metas: RefCell<Vec<Rc<KnowledgeEntryMeta>>>,
    reads: Cell<usize>,
}
impl Mirrors {
    fn new() -> Rc<Self> {
        Rc::new(Self { dir: temp_dir("orq-context-"), metas: RefCell::default(), reads: Cell::new(0) })
    }
    fn put(&self, id: &str, text: &str) {
        self.dir.write(&format!("{id}.md"), text);
        let mut metas = self.metas.borrow_mut();
        if !metas.iter().any(|meta| meta.id == id) {
            metas.push(Rc::new(KnowledgeEntryMeta { id: id.into(), ..Default::default() }));
        }
    }
}
impl KnowledgeEntryMirror for Mirrors {
    fn list_meta(&self) -> Rc<[Rc<KnowledgeEntryMeta>]> {
        self.reads.set(self.reads.get() + 1);
        self.metas.borrow().clone().into()
    }
    fn mykg_input_dir(&self) -> &str {
        self.dir.path()
    }
}

fn prompt(document: &str) -> String {
    format!("SCHEMA\n======\n- Tactic\n\nNODES ALREADY EXTRACTED\n========================\n\nDOCUMENT\n========\n{document}")
}

/// A mirror longer than a chunk: numbered paragraphs, so every slice of it is unique.
fn long_mirror(tag: &str) -> String {
    let paragraphs: Vec<String> = (0..300).map(|i| format!("Paragraph {i} of {tag} says the warm-up takes {i} days.")).collect();
    format!("Author: A\n\n# Long {tag}\n\n{}\n", paragraphs.join("\n\n"))
}

/// Asserts which entry a document is found in.
async fn assert_owner(locator: &EntryDocumentLocator, document: &str, owner: Option<&str>, why: &str) {
    assert_eq!(locator.entry_of(&prompt(document)).await.as_deref(), owner, "{why}");
}

/// finds the entry by its whole mirror text, or by myKG's chunk windows of a long one; null when none or ambiguous
#[rt::test]
async fn finds_the_entry_a_document_is_of() {
    let store = Mirrors::new();
    let long = long_mirror("one");
    assert!(long.len() > 4 * WINDOW_MIN_CHARS);
    store.put("ke_a", "Author: A\n\n# Short\n\nOne line.\n");
    store.put("ke_long", &long);
    store.put("ke_dup1", "Same text in two entries.\n");
    store.put("ke_dup2", "Same text in two entries.\n");
    let locator = EntryDocumentLocator::new(store.clone());
    let short = "Author: A\n\n# Short\n\nOne line.";
    assert_owner(&locator, short, Some("ke_a"), "myKG strips the trailing newline").await;
    let retry = format!("Previous attempt had errors:\n- x\n\n{}", prompt(short));
    assert_eq!(locator.entry_of(&retry).await.as_deref(), Some("ke_a"), "a retry prompt");
    let at = |n: usize| long.find(&format!("Paragraph {n} of")).unwrap();
    // The first window starts at the mirror's start; a middle one anywhere; the last ends at its end.
    assert_owner(&locator, &long[..WINDOW_MIN_CHARS + 500], Some("ke_long"), "the first window").await;
    assert_owner(&locator, &long[at(100) + 7..at(100) + 7 + WINDOW_MIN_CHARS + 10], Some("ke_long"), "a middle window, cut mid-word").await;
    assert_owner(&locator, &long[at(290)..], Some("ke_long"), "the last window, shorter than a full one").await;
    // Two windows of one batch: joined by a blank line, the second starting inside the first.
    let first = &long[..at(80)];
    let second = &long[at(70) + 3..at(150)];
    assert_owner(&locator, &format!("{first}\n\n{second}"), Some("ke_long"), "two overlapping windows in one batch").await;
    let apart = format!("{first}\n\n{}", &long[at(90)..at(170)]);
    assert_owner(&locator, &apart, None, "windows that do not overlap are not myKG's").await;
    // A window cut inside a character carries a replacement character at its edges.
    assert_owner(&locator, &format!("\u{fffd}{}\u{fffd}", &long[at(120) + 1..at(200)]), Some("ke_long"), "cut inside a character").await;
    let mid_paragraph = format!("{}\u{fffd}", &long[..at(100) + 20]);
    assert_owner(&locator, &mid_paragraph, Some("ke_long"), "cut inside a character in the middle of a paragraph").await;
    // Not a window: shorter than a full one, neither the mirror's start nor its end.
    assert_owner(&locator, &long[at(150)..at(150) + 600], None, "a quote, not a window").await;
    assert_owner(&locator, &long[at(10)..at(60)].replacen("says", "said", 1), None, "a window must match whole").await;
    assert_owner(&locator, "Same text in two entries.", None, "ambiguous").await;
    assert_owner(&locator, "Nobody wrote this.", None, "no entry").await;
    assert_eq!(locator.entry_of("CORPUS without a document").await, None);
    assert_eq!(document_of(&prompt("x")), Some("x"));
}

/// an entry quoted whole inside a long one is still its own; windows two entries share are ambiguous
#[rt::test]
async fn a_quoted_entry_is_still_its_own() {
    let store = Mirrors::new();
    let long = long_mirror("two");
    let at = |n: usize| long.find(&format!("Paragraph {n} of")).unwrap();
    let quoted = long[at(40)..at(42)].trim();
    store.put("ke_long", &long);
    store.put("ke_quote", &format!("{quoted}\n"));
    store.put("ke_copy", &long[..at(200)]);
    let locator = EntryDocumentLocator::new(store.clone());
    assert_owner(&locator, quoted, Some("ke_quote"), "its whole mirror first").await;
    assert_owner(&locator, &long[..WINDOW_MIN_CHARS + 100], None, "the first window of either").await;
    assert_owner(&locator, &long[at(250)..], Some("ke_long"), "only the longer one has it").await;
}

/// reads the mirrors once, and again at most once on a miss
#[rt::test]
async fn reads_the_mirrors_once_and_again_on_a_miss() {
    let store = Mirrors::new();
    store.put("ke_a", "First entry.\n");
    let locator = EntryDocumentLocator::new(store.clone());
    assert_owner(&locator, "First entry.", Some("ke_a"), "first").await;
    assert_owner(&locator, "First entry.", Some("ke_a"), "again").await;
    assert_eq!(store.reads.get(), 1);
    // Saved after the mirrors were read: found on the first miss, which reads them again.
    store.put("ke_new", "A brand new entry.\n");
    assert_owner(&locator, "A brand new entry.", Some("ke_new"), "saved since").await;
    assert_eq!(store.reads.get(), 2);
    store.put("ke_newer", "Another one.\n");
    assert_owner(&locator, "Another one.", None, "no second reload in the run").await;
    assert_owner(&locator, "Nobody wrote this.", None, "no entry").await;
    assert_eq!(store.reads.get(), 2);
}

fn task(id: &str, step: &str, document: &str) -> Rc<InboxTaskEnvelope> {
    Rc::new(InboxTaskEnvelope {
        task_id: id.into(),
        step: step.into(),
        context_label: format!("{step} chunk 1"),
        system: "S".into(),
        user: prompt(document),
        max_tokens: 1,
        timeout_seconds: 0,
        created_at: String::new(),
    })
}

/// the run's provider gives Pass 2 tasks their entry's block, other steps none
#[rt::test]
async fn only_pass_2_tasks_get_a_block() {
    let store = Mirrors::new();
    store.put("ke_t", "Target text.");
    let provider = link_context_provider(store, view(&corpus(), [("ke_n1", vec![concept("Tactic", "Alternatives pages")])]), None);
    let answer = async |step: &str, document: &str| provider(task(&format!("{step} {document}"), step, document), usize::MAX).await.unwrap();
    assert!(answer("pass2", "Target text.").await.unwrap().contains("- Tactic: Alternatives pages"));
    assert_eq!(answer("pass1", "Target text.").await, None);
    assert_eq!(answer("normalize_names", "Target text.").await, None);
    assert_eq!(answer("pass2", "Unknown text.").await, None);
}

/// computes a task's block once, whatever how often the task is handed out
#[rt::test]
async fn a_tasks_block_is_computed_once() {
    let store = Mirrors::new();
    store.put("ke_t", "Target text.");
    let v = view(&corpus(), [("ke_n1", vec![concept("Tactic", "Alternatives pages")])]);
    let provider = link_context_provider(store, v.clone(), None);
    let task = task("t1", "pass2", "Target text.");
    let first = provider(task.clone(), usize::MAX).await.unwrap();
    assert!(first.is_some());
    let once = v.reads.get();
    assert!(once > 0);
    assert_eq!(provider(task.clone(), usize::MAX).await.unwrap(), first);
    assert_eq!(provider(Rc::new((*task).clone()), usize::MAX).await.unwrap(), first);
    assert_eq!(v.reads.get(), once, "the block is not computed again");
}

/// records an entry as shown context only for a block it answers: a block fitted to the room counts, none for no room or a room nothing fits
#[rt::test]
async fn records_only_the_entries_a_block_was_answered_for() {
    let store = Mirrors::new();
    let index = corpus();
    for id in ["ke_a", "ke_b", "ke_c", "ke_d"] {
        store.put(id, &format!("Text of {id}."));
        index.set(id, [axis(DIMS, 0)]);
    }
    let shown: Rc<RefCell<Vec<String>>> = Rc::default();
    let on_context: Rc<dyn Fn(&str)> = {
        let shown = shown.clone();
        Rc::new(move |entry_id| shown.borrow_mut().push(entry_id.to_owned()))
    };
    let provider = link_context_provider(store, view(&index, many("")), Some(on_context));
    let answer = async |id: &str, room: usize| provider(task(&format!("t-{id}"), "pass2", &format!("Text of {id}.")), room).await.unwrap();
    let whole = answer("ke_a", usize::MAX).await.unwrap();
    assert_eq!(listed(&whole).len(), CONTEXT_CONCEPTS_MAX, "no room given: the whole block");
    let fitted = answer("ke_b", 1_200).await.unwrap();
    assert!(knowledge_worker_text_size(&fitted) <= 1_200 && listed(&fitted).len() < CONTEXT_CONCEPTS_MAX, "shortened to the room");
    assert_eq!(answer("ke_c", 0).await, None, "no room: no block");
    assert_eq!(answer("ke_d", 100).await, None, "a room the heading does not fit: no block");
    assert_eq!(*shown.borrow(), ["ke_a", "ke_b"], "only the entries a block was answered for");
}
