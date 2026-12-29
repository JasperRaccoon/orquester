//! Port of apps/daemon/src/knowledge/search/concept-summaries.test.ts
use super::test_kit::*;
use crate::knowledge::linking::fixtures::tiktok_guides::{GMAIL_PASSAGE, LONG_GUIDE};
use indexmap::IndexMap;
use orq_api_5::api_pkg::{KnowledgeConceptPosition, KnowledgeConceptSummary};
use orq_config_3::config_pkg::KNOWLEDGE_CONCEPT_SUMMARIES_VERSION;
use orq_knowledge_linking_1::knowledge::ports::{KnowledgeRoundTask, KnowledgeRoundTaskOptions, KnowledgeRoundTaskSource};
use orq_knowledge_search_1::knowledge::search::graph::{ConceptMergeOverlay, KnowledgeGraph};
use orq_knowledge_search_3::knowledge::search::concept_summaries::{
    ATTRIBUTED_NOTE, CONCEPT_SUMMARY_CLAIM_MAX, CONCEPT_SUMMARY_MAX_ENTRIES, CONCEPT_SUMMARY_STEP, CONCEPT_SUMMARY_SYSTEM, CONCEPT_SUMMARY_TEXT_MAX,
    ConceptSummaryConcept, ConceptSummaryEntry, KnowledgeConceptSummaries, KnowledgeConceptSummariesOptions, concept_summary_input,
    parse_concept_summary_answer, validate_concept_summary_answer,
};
use orq_knowledge_search_3::knowledge::search::test_fakes::{FakeStore, edge, load_graph, node, silent_logger};
use rt::testing::{TempDir, read_json, temp_dir};
use rt::{fs, json, re, str16};
use serde_json::{Value, json};
use std::rc::Rc;

const TIKTOK: &str = "kc_tiktoktikt";
const SEO: &str = "kc_seoseoseos";
const ALEX: &str = "ke_alexalexale1";
const JASON: &str = "ke_jasonjasonj1";
const DAN: &str = "ke_dandandanda1";
const SYNTH: &str = "ke_synthsynths1";
const SEO_POST: &str = "ke_seoseoseoso1";
const WARMUP: &str = "tactic-tiktok-account-warmup";
const DAN_BODY: &str = "Account warm-up: 3–5 days of scrolling before any upload.";

struct Fixture {
    dir: TempDir,
    store: Rc<FakeStore>,
    graph: Rc<KnowledgeGraph>,
    path: String,
}
/// The survey of the guides, in these collections.
fn put_synth(store: &FakeStore, collections: &[&str]) {
    let title = Some("US TikTok setup across guides");
    let body = "Guides disagree on warm-up: 48h, 1–2, 3, 3–5 and 5–7 days.";
    store.put(SYNTH, body, collections, by(title, Some("Claude (research)"), None, "synthesis"), true);
}
async fn fixture() -> Fixture {
    let dir = temp_dir("kg-summaries-");
    let store = FakeStore::new();
    store.collection(TIKTOK, "TikTok");
    store.collection(SEO, "SEO");
    let alex = by(Some("US TikTok in 10 steps"), Some("Alex Nguyen"), Some("alexcooldev"), "post");
    store.put(ALEX, "Warm up the account: scroll the For You page, then post the first video after 1–2 days.", &[TIKTOK], alex, true);
    store.put(JASON, &LONG_GUIDE.body, &[TIKTOK], by(Some(LONG_GUIDE.title), Some("jason"), Some("jasonugc"), "post"), true);
    store.put(DAN, DAN_BODY, &[TIKTOK], by(Some("Don't use NordVPN"), None, Some("danielhangan_"), "thread"), true);
    put_synth(&store, &[TIKTOK, SEO]);
    store.put(SEO_POST, "Warm-up of a new domain before link building.", &[SEO], by(Some("Domain warm-up"), None, None, "post"), true);
    let graph = graph_over(&store);
    let files = |ids: &[&str]| ids.iter().map(|id| format!("{id}.md")).collect::<Vec<_>>();
    let extra = json!({
        "type": "Tactic", "aliases": ["Warm up the account"], "description": "Scroll for a while, then post the first video after 1–2 days."
    });
    let nodes = [
        node(WARMUP, "TikTok account warm-up", &files(&[ALEX, JASON, DAN, SYNTH]), extra),
        concept("tool-gmail", "Gmail", &[JASON, ALEX], "Tool"),
        concept("term-warmup", "Warm-up", &[ALEX, SEO_POST], "Term"),
        concept("person-jason", "jason", &[JASON, SYNTH], "Person"),
        concept("metric-alone", "Views", &[ALEX], "Metric"),
    ];
    load_graph(&graph, &nodes, &[edge("e1", WARMUP, "tool-gmail", Some(&files(&[JASON])), "related_to")]).await.unwrap();
    let path = dir.join("concept-summaries.json");
    Fixture { dir, store, graph, path }
}
impl Fixture {
    fn options(&self) -> KnowledgeConceptSummariesOptions {
        let graph = self.graph.clone();
        KnowledgeConceptSummariesOptions {
            path: self.path.clone(),
            concepts: Rc::new(move || graph.current_concepts()),
            meta: meta_of(&self.store),
            body: body_of(&self.store),
            contradicting: None,
            attributed: None,
            on_concepts_change: None,
            limit: None,
            now: Some(fixed_now()),
            logger: Some(silent_logger()),
        }
    }
    fn make(&self) -> Rc<KnowledgeConceptSummaries> {
        KnowledgeConceptSummaries::new(self.options())
    }
    async fn loaded(&self) -> Rc<KnowledgeConceptSummaries> {
        let summaries = self.make();
        summaries.load().await;
        summaries
    }
    fn contested(&self, pairs: &'static [(&'static str, &'static str)]) -> Rc<KnowledgeConceptSummaries> {
        let contradicting = move || pairs.iter().map(|(a, b)| ((*a).to_owned(), (*b).to_owned())).collect();
        KnowledgeConceptSummaries::new(KnowledgeConceptSummariesOptions { contradicting: Some(Rc::new(contradicting)), ..self.options() })
    }
}

async fn tasks(summaries: &KnowledgeConceptSummaries) -> Vec<KnowledgeRoundTask> {
    summaries.tasks(KnowledgeRoundTaskOptions::default()).await.unwrap()
}
fn is_due(summaries: &KnowledgeConceptSummaries, id: &str) -> bool {
    summaries.due().iter().any(|due| due.concept_id == id)
}
fn tiers(summaries: &KnowledgeConceptSummaries) -> Vec<(String, i64)> {
    summaries.due().into_iter().map(|due| (due.concept_id, due.tier)).collect()
}
fn tiers_of(warmup: i64, gmail: i64, term: i64) -> Vec<(String, i64)> {
    vec![(WARMUP.into(), warmup), ("tool-gmail".into(), gmail), ("term-warmup".into(), term)]
}

const WARMUP_TEXT: &str = "Using a new TikTok account normally (scrolling, watching) for a while before posting, so it looks like a real user.";
fn warmup_claim(id: &str) -> &'static str {
    if id == ALEX { "Post the first video after 1–2 days of scrolling." } else { "Warm up for 3–5 days before uploading." }
}
/// Answers a task: the warm-up's neutral text and the entries' own claims.
fn warmup_answer(task: &KnowledgeRoundTask) -> String {
    let inputs = listed(task, "inputs").into_iter().filter(|id| id != SYNTH);
    let positions: Vec<Value> = inputs.map(|id| json!({ "entryId": id, "claim": warmup_claim(&id) })).collect();
    json::stringify(&json!({ "text": WARMUP_TEXT, "positions": positions }))
}

/// which concepts: 2+ entries that exist, no Person; claim-bearing types first, then two of its entries contradicting, then most entries
#[rt::test]
async fn which_concepts_are_due_and_in_which_order() {
    let f = fixture().await;
    let summaries = f.loaded().await;
    let due: Vec<_> = summaries.due().into_iter().map(|d| (d.concept_id, d.entries, d.tier)).collect();
    assert_eq!(due, [(WARMUP.to_owned(), 4, 2), ("tool-gmail".to_owned(), 2, 2), ("term-warmup".to_owned(), 2, 0)]);
    // Two of its entries contradict each other: before the others of its tier, never before a claim type.
    assert_eq!(tiers(&f.contested(&[(ALEX, SEO_POST), (DAN, SYNTH)])), tiers_of(3, 2, 1));
    assert_eq!(tiers(&f.contested(&[(JASON, ALEX)])), tiers_of(3, 3, 0), "within a tier, the most entries first");
    // A deleted entry no longer counts: one left, none due.
    f.store.remove(SEO_POST);
    assert!(!is_due(&summaries, "term-warmup"));
}

/// the task: the concept (its description marked as maybe one source's) and its entries naming it best, surveys last, a long one excerpted
#[rt::test]
async fn the_task_shows_the_concept_and_its_entries() {
    let f = fixture().await;
    let summaries = KnowledgeConceptSummaries::new(KnowledgeConceptSummariesOptions { limit: Some(1), ..f.options() });
    summaries.load().await;
    let task = tasks(&summaries).await.remove(0);
    assert_eq!(task.label, format!("{CONCEPT_SUMMARY_STEP} {WARMUP}"));
    assert_eq!(task.system, CONCEPT_SUMMARY_SYSTEM);
    let user = &task.user;
    let head = re!(
        r"^CONCEPT\n=+\nType: Tactic\nName: TikTok account warm-up\nAliases: Warm up the account\nDescription \(may reflect one source only\): Scroll for a while"
    );
    assert!(head.test(user), "{user}");
    assert!(user.contains("ENTRIES (4)"));
    let order = entries_shown(&task);
    assert_eq!(order.last(), Some(&SYNTH), "the survey last");
    assert_eq!(listed(&task, "inputs"), order);
    assert!(user.contains(
        "ENTRY ke_alexalexale1\nTitle: US TikTok in 10 steps\nBy: Alex Nguyen @alexcooldev\nKind: post\nText:\nWarm up the account: scroll"
    ));
    assert!(user.contains("By: @danielhangan_\nKind: thread"));
    // The long guide: its opening and passages, not all of it.
    let guide = entry_shown(&task, JASON);
    assert!(str16::len(&LONG_GUIDE.body) > 4_000 && str16::len(guide) < 2_400, "excerpted ({} chars)", str16::len(guide));
    assert!(guide.contains("[…]"));
    assert!(str16::len(user) < 40_000, "one tool result");
    // At most eight entries shown.
    let entry = |i| ConceptSummaryEntry { id: format!("ke_{i}"), text: GMAIL_PASSAGE.into(), ..Default::default() };
    let gmail = ConceptSummaryConcept { r#type: "Tool".into(), name: "Gmail".into(), ..Default::default() };
    let many = concept_summary_input(&gmail, &(0..CONCEPT_SUMMARY_MAX_ENTRIES).map(entry).collect::<Vec<_>>());
    assert!(many.contains("ENTRIES (8)"));
    assert!(many.contains("Title: (untitled)\nBy: unknown\nKind: note"));
    // A long description is cut, never inside an emoji.
    let description = Some(format!("{}😀 and more", "x".repeat(599)));
    let long = concept_summary_input(&ConceptSummaryConcept { description, ..gmail }, &[]);
    assert!(long.contains(&format!("only): {} […]\n", "x".repeat(599))), "{long}");
}

/// answers: exactly {text, positions}; bounded; entry ids of the input, once; no entry's numbers in the text
#[test]
fn an_answer_is_validated() {
    let ids = [ALEX.to_owned(), DAN.to_owned()];
    let claim = json!({ "entryId": ALEX, "claim": "First video after 1–2 days." });
    let ok = json!({ "text": "Using a new account normally before posting.", "positions": [claim] });
    let with = |key: &str, value: Value| {
        let mut answer = ok.clone();
        answer[key] = value;
        answer
    };
    let valid = |answer: &Value| validate_concept_summary_answer(answer, &ids, &[]);
    let refused = |answer: Value, reason: &str| {
        let error = valid(&answer).unwrap();
        assert!(error.contains(reason), "{error}");
    };
    assert_eq!(valid(&ok), None);
    assert_eq!(valid(&with("positions", json!([]))), None, "no entry makes a claim");
    refused(json!([]), "JSON object");
    refused(with("note", json!(1)), r#"only "text" and "positions""#);
    refused(with("text", json!(" ")), r#""text""#);
    refused(with("text", json!("x".repeat(CONCEPT_SUMMARY_TEXT_MAX + 1))), "at most 400");
    refused(with("text", json!("Posting the first video after 1–2 days.")), "numbers (1, 2)");
    let own = validate_concept_summary_answer(&with("text", json!("Apple's Guideline 4.3 on spam.")), &ids, &["Guideline 4.3".to_owned()]);
    assert_eq!(own, None, "its own name's numbers");
    refused(with("positions", json!({})), "array");
    refused(with("positions", json!([{ "entryId": "ke_other", "claim": "x" }])), "one of the entry ids given");
    refused(with("positions", json!([claim, claim])), "twice");
    refused(with("positions", json!([{ "entryId": ALEX, "claim": "x".repeat(CONCEPT_SUMMARY_CLAIM_MAX + 1) }])), "at most 250");
    refused(with("positions", json!([{ "entryId": ALEX, "claim": "x", "why": 1 }])), r#"only "entryId" and "claim""#);
    assert_eq!(parse_concept_summary_answer("not json", &ids, &[]), None);
    let parsed = parse_concept_summary_answer(&json::stringify(&with("text", json!("  Using  a new account.  "))), &ids, &[]).unwrap();
    assert_eq!(parsed.text, "Using a new account.");
    assert_eq!(json::to_value(&parsed.positions), ok["positions"]);
}

/// persistence: a summary is kept per concept with its members' hashes; asked again only when its entries change (an edit, a merge); a file it cannot read
/// is moved aside
#[rt::test]
async fn a_summary_is_kept_until_its_entries_change() {
    let f = fixture().await;
    let summaries = f.loaded().await;
    let asked = tasks(&summaries).await;
    let labels: Vec<_> = asked.iter().map(|task| task.label.split(' ').nth(1).unwrap()).collect();
    assert_eq!(labels, [WARMUP, "tool-gmail", "term-warmup"]);
    let warmup = &asked[0];
    let foreign = json!({ "text": "x", "positions": [{ "entryId": SEO_POST, "claim": "y" }] });
    assert!(summaries.validate(&foreign, &warmup.payload).unwrap().contains("one of the entry ids given"));
    summaries.record(&warmup.payload, &warmup_answer(warmup)).await.unwrap();
    summaries.record(&warmup.payload, "not json").await.unwrap(); // ignored
    summaries.record(&json!({ "nonsense": true }), &warmup_answer(warmup)).await.unwrap(); // ignored
    let file = read_json(&f.path);
    assert_eq!(file["version"], KNOWLEDGE_CONCEPT_SUMMARIES_VERSION);
    let kept = file["summaries"].as_array().unwrap();
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0]["conceptId"], WARMUP);
    assert_eq!(sorted(kept[0]["members"].as_array().unwrap().iter().map(|m| m["id"].as_str().unwrap())), sorted([ALEX, DAN, JASON, SYNTH]));
    assert_eq!(kept[0]["positions"].as_array().unwrap().len(), 3);
    assert!(!is_due(&summaries, WARMUP), "written: not due");

    // Read back by a new instance: still not due.
    let again = f.loaded().await;
    assert!(!is_due(&again, WARMUP));
    // An entry edited: due again (served meanwhile, without that entry's position).
    let put_dan = |body: &str| f.store.put(DAN, body, &[TIKTOK], by(None, None, Some("danielhangan_"), "thread"), true);
    put_dan("Account warm-up: a full week of scrolling before any upload.");
    assert!(is_due(&again, WARMUP));
    // A merge folding another concept in changes its members too.
    let fresh = f.loaded().await;
    put_dan(DAN_BODY);
    assert!(!is_due(&fresh, WARMUP), "the same content again: the same hash");
    let merge = |id: &str, merged: &str| {
        vec![ConceptMergeOverlay {
            id: id.into(),
            r#type: "Tactic".into(),
            into: WARMUP.into(),
            merged: vec![merged.into()],
            similarity: 0.95,
            created_at: "t".into(),
        }]
    };
    f.graph.set_concept_merges(merge("cm_1", "term-warmup"));
    assert!(!is_due(&fresh, WARMUP), "another type is never merged in");
    let nodes = [
        concept(WARMUP, "TikTok account warm-up", &[ALEX, JASON, DAN, SYNTH], "Tactic"),
        concept("tactic-warm-up-the-account", "Warm up the account", &[SEO_POST], "Tactic"),
    ];
    load_graph(&f.graph, &nodes, &[]).await.unwrap();
    f.graph.set_concept_merges(merge("cm_2", "tactic-warm-up-the-account"));
    let due: Vec<_> = fresh.due().into_iter().map(|d| (d.concept_id, d.entries)).collect();
    assert_eq!(due, [(WARMUP.to_owned(), 5)], "the kept concept is written again with its new member");

    fs::write_file(&f.path, "{ nope").await.unwrap();
    let broken = f.loaded().await;
    assert_eq!(broken.due().len(), 1);
    assert!(moved_aside(&f.dir, "concept-summaries.json").await);
}

/// a newer build's file is read but never written; rounds that gave up on a concept skip to the next
#[rt::test]
async fn a_newer_file_is_never_written_and_a_given_up_concept_is_skipped() {
    let f = fixture().await;
    let asked = tasks(&f.make()).await.remove(0);
    let text = json::stringify(&json!({ "version": KNOWLEDGE_CONCEPT_SUMMARIES_VERSION + 1, "summaries": [] }));
    fs::write_file(&f.path, &text).await.unwrap();
    let newer = f.loaded().await;
    assert_eq!(tasks(&newer).await.len(), 0);
    newer.record(&asked.payload, &warmup_answer(&asked)).await.unwrap();
    assert_eq!(fs::read_file_to_string(&f.path).await.unwrap(), text);
    fs::rm(&f.path, fs::RmOptions::default()).await.unwrap();
    let summaries = KnowledgeConceptSummaries::new(KnowledgeConceptSummariesOptions { limit: Some(1), ..f.options() });
    summaries.load().await;
    let first = tasks(&summaries).await.remove(0).label;
    let next = summaries.tasks(KnowledgeRoundTaskOptions { skip: Some(Rc::new(move |task| task.label == first)) }).await.unwrap();
    assert_eq!(next[0].label, format!("{CONCEPT_SUMMARY_STEP} tool-gmail"));
}

/// a summaries file that is there but cannot be read is not written over
#[rt::test]
async fn a_file_that_cannot_be_read_is_not_written_over() {
    let f = fixture().await;
    let asked = tasks(&f.make()).await.remove(0);
    // A link to itself: reading it fails (ELOOP) whoever runs the test, renaming a file over it does not.
    fs::symlink(&f.path, &f.path).await.unwrap();
    let logger = silent_logger();
    let summaries = KnowledgeConceptSummaries::new(KnowledgeConceptSummariesOptions { logger: Some(logger.clone()), ..f.options() });
    summaries.load().await;
    assert!(logger.lines.borrow()[0].contains("concept-summaries.json could not be read"));
    assert_eq!(tasks(&summaries).await.len(), 0);
    summaries.record(&asked.payload, &warmup_answer(&asked)).await.unwrap();
    assert_eq!(fs::sync::readlink(&f.path).unwrap(), f.path);
}

fn position(id: &str, title: &str, author: &str, claim: &str) -> KnowledgeConceptPosition {
    KnowledgeConceptPosition { entry_id: id.into(), title: title.into(), author: Some(author.into()), claim: claim.into() }
}

/// visibility: a summary is served only to a caller who can see every entry it was written from, with the positions it can see; never a leak
#[rt::test]
async fn a_summary_is_served_only_to_a_caller_who_sees_its_entries() {
    let f = fixture().await;
    let summaries = f.loaded().await;
    let warmup = tasks(&summaries).await.remove(0);
    summaries.record(&warmup.payload, &warmup_answer(&warmup)).await.unwrap();
    let index = temp_dir("kg-summaries-index-");
    let search = search_over(&f.store, &f.graph, &index).await;
    search.connect_concept_summaries(Some(summaries.clone()));

    let mut positions = [
        position(ALEX, "US TikTok in 10 steps", "Alex Nguyen", warmup_claim(ALEX)),
        position(JASON, LONG_GUIDE.title, "jason", warmup_claim(JASON)),
        position(DAN, "Don't use NordVPN", "@danielhangan_", warmup_claim(DAN)),
    ];
    // Positions keep the answer's order: the one the task listed its entries in.
    let order = listed(&warmup, "inputs");
    positions.sort_by_key(|position| order.iter().position(|id| *id == position.entry_id));
    assert_eq!(detail(&search, WARMUP).await.summary, Some(KnowledgeConceptSummary { text: WARMUP_TEXT.into(), positions: positions.into() }));
    // A profile that sees TikTok sees every entry (the synthesis is in TikTok too): served.
    assert!(seen_from(&search, WARMUP, TIKTOK).await.unwrap().summary.is_some());
    // The synthesis moved to SEO only: a TikTok-only caller cannot see one of the entries it was written from. Nothing of it.
    put_synth(&f.store, &[SEO]);
    let tiktok_only = seen_from(&search, WARMUP, TIKTOK).await.expect("the concept itself is visible");
    assert_eq!(tiktok_only.summary, None, "written from an entry it cannot see: left out whole");
    assert!(!json::stringify(&tiktok_only).contains("Using a new TikTok account normally"));
    assert_eq!(seen_from(&search, WARMUP, SEO).await.and_then(|detail| detail.summary), None);
    // Everything visible again, but an entry edited since: its position is left out, the rest served.
    put_synth(&f.store, &[TIKTOK, SEO]);
    let alex = by(Some("US TikTok in 10 steps"), Some("Alex Nguyen"), Some("alexcooldev"), "post");
    f.store.put(ALEX, "Warm up for a week.", &[TIKTOK], alex, true);
    let edited = detail(&search, WARMUP).await.summary.unwrap();
    assert_eq!(sorted(edited.positions.iter().map(|p| &p.entry_id)), sorted([DAN, JASON]));
    // Every position gone (edited): left out.
    f.store.put(DAN, "x", &[TIKTOK], by(None, None, Some("danielhangan_"), "thread"), true);
    f.store.put(JASON, "y", &[TIKTOK], by(None, Some("jason"), None, "post"), true);
    assert_eq!(detail(&search, WARMUP).await.summary, None);
    // A deleted member: left out.
    let other = f.loaded().await;
    let gmail = tasks(&other).await.into_iter().find(|task| task.label.ends_with("tool-gmail")).unwrap();
    let text = "Google's email service.";
    other.record(&gmail.payload, &json::stringify(&json!({ "text": text, "positions": [] }))).await.unwrap();
    search.connect_concept_summaries(Some(other));
    assert_eq!(detail(&search, "tool-gmail").await.summary, Some(KnowledgeConceptSummary { text: text.into(), positions: Vec::new() }));
    f.store.remove(ALEX);
    let left = search.concept_detail("tool-gmail", &orq_api_5::api_pkg::KnowledgeVisibility::All).await;
    assert_eq!(left.and_then(|detail| detail.summary), None);
    search.stop().await;
}

/// attribution: an author's own entry the graph links only through the author is read, served as a position, and its basis must be visible
#[rt::test]
async fn an_authors_own_entry_is_read_and_its_basis_must_be_visible() {
    let f = fixture().await;
    // "Views" has one entry (Alex's); a note links dan as recommending it, and dan's thread is not behind it.
    let attributed = || IndexMap::from([("metric-alone".to_owned(), vec![attribution(DAN, "person-dan", SYNTH)])]);
    let summaries = KnowledgeConceptSummaries::new(KnowledgeConceptSummariesOptions { attributed: Some(Rc::new(attributed)), ..f.options() });
    summaries.load().await;
    let due = summaries.due().into_iter().find(|d| d.concept_id == "metric-alone").expect("one own entry and one attributed: due");
    assert_eq!(due.entries, 3, "members: its entry, the attributed one and the basis");
    let task = tasks(&summaries).await.into_iter().find(|task| task.label.ends_with("metric-alone")).unwrap();
    assert_eq!(listed(&task, "inputs"), [DAN, ALEX], "the attributed entry first: it may not name the concept");
    assert_eq!(listed(&task, "attributed"), [DAN]);
    assert_eq!(member_ids(&task), sorted([ALEX, DAN, SYNTH]));
    let shown = format!("ENTRY {DAN}\nTitle: Don't use NordVPN\nBy: @danielhangan_\nKind: thread\n{ATTRIBUTED_NOTE}\nText:");
    assert!(task.user.contains(&shown), "{}", task.user);
    assert!(!task.user.contains(&format!("ENTRY {SYNTH}")), "the basis is not read: it is no position of its own here");
    let claim = "Views matter less than replays.";
    let answer = json!({ "text": "How many people watched.", "positions": [{ "entryId": DAN, "claim": claim }] });
    summaries.record(&task.payload, &json::stringify(&answer)).await.unwrap();
    let file = read_json(&f.path);
    let kept = file["summaries"].as_array().unwrap().iter().find(|s| s["conceptId"] == "metric-alone").unwrap();
    assert_eq!(kept["attributed"], json!([DAN]));

    let index = temp_dir("kg-summaries-index-");
    let search = search_over(&f.store, &f.graph, &index).await;
    search.connect_concept_summaries(Some(summaries));
    let positions = vec![position(DAN, "Don't use NordVPN", "@danielhangan_", claim)];
    assert_eq!(detail(&search, "metric-alone").await.summary, Some(KnowledgeConceptSummary { text: "How many people watched.".into(), positions }));
    // The basis (the note naming dan's position) moved where a TikTok-only caller cannot see it: nothing of the summary.
    put_synth(&f.store, &[SEO]);
    let scoped = seen_from(&search, "metric-alone", TIKTOK).await.unwrap();
    assert_eq!(scoped.summary, None);
    assert!(!json::stringify(&scoped).contains("replays"));
    search.stop().await;
}
