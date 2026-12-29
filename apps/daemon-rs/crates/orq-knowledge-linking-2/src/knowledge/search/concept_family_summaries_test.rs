//! Port of apps/daemon/src/knowledge/search/concept-family-summaries.test.ts
use super::test_kit::*;
use crate::knowledge::linking::fixtures::tiktok_guides::LONG_GUIDE;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{KnowledgeConceptFamily, KnowledgeConceptRef, KnowledgeEntryMeta};
use orq_config_3::config_pkg::KNOWLEDGE_CONCEPT_FAMILIES_VERSION;
use orq_knowledge_linking_1::knowledge::ports::{KnowledgeRoundTask, KnowledgeRoundTaskOptions, KnowledgeRoundTaskSource};
use orq_knowledge_search_1::knowledge::search::concept_families::{
    ConceptFamily, KnowledgeConceptFamiliesPort, KnowledgeConceptFamilyLookup, concept_family_id,
};
use orq_knowledge_search_1::knowledge::search::graph::{GraphConcept, KnowledgeGraph};
use orq_knowledge_search_2::knowledge::search::similarity::KnowledgeSimilarityStore;
use orq_knowledge_search_3::knowledge::search::concept_family_summaries::{
    FAMILY_FALLBACK_NAME, FAMILY_SUMMARY_STEP, FAMILY_SUMMARY_SYSTEM, FamilySummaryEntry, KnowledgeConceptFamilySummaries,
    KnowledgeConceptFamilySummariesOptions, family_summary_input, parse_family_summary_answer, validate_family_summary_answer,
};
use orq_knowledge_search_3::knowledge::search::concept_summaries::ATTRIBUTED_NOTE;
use orq_knowledge_search_3::knowledge::search::test_fakes::{FakeStore, load_graph, silent_logger};
use rt::testing::{TempDir, temp_dir};
use rt::{fs, json, re, str16};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;

const TIKTOK: &str = "kc_tiktoktikt";
const SEO: &str = "kc_seoseoseos";
const JASON: &str = "ke_jasonjasonj1";
const YANME: &str = "ke_yanmeyanmey1";
const EVGENIY: &str = "ke_evgeniyevge1";
const EMA: &str = "ke_emaemaemaem1";
const ALEX: &str = "ke_alexalexale1";
const SYNTH: &str = "ke_synthsynths1";
const ERIKAS: &str = "ke_erikaserika1";

const MEMBERS: [&str; 5] = ["tactic-warm-48", "tactic-warm-3", "tactic-warm-35", "tactic-warm-57", "tactic-tiktok-warmup"];

/// The families a test sets.
#[derive(Default)]
struct Families(RefCell<Rc<[Rc<ConceptFamily>]>>);
impl Families {
    fn set(&self, families: &[&[&str]]) {
        self.0.replace(families.iter().map(|concepts| family_of(concepts)).collect());
    }
}
impl KnowledgeConceptFamilyLookup for Families {
    fn family_of(&self, concept_id: &str) -> Option<Rc<[String]>> {
        self.family(concept_id).map(|family| family.concepts.clone())
    }
    fn revision(&self) -> i64 {
        0
    }
}
impl KnowledgeConceptFamiliesPort for Families {
    fn families(&self) -> Rc<[Rc<ConceptFamily>]> {
        self.0.borrow().clone()
    }
    fn family(&self, concept_id: &str) -> Option<Rc<ConceptFamily>> {
        self.0.borrow().iter().find(|family| family.concepts.iter().any(|id| id == concept_id)).cloned()
    }
}
fn family_of(concepts: &[&str]) -> Rc<ConceptFamily> {
    let concepts: Rc<[String]> = concepts.iter().map(|id| (*id).to_owned()).collect();
    Rc::new(ConceptFamily { id: concept_family_id("Tactic", &concepts), r#type: "Tactic".into(), concepts, entry_ids: Rc::default() })
}
fn family_id(concepts: &[&str]) -> String {
    family_of(concepts).id.clone()
}

struct Fixture {
    dir: TempDir,
    store: Rc<FakeStore>,
    graph: Rc<KnowledgeGraph>,
    families: Rc<Families>,
    path: String,
}
/// Ema's guide.
fn put_ema(store: &FakeStore, body: &str, collection: &str) {
    store.put(EMA, body, &[collection], by(Some("US TikTok from Italy"), Some("Emanuele Totaro"), None, "post"), true);
}
const EMA_BODY: &str = "Warm up the TikTok account for 5-7 days.";
fn put_alex(store: &FakeStore, body: &str) {
    store.put(ALEX, body, &[TIKTOK], by(Some("US TikTok in 10 steps"), Some("Alex Nguyen"), None, "post"), true);
}
async fn fixture() -> Fixture {
    let dir = temp_dir("kg-families-");
    let store = FakeStore::new();
    store.collection(TIKTOK, "TikTok");
    store.collection(SEO, "SEO");
    let put = |id: &str, body: &str, title: &str, author: &str, handle: Option<&str>, kind: &str| {
        store.put(id, body, &[TIKTOK], by(Some(title), Some(author), handle, kind), true);
    };
    put(JASON, &LONG_GUIDE.body, LONG_GUIDE.title, "jason", Some("jasonugc"), "post");
    put(YANME, "Warm up each account for 3 days before the first post.", "$300 app start", "yanme", Some("wbyanme"), "post");
    put(EVGENIY, "3-5 days of warming up, then post.", "My TikTok setup", "Evgeniy Mikholap", None, "post");
    put_ema(&store, EMA_BODY, TIKTOK);
    put_alex(&store, "Warm up the account: scroll the For You page, then post the first video after 1–2 days.");
    let survey = "Guides disagree on warm-up: 48h, 1–2, 3, 3–5 and 5–7 days.";
    put(SYNTH, survey, "US TikTok setup across guides", "Claude (research)", None, "synthesis");
    put(ERIKAS, "Swipe TikToks 15-30 minutes a day with an occasional like.", "Erikas's guide", "Erikas", None, "post");
    let graph = graph_over(&store);
    let nodes = [
        concept("tactic-warm-48", "Warm up the account for 48 hours before posting", &[JASON], "Tactic"),
        concept("tactic-warm-3", "Warm up each account for 3 days", &[YANME], "Tactic"),
        concept("tactic-warm-35", "3-5 days of warming up", &[EVGENIY], "Tactic"),
        concept("tactic-warm-57", "Warm up the TikTok account for 5-7 days", &[EMA], "Tactic"),
        concept("tactic-tiktok-warmup", "TikTok account warm-up", &[ALEX, SYNTH], "Tactic"),
        concept("tactic-warm-swipe", "Swipe 15-30 min a day", &[ERIKAS], "Tactic"),
    ];
    load_graph(&graph, &nodes, &[]).await.unwrap();
    let families = Rc::new(Families::default());
    families.set(&[&MEMBERS]);
    let path = dir.join("concept-families.json");
    Fixture { dir, store, graph, families, path }
}
impl Fixture {
    fn options(&self) -> KnowledgeConceptFamilySummariesOptions {
        let graph = self.graph.clone();
        KnowledgeConceptFamilySummariesOptions {
            path: self.path.clone(),
            families: self.families.clone(),
            concepts: Rc::new(move || graph.current_concepts()),
            meta: meta_of(&self.store),
            body: body_of(&self.store),
            attributed: None,
            on_families_change: None,
            limit: None,
            now: Some(fixed_now()),
            logger: Some(silent_logger()),
        }
    }
    async fn loaded(&self) -> Rc<KnowledgeConceptFamilySummaries> {
        let summaries = KnowledgeConceptFamilySummaries::new(self.options());
        summaries.load().await;
        summaries
    }
    /// Moves entries to a collection, everything else kept.
    fn file_under(&self, ids: &[&str], collection: &str) {
        for id in ids {
            let entry = self.store.entries.borrow()[*id].clone();
            let meta = KnowledgeEntryMeta { collections: vec![collection.into()], ..entry.meta };
            self.store.put(id, &entry.body, &[collection], |extra| *extra = meta, true);
        }
    }
}

async fn tasks(summaries: &KnowledgeConceptFamilySummaries) -> Vec<KnowledgeRoundTask> {
    summaries.tasks(KnowledgeRoundTaskOptions::default()).await.unwrap()
}

fn claim_of(id: &str) -> &'static str {
    match id {
        JASON => "Warm up for 48 hours before the first post.",
        YANME => "Warm up each account for 3 days.",
        EVGENIY => "Warm up for 3–5 days.",
        EMA => "Warm up for 5–7 days.",
        ALEX => "Post the first video after 1–2 days of scrolling.",
        SYNTH => "Reports that guides disagree: 48 hours to 7 days.",
        _ => "Swipe 15–30 minutes a day.",
    }
}
const NAME: &str = "Warm-up length before the first post";
const TEXT: &str = "How long a new account is used like a real user's before it posts.";
/// Answers a task: the question, a neutral text and every entry's own answer.
fn warmup_answer(task: &KnowledgeRoundTask) -> String {
    let positions: Vec<Value> = listed(task, "inputs").iter().map(|id| json!({ "entryId": id, "claim": claim_of(id) })).collect();
    json::stringify(&json!({ "name": NAME, "text": TEXT, "positions": positions }))
}

/// the task: the family's members and every member's entries, each with the members it backs; surveys last; bounded
#[rt::test]
async fn the_task_shows_the_members_and_their_entries() {
    let f = fixture().await;
    let task = tasks(&*f.loaded().await).await.remove(0);
    let user = &task.user;
    assert_eq!(task.label, format!("{FAMILY_SUMMARY_STEP} {}", family_id(&MEMBERS)));
    assert_eq!(task.system, FAMILY_SUMMARY_SYSTEM);
    let head = [
        "FAMILY",
        "======",
        "Type: Tactic",
        "Concepts (5), each one way of answering the question:",
        "- Warm up the account for 48 hours before posting",
        "- Warm up each account for 3 days",
        "- 3-5 days of warming up",
        "- Warm up the TikTok account for 5-7 days",
        "- TikTok account warm-up",
        "",
        "ENTRIES (6)",
    ];
    assert!(user.starts_with(&head.join("\n")), "{user}");
    let order = entries_shown(&task);
    assert_eq!(order.len(), 6);
    assert_eq!(order.last(), Some(&SYNTH), "the survey last");
    assert_eq!(listed(&task, "inputs"), order);
    assert!(user.contains(&format!(
        "ENTRY {YANME}\nTitle: $300 app start\nBy: yanme @wbyanme\nKind: post\nBacks: Warm up each account for 3 days\nText:\nWarm up each account for 3 days before the first post."
    )));
    assert!(user.contains(&format!(
        "ENTRY {SYNTH}\nTitle: US TikTok setup across guides\nBy: Claude (research)\nKind: synthesis\nBacks: TikTok account warm-up\n"
    )));
    // The long guide: excerpted.
    let guide = str16::len(entry_shown(&task, JASON));
    assert!(guide < 2_000, "excerpted ({guide} chars)");
    let entry = FamilySummaryEntry { id: "ke_0".into(), text: "x".into(), ..Default::default() };
    let bare = family_summary_input("Tactic", &["a b c".to_owned(), "d e f".to_owned()], &[entry]);
    assert!(bare.contains("Title: (untitled)\nBy: unknown\nKind: note\nText:"));
    // Fourteen entries behind the family: twelve are shown, each member's own among them.
    let extra: Vec<String> = (0..8).map(|i| format!("ke_extraextra{i}a")).collect();
    for id in &extra {
        f.store.put(id, "TikTok account warm-up: scroll first.", &[TIKTOK], by(Some("Another guide"), Some("Someone"), None, "post"), true);
    }
    let backed = |concept: &Rc<GraphConcept>| {
        let mut concept = GraphConcept::clone(concept);
        if concept.id() == "tactic-tiktok-warmup" {
            concept.entry_ids.extend(extra.iter().cloned());
        }
        Rc::new(concept)
    };
    let concepts: Rc<[Rc<GraphConcept>]> = f.graph.current_concepts().iter().map(backed).collect();
    let options = KnowledgeConceptFamilySummariesOptions { concepts: Rc::new(move || concepts.clone()), ..f.options() };
    let many = tasks(&*KnowledgeConceptFamilySummaries::new(options)).await.remove(0);
    let inputs = listed(&many, "inputs");
    assert_eq!(inputs.len(), 12);
    assert!(many.user.contains("ENTRIES (12)"));
    for id in [JASON, YANME, EVGENIY, EMA] {
        assert!(inputs.iter().any(|input| input == id), "{id}");
    }
}

/// the task reads an author's own entry attributed to a member, saying so
#[rt::test]
async fn the_task_reads_an_attributed_entry() {
    let f = fixture().await;
    let attributed = || IndexMap::from([("tactic-warm-3".to_owned(), vec![attribution(ERIKAS, "person-erikas", SYNTH)])]);
    let options = KnowledgeConceptFamilySummariesOptions { attributed: Some(Rc::new(attributed)), ..f.options() };
    let summaries = KnowledgeConceptFamilySummaries::new(options);
    summaries.load().await;
    let task = tasks(&summaries).await.remove(0);
    assert!(listed(&task, "inputs").iter().any(|id| id == ERIKAS));
    assert_eq!(listed(&task, "attributed"), [ERIKAS]);
    let shown = format!(
        "ENTRY {ERIKAS}\nTitle: Erikas's guide\nBy: Erikas\nKind: post\nBacks: Warm up each account for 3 days\n{ATTRIBUTED_NOTE}\nText:"
    );
    assert!(task.user.contains(&shown), "{}", task.user);
    assert_eq!(member_ids(&task), sorted([ALEX, EMA, ERIKAS, EVGENIY, JASON, SYNTH, YANME]));
}

/// answers: exactly {name, text, positions}; a 3–8 word question with no answer's numbers; bounded; entry ids of the input, once
#[test]
fn an_answer_is_validated() {
    let owned = |items: &[&str]| items.iter().map(|item| (*item).to_owned()).collect::<Vec<_>>();
    let ids = owned(&[JASON, YANME]);
    let names = owned(&["Warm up the account for 48 hours before posting", "Warm up each account for 3 days"]);
    let claim = json!({ "entryId": JASON, "claim": "48 hours." });
    let ok = json!({ "name": NAME, "text": "How long a new account is used normally before posting.", "positions": [claim] });
    let with = |key: &str, value: Value| {
        let mut answer = ok.clone();
        answer[key] = value;
        answer
    };
    let refused = |answer: Value, names: &[String], reason: &str| {
        let error = validate_family_summary_answer(&answer, &ids, names).unwrap();
        assert!(error.contains(reason), "{error}");
    };
    assert_eq!(validate_family_summary_answer(&ok, &ids, &names), None);
    assert_eq!(validate_family_summary_answer(&with("positions", json!([])), &ids, &names), None);
    refused(json!([]), &[], "JSON object");
    refused(with("note", json!(1)), &[], r#"only "name", "text" and "positions""#);
    refused(with("name", json!("Warm-up")), &[], "3 to 8 words");
    refused(with("name", json!("How long to warm up a brand new TikTok account before posting")), &[], "3 to 8 words");
    refused(with("name", json!("Warm up for 48 hours")), &names, r#""name" must not carry an entry's numbers (48)"#);
    refused(with("text", json!("Between 48 hours and 7 days.")), &names, r#""text" must not carry an entry's numbers (48, 7)"#);
    let guidelines = owned(&["Guideline 4.3(a)", "Guideline 4.3(b)"]);
    let asks = with("text", json!("What Guideline 4.3 asks."));
    assert_eq!(validate_family_summary_answer(&asks, &ids, &guidelines), None, "a number every member name has");
    refused(with("positions", json!([{ "entryId": "ke_other", "claim": "x" }])), &[], "one of the entry ids given");
    refused(with("positions", json!([claim, claim])), &[], "twice");
    assert_eq!(parse_family_summary_answer("not json", &ids, &[]), None);
    let spaced = with("name", json!("  Warm-up length before  the first post. "));
    let parsed = parse_family_summary_answer(&json::stringify(&spaced), &ids, &names).unwrap();
    assert_eq!(parsed.name, NAME);
    assert_eq!(parsed.text, ok["text"].as_str().unwrap());
    assert_eq!(json::to_value(&parsed.positions), ok["positions"]);
}

/// persistence: one record per family with its members and entries; asked again when an entry or the members change; a changed family's record replaces the
/// old
#[rt::test]
async fn a_family_is_asked_again_when_it_changes() {
    let f = fixture().await;
    let summaries = f.loaded().await;
    let task = tasks(&summaries).await.remove(0);
    summaries.record(&task.payload, &warmup_answer(&task)).await.unwrap();
    summaries.record(&task.payload, "not json").await.unwrap(); // ignored
    summaries.record(&json!({ "nonsense": true }), &warmup_answer(&task)).await.unwrap(); // ignored
    let file = read_file(&f.path).await;
    assert_eq!(file["version"], KNOWLEDGE_CONCEPT_FAMILIES_VERSION);
    let kept = file["families"].as_array().unwrap();
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0]["familyId"], json!(family_id(&MEMBERS)));
    assert_eq!(kept[0]["concepts"], json!(MEMBERS));
    assert_eq!(kept[0]["name"], NAME);
    assert_eq!(kept[0]["positions"].as_array().unwrap().len(), 6);
    assert_eq!(summaries.due(), [], "written: not due");
    let again = f.loaded().await;
    assert_eq!(again.due(), []);
    // An entry edited: due again.
    put_ema(&f.store, "Warm up the TikTok account for a week.", TIKTOK);
    assert_eq!(again.due().len(), 1);
    put_ema(&f.store, EMA_BODY, TIKTOK);
    assert_eq!(again.due(), [], "the same content again: the same hash");
    // A member joins (the family keeps its id: its first member stays): due, and its record replaces the old one.
    let grown = [&MEMBERS[..], &["tactic-warm-swipe"]].concat();
    f.families.set(&[&grown]);
    assert_eq!(family_id(&grown), family_id(&MEMBERS));
    assert_eq!(again.due().iter().map(|due| due.concepts.len()).collect::<Vec<_>>(), [6]);
    // Another family that took a member is written: the old record goes too.
    f.families.set(&[&["tactic-warm-swipe", "tactic-warm-3"]]);
    let other = tasks(&again).await.remove(0);
    let answer = json!({ "name": "Daily scrolling during the warm-up", "text": "How much to scroll.", "positions": [] });
    again.record(&other.payload, &json::stringify(&answer)).await.unwrap();
    let after = read_file(&f.path).await;
    let concepts: Vec<_> = after["families"].as_array().unwrap().iter().map(|family| family["concepts"].clone()).collect();
    assert_eq!(concepts, [json!(["tactic-warm-swipe", "tactic-warm-3"])]);

    fs::write_file(&f.path, "{ nope").await.unwrap();
    let broken = f.loaded().await;
    assert_eq!(broken.due().len(), 1);
    assert!(moved_aside(&f.dir, "concept-families.json").await);
}

/// a newer build's file is read but never written; rounds that gave up on a family skip to the next
#[rt::test]
async fn a_newer_file_is_never_written_and_a_given_up_family_is_skipped() {
    let f = fixture().await;
    let task = tasks(&*f.loaded().await).await.remove(0);
    let written = json::stringify(&json!({ "version": KNOWLEDGE_CONCEPT_FAMILIES_VERSION + 1, "families": [] }));
    fs::write_file(&f.path, &written).await.unwrap();
    let newer = f.loaded().await;
    assert_eq!(tasks(&newer).await.len(), 0);
    newer.record(&task.payload, &warmup_answer(&task)).await.unwrap();
    assert_eq!(fs::read_file_to_string(&f.path).await.unwrap(), written);
    fs::rm(&f.path, fs::RmOptions::default()).await.unwrap();
    let both = [&MEMBERS[..3], &MEMBERS[3..]];
    f.families.set(&both);
    let summaries = KnowledgeConceptFamilySummaries::new(KnowledgeConceptFamilySummariesOptions { limit: Some(1), ..f.options() });
    summaries.load().await;
    let first = tasks(&summaries).await.remove(0).label;
    let given_up = first.clone();
    let skip = KnowledgeRoundTaskOptions { skip: Some(Rc::new(move |task| task.label == given_up)) };
    let next = summaries.tasks(skip).await.unwrap().remove(0).label;
    let named = both.map(|concepts| format!("{FAMILY_SUMMARY_STEP} {}", family_id(concepts)));
    assert_eq!(sorted([&*first, &*next]), sorted([&*named[0], &*named[1]]));
}

/// a file that is there but cannot be read is not written over
#[rt::test]
async fn a_file_that_cannot_be_read_is_not_written_over() {
    let f = fixture().await;
    let task = tasks(&*f.loaded().await).await.remove(0);
    // A link to itself: reading it fails (ELOOP) whoever runs the test, renaming a file over it does not.
    fs::symlink(&f.path, &f.path).await.unwrap();
    let logger = silent_logger();
    let summaries = KnowledgeConceptFamilySummaries::new(KnowledgeConceptFamilySummariesOptions { logger: Some(logger.clone()), ..f.options() });
    summaries.load().await;
    let lines = logger.lines.borrow().clone();
    assert_eq!(lines.len(), 1);
    assert!(re!(r"concept-families\.json could not be read.*ELOOP").test(&lines[0]), "{lines:?}");
    assert!(tasks(&summaries).await.is_empty(), "nothing asked");
    summaries.record(&task.payload, &warmup_answer(&task)).await.unwrap();
    assert_eq!(fs::sync::readlink(&f.path).unwrap(), f.path);
}

/// visibility: the family on every member's detail; its name and summary only for a caller who can see every entry, members only those it can see; never a
/// leak
#[rt::test]
async fn a_family_is_served_as_far_as_the_caller_sees_its_entries() {
    let f = fixture().await;
    let summaries = f.loaded().await;
    let task = tasks(&summaries).await.remove(0);
    summaries.record(&task.payload, &warmup_answer(&task)).await.unwrap();
    let index = temp_dir("kg-families-index-");
    let search = search_over(&f.store, &f.graph, &index).await;
    search.connect_concept_families(Some(summaries));
    let family = async |id: &str| detail(&search, id).await.family;

    for id in MEMBERS {
        let family = family(id).await.unwrap();
        assert_eq!(family.name, NAME, "{id}");
        assert_eq!(family.concepts.iter().map(|c| &*c.id).collect::<Vec<_>>(), MEMBERS);
    }
    let all = family("tactic-warm-3").await.unwrap();
    assert_eq!(all.id, family_id(&MEMBERS));
    let summary = all.summary.unwrap();
    assert_eq!(summary.text, TEXT);
    // The position of the entry behind the concept read first (yanme's), then the others as written.
    let inputs = listed(&task, "inputs");
    let others = |own: &[&str]| inputs.iter().map(String::as_str).filter(|id| !own.contains(id)).collect::<Vec<_>>();
    let expected = [vec![YANME], others(&[YANME])].concat();
    let expected: Vec<_> =
        expected.into_iter().map(|id| (id.to_owned(), f.store.get_meta(id).unwrap().author.clone(), claim_of(id).to_owned())).collect();
    assert_eq!(summary.positions.into_iter().map(|p| (p.entry_id, p.author, p.claim)).collect::<Vec<_>>(), expected);
    // On every member: its own entries' positions first (Alex's and the synthesis's on the shared warm-up concept).
    let behind: [(&str, &[&str]); 5] = [
        ("tactic-warm-48", &[JASON]),
        ("tactic-warm-3", &[YANME]),
        ("tactic-warm-35", &[EVGENIY]),
        ("tactic-warm-57", &[EMA]),
        ("tactic-tiktok-warmup", &[ALEX, SYNTH]),
    ];
    for (id, own) in behind {
        let positions: Vec<_> = family(id).await.unwrap().summary.unwrap().positions.into_iter().map(|p| p.entry_id).collect();
        assert_eq!(positions.len(), inputs.len(), "{id}");
        assert_eq!(sorted(&positions[..own.len()]), sorted(own), "{id}");
        assert_eq!(positions[own.len()..], others(own), "{id}");
    }
    assert_eq!(family("tactic-warm-swipe").await, None, "no family");

    // Ema's guide moves to SEO: a TikTok-only caller cannot see her concept, nor one entry the family was written from.
    put_ema(&f.store, EMA_BODY, SEO);
    let scoped = seen_from(&search, "tactic-warm-3", TIKTOK).await.unwrap();
    let concepts = f.graph.current_concepts();
    let name = |id: &str| concepts.iter().find(|c| c.concept.concept_ref.id == id).unwrap().concept.concept_ref.name.clone();
    let visible = MEMBERS.into_iter().filter(|id| *id != "tactic-warm-57");
    let expected = KnowledgeConceptFamily {
        id: family_id(&MEMBERS),
        name: FAMILY_FALLBACK_NAME.into(),
        concepts: visible.map(|id| KnowledgeConceptRef { id: id.into(), name: name(id), r#type: "Tactic".into() }).collect(),
        summary: None,
    };
    assert_eq!(scoped.family, Some(expected));
    let text = json::stringify(&scoped);
    for leak in ["Warm-up length", "like a real user", "5–7 days", "Warm up the TikTok account for 5-7 days"] {
        assert!(!text.contains(leak), "{leak}");
    }
    assert!(seen_from(&search, "tactic-warm-57", TIKTOK).await.is_none(), "her concept is hidden whole");
    // Only one member visible: no family at all.
    f.file_under(&[JASON, YANME, EVGENIY, SYNTH], SEO);
    assert_eq!(seen_from(&search, "tactic-tiktok-warmup", TIKTOK).await.unwrap().family, None);

    // Everything visible again, but Alex's post edited since: its position is left out, the rest served.
    f.file_under(&[JASON, YANME, EVGENIY, SYNTH, EMA], TIKTOK);
    put_alex(&f.store, "Warm up for a week.");
    let edited = family("tactic-warm-48").await.unwrap();
    assert_eq!(edited.name, NAME);
    let positions = edited.summary.unwrap().positions;
    assert!(!positions.iter().any(|p| p.entry_id == ALEX));
    assert_eq!(positions.len(), 5);
    // The family changed (a member left): its record was written for other members. The fallback, until written again.
    f.families.set(&[&MEMBERS[..4]]);
    let changed = family("tactic-warm-48").await.unwrap();
    assert_eq!(changed.name, FAMILY_FALLBACK_NAME);
    assert_eq!(changed.summary, None);
    search.stop().await;
}
