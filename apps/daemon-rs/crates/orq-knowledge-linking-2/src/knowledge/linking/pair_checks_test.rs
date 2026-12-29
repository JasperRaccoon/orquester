//! Port of apps/daemon/src/knowledge/linking/pair-checks.test.ts
use super::super::fixtures::tiktok_guides::{
    GMAIL_PASSAGE, GuideFixture, LONG_GUIDE, LONG_GUIDE_CONCEPTS, NORDVPN_GUIDE, NORDVPN_WARNING, SHORT_GUIDE, SHORT_GUIDE_CONCEPTS, VPN_DETECTION,
};
use super::*;
use orq_knowledge_linking_1::knowledge::ports::KnowledgeVectorIndex;
use orq_knowledge_search_1::knowledge::search::fake_vector_index::{FakeVectorIndex, around, axis};
use rt::testing::{TempDir, temp_dir};
use std::cell::Cell;

const NOW_ISO: &str = "2026-10-27T12:00:00.000Z";
fn now() -> Date {
    Date::parse(NOW_ISO)
}
fn dir() -> TempDir {
    temp_dir("orq-pair-checks-")
}

const CONTRADICTS: PairCheckVerdict = PairCheckVerdict::Contradicts;
const CONSISTENT: PairCheckVerdict = PairCheckVerdict::Consistent;
const UNRELATED: PairCheckVerdict = PairCheckVerdict::Unrelated;

fn pair(a: &str, b: &str, hash_a: &str, hash_b: &str) -> PairKey {
    PairKey { a: a.into(), b: b.into(), hash_a: hash_a.into(), hash_b: hash_b.into() }
}
/// The pair with the hashes `h-<id>`.
fn h_pair(a: &str, b: &str) -> PairKey {
    pair(a, b, &format!("h-{a}"), &format!("h-{b}"))
}
fn h(id: &str) -> Option<String> {
    Some(format!("h-{id}"))
}
fn never(_: &PairKey, _: PairCandidateReason) -> bool {
    false
}

fn checks_at(path: &str, hash_of: impl Fn(&str) -> Option<String> + 'static) -> Rc<KnowledgePairChecks> {
    KnowledgePairChecks::new(KnowledgePairChecksOptions { path: path.into(), hash_of: Rc::new(hash_of), now: Rc::new(now), logger: None })
}
async fn read_json(path: &str) -> Value {
    json::parse(&fs::read_file_to_string(path).await.unwrap()).unwrap()
}
async fn write_json(path: &str, value: &Value) {
    fs::write_file(path, json::stringify(value)).await.unwrap();
}

fn concept(r#type: &str, id: &str, name: &str) -> KnowledgeConceptRef {
    KnowledgeConceptRef { id: id.into(), name: name.into(), r#type: r#type.into() }
}
/// A concept named as its id.
fn reference(r#type: &str, id: &str) -> KnowledgeConceptRef {
    concept(r#type, id, id)
}
type Concepts = IndexMap<String, Vec<KnowledgeConceptRef>>;
fn concepts<const N: usize>(entries: [(&str, Vec<KnowledgeConceptRef>); N]) -> Concepts {
    entries.into_iter().map(|(id, concepts)| (id.to_owned(), concepts)).collect()
}

/// A graph view of closures; an absent one is a method TS leaves out.
#[derive(Clone)]
struct View {
    index: Rc<FakeVectorIndex>,
    concepts: Rc<dyn Fn(&str) -> Vec<KnowledgeConceptRef>>,
    contradicting: Rc<dyn Fn(&str) -> Vec<String>>,
    concept_vector: Option<Rc<dyn Fn(&str) -> Option<Rc<[f32]>>>>,
    same_question: Option<Rc<dyn Fn(&KnowledgeConceptRef, &KnowledgeConceptRef) -> bool>>,
}
impl KnowledgeLinkGraphView for View {
    fn vectors(&self) -> Rc<dyn KnowledgeVectorIndex> {
        self.index.clone()
    }
    fn concepts_of(&self, entry_id: &str) -> Rc<[KnowledgeConceptRef]> {
        (self.concepts)(entry_id).into()
    }
    fn contradicting(&self, concept_id: &str) -> Vec<String> {
        (self.contradicting)(concept_id)
    }
    fn concept_vector(&self, concept_id: &str) -> Option<Rc<[f32]>> {
        self.concept_vector.as_ref().and_then(|vector| vector(concept_id))
    }
    fn same_question(&self, a: &KnowledgeConceptRef, b: &KnowledgeConceptRef) -> bool {
        self.same_question.as_ref().is_some_and(|same| same(a, b))
    }
}
fn view(index: &Rc<FakeVectorIndex>, concepts: Concepts) -> View {
    let concepts = Rc::new(move |id: &str| concepts.get(id).cloned().unwrap_or_default());
    View { index: index.clone(), concepts, contradicting: Rc::new(|_| Vec::new()), concept_vector: None, same_question: None }
}
/// 48h and 72h contradict each other.
fn hours_contradict(id: &str) -> Vec<String> {
    match id {
        "t-48h" => vec!["t-72h".into()],
        "t-72h" => vec!["t-48h".into()],
        _ => Vec::new(),
    }
}

/// The options with everything a test does not set.
fn options<'a>(ids: &'a [String], view: &'a View) -> PairCheckCandidatesOptions<'a> {
    PairCheckCandidatesOptions { ids, view, hash_of: &h, is_checked: &never, recheck: &[], limit: 30, entry_of: None, body_of: None }
}
fn info(kind: &str, title: Option<&str>, author: Option<&str>, handle: Option<&str>) -> Option<PairCheckEntryInfo> {
    let text = |value: Option<&str>| value.map(str::to_owned);
    Some(PairCheckEntryInfo { kind: kind.into(), title: text(title), author: text(author), handle: text(handle) })
}
fn ids<const N: usize>(ids: [&str; N]) -> Vec<String> {
    ids.map(str::to_owned).to_vec()
}
/// `a b reason` of each.
fn found(candidates: &[PairCandidate]) -> Vec<String> {
    candidates.iter().map(|c| format!("{} {} {}", c.a, c.b, c.reason)).collect()
}
fn focus(candidate: &PairCandidate) -> Vec<&str> {
    candidate.focus.iter().map(|concept| &*concept.id).collect()
}
fn sorted_focus(candidate: &PairCandidate) -> Vec<&str> {
    let mut focus = focus(candidate);
    focus.sort_unstable();
    focus
}
fn sorted(mut values: Vec<String>) -> Vec<String> {
    values.sort();
    values
}

// pair-check answers

/// accept exactly {verdict, note}; refuse anything else with a reason
#[rt::test]
async fn answers_are_exactly_a_verdict_and_a_note() {
    assert_eq!(validate_pair_check_answer(&json!({ "verdict": "contradicts", "note": "48h vs 72h." })), None);
    for bad in [
        json!([]),
        json!("contradicts"),
        json!({ "verdict": "maybe", "note": "x" }),
        json!({ "verdict": "consistent" }),
        json!({ "verdict": "consistent", "note": "" }),
        json!({ "verdict": "consistent", "note": "x".repeat(501) }),
        json!({ "verdict": "consistent", "note": "x", "confidence": 0.9 }),
    ] {
        assert!(validate_pair_check_answer(&bad).is_some(), "{bad}");
    }
    assert_eq!(
        parse_pair_check_answer(r#"{"verdict":"unrelated","note":" Different topics. "}"#),
        Some(PairCheckAnswer { verdict: UNRELATED, note: "Different topics.".into() })
    );
    assert_eq!(parse_pair_check_answer("not json"), None);
    assert_eq!(parse_pair_check_answer(r#"{"verdict":"no"}"#), None);
}

/// a `contradicts` note is recorded without its sentences that only say what does not conflict; other verdicts' notes as given
#[rt::test]
async fn a_contradicts_note_keeps_only_what_conflicts() {
    let parse = |verdict: &str, note: &str| parse_pair_check_answer(&json::stringify(&json!({ "verdict": verdict, "note": note }))).unwrap();
    // jason ↔ Emanuele Totaro's stored note (input version 5): its second sentence states no claim.
    let padded = "jason says to warm up the account for 48 hours before posting, while Emanuele Totaro says to warm up for 5-7 days. The tool choices differ (ISP proxy with Shadowrocket versus NordVPN), but that is a difference of choice, not a conflict.";
    assert_eq!(
        parse("contradicts", padded),
        PairCheckAnswer {
            verdict: CONTRADICTS,
            note: "jason says to warm up the account for 48 hours before posting, while Emanuele Totaro says to warm up for 5-7 days.".into()
        }
    );
    // A second sentence that states a side's claim stays (Alex Nguyen ↔ yanme's stored note).
    let two_points = "Alex Nguyen says to create only 2-3 TikTok accounts maximum per device, while yanme recommends 5 accounts on each iPhone. They also differ on warm-up: Alex Nguyen says to start posting after 1-2 days, yanme says to warm up for 3 days.";
    assert_eq!(parse("contradicts", two_points).note, two_points);
    let consistent = "Both warm up before posting. Their VPN choices are a difference of choice, not a conflict.";
    assert_eq!(parse("consistent", consistent).note, consistent);
}

/// the prompt counts only the claims each entry itself makes, and asks for whole notes of at most 400 characters
#[rt::test]
async fn the_prompt_counts_only_the_claims_each_entry_makes() {
    // A live false positive: a research note that quotes and agrees with Alex's guide was judged to contradict it over a tension inside the guide itself.
    for expected in [
        re!(r"Only the claims each entry itself makes count"),
        re!(r"quotes, cites, summarises or agrees with the other[^\n]*do not contradict each other on that point"),
        re!(r"Tension inside one entry[^\n]*is not a contradiction between the two entries"),
        re!(r"research note that qualifies, refines[^\n]*is consistent with it, unless it states that the post's claim is wrong"),
        re!(r"one or two complete sentences of at most 400 characters that state each side's claim"),
        // Version 5: only the points that conflict; a difference of choice is none.
        re!(r"A difference of choice is not a disagreement[^\n]*neither argues against the other's choice"),
        re!(r"It is one when an entry says the other's choice is wrong, risky or worse, or to use only its own"),
        re!(r"The note states only the points that conflict[^\n]*leaves out where the entries merely differ in choice or detail"),
    ] {
        assert!(expected.test(PAIR_CHECK_SYSTEM), "{}", expected.source());
    }
    let note = |length: usize| validate_pair_check_answer(&json!({ "verdict": "contradicts", "note": "x".repeat(length) }));
    assert_eq!(note(400), None);
    assert!(note(401).unwrap().contains("at most 400 characters"));
}

// KnowledgePairChecks (the port)

/// records, persists and reloads checks; all/get show only current ones; onChange fires on add and on an edit that makes one stale
#[rt::test]
async fn checks_are_recorded_persisted_and_reloaded_and_only_current_ones_show() {
    let root = dir();
    let path = root.join("pair-checks.json");
    let hashes = Rc::new(RefCell::new(HashMap::from([("ke_a", "ha"), ("ke_b", "hb"), ("ke_c", "hc")])));
    let make = || {
        let hashes = hashes.clone();
        checks_at(&path, move |id| hashes.borrow().get(id).map(|hash| (*hash).to_owned()))
    };
    let checks = make();
    checks.load().await;
    let changes = Rc::new(Cell::new(0));
    let count = changes.clone();
    let off = checks.on_change(Rc::new(move || count.set(count.get() + 1)));
    // Given unsorted: stored sorted, with the hashes following their entries.
    checks.record(&pair("ke_b", "ke_a", "hb", "ha"), CONTRADICTS, Some("48h vs 72h"), PAIR_CHECK_INPUT_VERSION).await;
    checks.record(&pair("ke_a", "ke_c", "ha", "hc"), CONSISTENT, Some("Same advice."), PAIR_CHECK_INPUT_VERSION).await;
    assert_eq!(changes.get(), 2);
    assert_eq!(
        checks.get("ke_b", "ke_a"),
        Some(KnowledgePairCheck { a: "ke_a".into(), b: "ke_b".into(), verdict: CONTRADICTS, note: Some("48h vs 72h".into()), checked_at: NOW_ISO.into() })
    );
    assert_eq!(checks.all().len(), 2);
    assert!(checks.is_checked(&pair("ke_a", "ke_b", "ha", "hb"), None, None));

    // Entry c is edited: its check is stale (kept on disk until the pair is checked again).
    hashes.borrow_mut().insert("ke_c", "hc2");
    checks.entries_changed(&ids(["ke_c"]));
    assert_eq!(changes.get(), 3);
    checks.entries_changed(&ids(["ke_zzz"]));
    assert_eq!(changes.get(), 3, "no check involves it");
    assert_eq!(checks.all().iter().map(|c| (&*c.a, &*c.b)).collect::<Vec<_>>(), [("ke_a", "ke_b")]);
    assert_eq!(checks.get("ke_a", "ke_c"), None);
    assert!(!checks.is_checked(&pair("ke_a", "ke_c", "ha", "hc2"), None, None));
    off.off();
    checks.flush().await;

    let file = read_json(&path).await;
    assert_eq!(file["version"], 1);
    let stored: Vec<_> = file["checks"].as_array().unwrap().iter().map(|c| json!([c["a"], c["hashA"], c["hashB"]])).collect();
    assert_eq!(stored, [json!(["ke_a", "ha", "hb"]), json!(["ke_a", "ha", "hc"])]);
    let reloaded = make();
    reloaded.load().await;
    assert_eq!(reloaded.all().len(), 1);
}

/// keeps unknown fields and unreadable records on rewrite; never writes a newer file; moves an unparsable one aside
#[rt::test]
async fn unknown_fields_and_records_survive_and_a_newer_file_is_never_written() {
    let root = dir();
    let path = root.join("pair-checks.json");
    let record = json!({ "a": "ke_a", "b": "ke_b", "hashA": "ha", "hashB": "hb", "verdict": "consistent", "note": "n", "checkedAt": "t", "model": "m" });
    write_json(&path, &json!({ "version": 1, "checks": [record, { "broken": true }], "extra": 1 })).await;
    let checks = checks_at(&path, |id| HashMap::from([("ke_a", "ha"), ("ke_b", "hb"), ("ke_c", "hc")]).get(id).map(|hash| (*hash).to_owned()));
    checks.load().await;
    checks.record(&pair("ke_a", "ke_b", "ha", "hb"), CONTRADICTS, Some("now they disagree"), PAIR_CHECK_INPUT_VERSION).await;
    checks.flush().await;
    let written = read_json(&path).await;
    assert_eq!(written["extra"], 1);
    assert_eq!(written["checks"][1], json!({ "broken": true }));
    assert_eq!(written["checks"][0]["model"], "m", "the record's unknown field survives its update");
    assert_eq!(written["checks"][0]["verdict"], "contradicts");

    let newer = json::stringify(&json!({ "version": 2, "checks": [record] }));
    fs::write_file(&path, &newer).await.unwrap();
    let read_only = checks_at(&path, |_| None);
    read_only.load().await;
    read_only.record(&pair("ke_a", "ke_c", "ha", "hc"), CONSISTENT, Some("x"), PAIR_CHECK_INPUT_VERSION).await;
    read_only.flush().await;
    assert_eq!(fs::read_file_to_string(&path).await.unwrap(), newer);

    fs::write_file(&path, "{ not json").await.unwrap();
    let fresh = checks_at(&path, |_| None);
    fresh.load().await;
    assert_eq!(fresh.all(), []);
    assert!(fs::readdir(root.path()).await.unwrap().iter().any(|name| name.starts_with("pair-checks.json.unreadable-")));
}

// round task attempts

/// an item without an acceptable answer in three rounds is given up on, persisted and read back; an answer forgets its failures
#[rt::test]
async fn an_item_without_an_answer_in_three_rounds_is_given_up_on() {
    let root = dir();
    let path = root.join("pair-checks.json");
    let checks = checks_at(&path, |_| None);
    checks.load().await;
    let key = pair_check_item_key(&pair("ke_b", "ke_a", "hb", "ha"));
    let item = RoundAttemptItem { key: &key, step: PAIR_CHECK_STEP, label: "pair-check ke_a ke_b" };
    assert_eq!(key, "pair ke_a ke_b ha hb", "the pair sorted, with its hashes");
    for _ in 1..ROUND_TASK_MAX_ATTEMPTS {
        assert!(!checks.failed_attempt(item).await);
        assert!(!checks.gave_up(&key));
    }
    assert!(checks.failed_attempt(item).await);
    assert!(checks.gave_up(&key));
    checks.failed_attempt(RoundAttemptItem { key: "other", step: "cluster-name", label: "cluster-name k" }).await;
    checks.flush().await;
    let reread = checks_at(&path, |_| None);
    reread.load().await;
    assert!(reread.gave_up(&key));
    assert!(!reread.gave_up("other"));
    reread.answered("other").await;
    reread.flush().await;
    let written = read_json(&path).await;
    let attempts: Vec<_> = written["attempts"].as_array().unwrap().iter().map(|r| json!([r["key"], r["failures"], r["gaveUpAt"]])).collect();
    assert_eq!(attempts, [json!([key, 3, NOW_ISO])]);
}

// pair-check candidates

fn candidates_view() -> View {
    let index = Rc::new(FakeVectorIndex::new()); // good = 0.5
    index.set("ke_a", [axis(8, 0)]);
    index.set("ke_b", [around(8, 0, 1, 0.9)]); // close to a, shares a Tactic: a candidate
    index.set("ke_c", [around(8, 0, 2, 0.8)]); // close to a, shares only a Person: not one
    index.set("ke_d", [axis(8, 5)]); // far from a, but a contradicts edge joins them
    index.set("ke_e", [around(8, 0, 3, 0.6)]); // close to a, shares a Metric: a candidate, further
    let concepts = concepts([
        ("ke_a", vec![reference("Tactic", "t1"), reference("Person", "p1"), reference("Metric", "m1"), reference("Tactic", "t-48h")]),
        ("ke_b", vec![reference("Tactic", "t1")]),
        ("ke_c", vec![reference("Person", "p1")]),
        ("ke_d", vec![reference("Tactic", "t-72h")]),
        ("ke_e", vec![reference("Metric", "m1")]),
    ]);
    View { contradicting: Rc::new(hours_contradict), ..view(&index, concepts) }
}

/// pairs joined by `contradicts` first (whatever their similarity), then close pairs sharing a claim-like concept, closest first; checked pairs and the
/// limit are honoured
#[rt::test]
async fn candidates_are_the_contradicts_pairs_then_close_pairs_sharing_a_claim() {
    let view = candidates_view();
    let ids = ids(["ke_a", "ke_b", "ke_c", "ke_d", "ke_e"]);
    let all = pair_check_candidates(options(&ids, &view)).await;
    assert_eq!(found(&all), ["ke_a ke_d contradicts", "ke_a ke_b shared", "ke_a ke_e shared"]);
    assert_eq!((&*all[1].hash_a, &*all[1].hash_b), ("h-ke_a", "h-ke_b"));
    assert_eq!(focus(&all[0]), ["t-48h", "t-72h"], "the ends of the edge, the passages shown first");
    assert!(all[1].focus.is_empty(), "a shared claim has no focus");
    let but_e = |pair: &PairKey, _: PairCandidateReason| pair.b != "ke_e";
    let unchecked = pair_check_candidates(PairCheckCandidatesOptions { is_checked: &but_e, limit: 1, ..options(&ids, &view) }).await;
    assert_eq!(found(&unchecked), ["ke_a ke_e shared"]);
    let capped = pair_check_candidates(PairCheckCandidatesOptions { limit: 2, ..options(&ids, &view) }).await;
    assert_eq!(
        capped.iter().map(|c| c.reason).collect::<Vec<_>>(),
        [PairCandidateReason::Contradicts, PairCandidateReason::Shared],
        "the cap keeps the first tiers"
    );
}

/// meta entries: a synthesis is never checked; an entry linked to both sides of a `contradicts` edge is not paired through it
#[rt::test]
async fn survey_entries_are_never_checked_nor_paired_through_an_edge_they_quote() {
    let base = candidates_view();
    base.index.set("ke_q", [around(8, 0, 4, 0.95)]);
    base.index.set("ke_s", [around(8, 0, 5, 0.95)]);
    let plain = base.concepts.clone();
    let meta = View {
        concepts: Rc::new(move |id| match id {
            "ke_q" => vec![reference("Tactic", "t-48h"), reference("Tactic", "t-72h"), reference("Tactic", "t1")],
            "ke_s" => vec![reference("Tactic", "t1"), reference("Tactic", "t-72h")],
            _ => plain(id),
        }),
        ..base
    };
    let ids = ids(["ke_a", "ke_b", "ke_d", "ke_q", "ke_s"]);
    let kinds = |id: &str| info(if id == "ke_s" { "synthesis" } else { "note" }, None, None, None);
    let all = pair_check_candidates(PairCheckCandidatesOptions { entry_of: Some(&kinds), ..options(&ids, &meta) }).await;
    assert!(all.iter().all(|c| c.a != "ke_s" && c.b != "ke_s"), "{all:?}");
    // A note titled as a map, audit, hub or index surveys others, like a synthesis (`is_survey_entry`).
    let titles = |id: &str| match id {
        "ke_s" => info("research note", Some("Claims audit / stale-tip register"), None, None),
        "ke_q" => info("note", Some("Map of the knowledge base (hub)"), None, None),
        _ => info("post", Some("Index your site with IndexNow"), None, None),
    };
    let titled = pair_check_candidates(PairCheckCandidatesOptions { entry_of: Some(&titles), ..options(&ids, &meta) }).await;
    assert_eq!(found(&titled), ["ke_a ke_d contradicts", "ke_a ke_b shared"]);
    assert_eq!(
        found(&all),
        ["ke_a ke_d contradicts", "ke_a ke_q shared", "ke_a ke_b shared", "ke_b ke_q shared"],
        "ke_q quotes both sides: never paired through that edge, still through a shared claim"
    );
}

/// a negated name: one negates, the rest overlaps; parentheses are clarifications
#[rt::test]
async fn a_negated_name_is_the_other_turned_around() {
    assert!(negated_names("One trial per IP", "Use IP reputation as an input, never one-trial-per-IP"), "a live pair");
    assert!(!negated_names("Post daily", "Never post at night on weekends"), "too little in common");
    assert!(negated_names("One trial per IP", "Never one trial per IP"));
    assert!(negated_names("Offer a free trial", "Do not offer a free trial"));
    assert!(!negated_names("Allow OAI-SearchBot", "Allow OAI-SearchBot (and don't block it at the CDN)"));
    assert!(!negated_names("Avoid free VPNs", "Never use free VPNs"), "both negate");
}

/// opposite advice: a concept and its negation; different values for the same decision between near neighbours by different authors
#[rt::test]
async fn opposite_advice_is_a_negation_or_alternatives_for_one_decision() {
    let index = Rc::new(FakeVectorIndex::new()); // good = 0.5
    index.set("ke_trial", [axis(16, 0)]);
    index.set("ke_never", [around(16, 0, 1, 0.7)]); // "never one trial per IP"
    index.set("ke_outlook", [axis(16, 4)]);
    index.set("ke_gmail", [around(16, 4, 5, 0.9)]); // nearest of ke_outlook, another author
    index.set("ke_gmail2", [around(16, 4, 6, 0.85)]); // also near, but the same author as ke_outlook
    index.set("ke_far", [around(16, 4, 7, 0.55)]); // close enough, but neither is among the other's nearest
    for i in 0..6 {
        index.set(&format!("ke_fill{i}"), [around(16, 7, 8 + i, 0.95 - i as f64 * 0.01)]); // ke_far's nearest
    }
    for i in 0..6 {
        index.set(&format!("ke_near{i}"), [around(16, 4, 14, 0.8)]); // ke_outlook's nearest after its two
    }
    let view = view(
        &index,
        concepts([
            ("ke_trial", vec![concept("Tactic", "t-one", "One trial per IP")]),
            ("ke_never", vec![concept("Tactic", "t-never", "Never one-trial-per-IP")]),
            ("ke_outlook", vec![concept("Tactic", "t-outlook", "Outlook/Proton email for TikTok account")]),
            ("ke_gmail", vec![concept("Tactic", "t-gmail", "Create TikTok accounts with a fresh Gmail")]),
            ("ke_gmail2", vec![concept("Tactic", "t-gmail2", "Create a TikTok account with Gmail")]),
            ("ke_far", vec![concept("Tactic", "t-far", "TikTok account email choice")]),
        ]),
    );
    let entry_of = |id: &str| match id {
        "ke_outlook" => info("post", None, Some("jason"), None),
        "ke_gmail" => info("post", None, Some("Alex"), None),
        "ke_gmail2" => info("post", None, Some("Alex"), Some("@Jason ")),
        _ => info("post", None, Some(id), None),
    };
    let ids = index.embedded_ids();
    let all = pair_check_candidates(PairCheckCandidatesOptions { entry_of: Some(&entry_of), ..options(&ids, &view) }).await;
    assert_eq!(found(&all), ["ke_never ke_trial negation", "ke_gmail ke_outlook alternatives"]);
    assert_eq!(
        all.iter().map(sorted_focus).collect::<Vec<_>>(),
        [["t-never", "t-one"], ["t-gmail", "t-outlook"]],
        "the concept and its negation; the two values"
    );
}

/// opposite advice in the text: saved posts by different authors that name one Tool, one against it and the other using it
#[rt::test]
async fn opposite_advice_in_the_text_names_one_tool() {
    // A research note that repeats the warning: it reports, it is not a saved post taking a side.
    let research = GuideFixture { id: "ke_research", author: Some("Claude (research)"), ..NORDVPN_WARNING.clone() };
    let all: Rc<Vec<GuideFixture>> = Rc::new(vec![NORDVPN_GUIDE.clone(), NORDVPN_WARNING.clone(), VPN_DETECTION.clone(), research.clone()]);
    let index = Rc::new(FakeVectorIndex::new()); // good = 0.5
    for (i, entry) in all.iter().enumerate() {
        index.set(entry.id, [around(16, 0, 1 + i, 0.9 - i as f64 * 0.01)]);
    }
    let linked = all.clone();
    let of = move |id: &str| linked.iter().find(|entry| entry.id == id).cloned();
    let concepts_of = of.clone();
    let view =
        View { concepts: Rc::new(move |id| concepts_of(id).map(|entry| entry.concepts).unwrap_or_default()), ..view(&index, Concepts::new()) };
    let ids: Vec<String> = all.iter().map(|entry| entry.id.to_owned()).collect();
    let entry_of = |id: &str| {
        let entry = of(id).unwrap();
        info(if id == research.id { "research note" } else { "post" }, Some(entry.title), entry.author, None)
    };
    let body_of = |id: &str| -> LocalBoxFuture<'static, Result<Option<String>>> {
        let body = of(id).map(|entry| entry.body);
        Box::pin(async move { Ok(body) })
    };
    let with_bodies = PairCheckCandidatesOptions { entry_of: Some(&entry_of), body_of: Some(&body_of), ..options(&ids, &view) };
    let candidates = pair_check_candidates(with_bodies).await;
    let opposed: Vec<&PairCandidate> = candidates.iter().filter(|c| c.reason == PairCandidateReason::Opposed).collect();
    let key = |a: &str, b: &str| if a < b { format!("{a} {b}") } else { format!("{b} {a}") };
    assert_eq!(
        sorted(opposed.iter().map(|c| format!("{} {}", c.a, c.b)).collect()),
        sorted(vec![
            key(NORDVPN_GUIDE.id, VPN_DETECTION.id),   // "install a VPN" / "tiktok knows you're using a vpn"
            key(NORDVPN_GUIDE.id, NORDVPN_WARNING.id), // "I use NordVPN" / "do not use NordVPN"
            key(VPN_DETECTION.id, NORDVPN_WARNING.id), // "tiktok knows you're using a vpn" / "host your own VPN"
        ])
    );
    assert_eq!(candidates[0].reason, PairCandidateReason::Opposed, "the opposed tier comes before alternatives and shared claims");
    let nord = opposed.iter().find(|c| key(&c.a, &c.b) == key(NORDVPN_GUIDE.id, NORDVPN_WARNING.id)).unwrap();
    assert_eq!(focus(nord), ["tool-nordvpn"], "the Tool both name: its passages are shown first");
    assert!(opposed.iter().all(|c| c.a != research.id && c.b != research.id), "a research note is no side of opposite advice");
    // Without the bodies, nothing is found that way.
    let without = pair_check_candidates(PairCheckCandidatesOptions { body_of: None, ..with_bodies }).await;
    assert!(without.iter().all(|c| c.reason != PairCandidateReason::Opposed));
}

/// within a tier: saved posts by different authors first, then a note on one side, one author's own entries last
#[rt::test]
async fn within_a_tier_posts_by_different_authors_come_first() {
    let index = Rc::new(FakeVectorIndex::new()); // good = 0.5
    index.set("ke_r1", [around(16, 0, 1, 0.99)]);
    index.set("ke_r2", [around(16, 0, 2, 0.99)]); // the closest pair: one research agent's two notes
    index.set("ke_p1", [around(16, 0, 3, 0.8)]);
    index.set("ke_p2", [around(16, 0, 4, 0.8)]); // the furthest pair: two posts by different authors
    let view = View { concepts: Rc::new(|_| vec![concept("Tactic", "t-warm", "Warm up the account")]), ..view(&index, Concepts::new()) };
    let entry_of = |id: &str| match id {
        "ke_r1" | "ke_r2" => info("research note", None, Some("Claude (research)"), None),
        "ke_p1" => info("post", None, Some("jason"), None),
        "ke_p2" => info("thread", None, Some("Alex Nguyen"), None),
        _ => None,
    };
    let ids = ids(["ke_r1", "ke_r2", "ke_p1", "ke_p2"]);
    let found = pair_check_candidates(PairCheckCandidatesOptions { entry_of: Some(&entry_of), ..options(&ids, &view) }).await;
    assert!(found.iter().all(|c| c.reason == PairCandidateReason::Shared));
    assert_eq!((&*found[0].a, &*found[0].b), ("ke_p1", "ke_p2"));
    let last = found.last().unwrap();
    assert_eq!((&*last.a, &*last.b), ("ke_r1", "ke_r2"));
    assert_eq!(found.len(), 6);
}

// the task's input: excerpts chosen for relevance

fn side<'a>(guide: &'a GuideFixture, concepts: &'a [KnowledgeConceptRef]) -> PairCheckSide<'a> {
    PairCheckSide { id: guide.id, title: guide.title, body: &guide.body, author: guide.author, handle: None, concepts }
}

/// a long body deep inside which the disagreement sits: the passage is in the prompt, said to be excerpts; a short body is whole
#[rt::test]
async fn a_long_body_is_shown_as_relevant_excerpts_and_a_short_one_whole() {
    let (short, long) = (side(&SHORT_GUIDE, &SHORT_GUIDE_CONCEPTS), side(&LONG_GUIDE, &LONG_GUIDE_CONCEPTS));
    assert!(str16::len(long.body) > PAIR_CHECK_BODY_CHARS && str16::len(short.body) <= PAIR_CHECK_BODY_CHARS);
    let passage = str16::len(&long.body[..long.body.find(GMAIL_PASSAGE).unwrap()]);
    assert!(passage > PAIR_CHECK_BODY_CHARS, "past what any opening-only cut would show");
    let input = pair_check_input(&short, &long, &[]);
    assert!(input.contains(short.body), "the short guide whole");
    assert!(input.contains("11) make an outlook/proton email"));
    assert!(input.contains(GMAIL_PASSAGE), "the Gmail passage of the long guide");
    assert!(re!(r"SECOND ENTRY \(ke_mq74jvvzggnn\)\n=+\nTitle: Step-by-step iPhone setup[^\n]*\nAuthor: [^\n]*\nName it in the note as: [^\n]*\n\(Excerpts chosen for relevance to the other entry[^\n]*\)\n\nStep-by-step phone setup").test(&input));
    assert!(!re!(r"FIRST ENTRY[^]*\(Excerpts chosen[^]*SECOND ENTRY").test(&input), "a whole body is not called excerpts");
    assert!(input.contains("A disagreement in any excerpt counts."));
    assert!(PAIR_CHECK_SYSTEM.contains("passages chosen for their relevance to the other entry"));
    assert!(PAIR_CHECK_SYSTEM.contains("A disagreement in any excerpt counts"));
    // The same either way round, and the same every time.
    assert!(pair_check_input(&long, &short, &[]).contains(GMAIL_PASSAGE));
    assert_eq!(pair_check_input(&short, &long, &[]), input);
}

/// the focus concepts' passages come first
#[rt::test]
async fn the_focus_concepts_passages_come_first() {
    let short = side(&SHORT_GUIDE, &SHORT_GUIDE_CONCEPTS);
    // Lines sharing many words with the short guide fill the budget; one line shares none of its words but names the concept the pair was found through.
    let mut lines: Vec<String> = (0..40)
        .map(|i| format!("Proxy note {i}: buy an isp proxy at iproyal, set socks5 in shadowrocket, check ipqualityscore and scamalytics, warm up 48 hours."))
        .collect();
    lines.insert(25, "Static note: a paid dedicated static VPN gets configured once.".into());
    let body = lines.join("\n");
    let other = PairCheckSide { id: "ke_other", title: "Proxy notes", body: &body, ..Default::default() };
    let focus = [concept("Tactic", "t-static", "Paid dedicated static VPN")];
    assert!(!pair_check_input(&short, &other, &[]).contains("Static note"));
    assert!(pair_check_input(&short, &other, &focus).contains("Static note: a paid dedicated static VPN gets configured once."));
}

// re-asking checks judged on cut text

fn long(id: &str) -> bool {
    id == "ke_long" || id == "ke_long2"
}
fn no_long(_: &str) -> bool {
    false
}
fn asked<'a>(a: &'a str, b: &'a str, verdict: PairCheckVerdict, input_version: Option<i64>) -> PairCheckAsked<'a> {
    PairCheckAsked { a, b, verdict, input_version }
}
/// A stored check with the hashes `h-<id>`; `input_version` 0: none.
fn stored(a: &str, b: &str, verdict: &str, note: &str, input_version: i64) -> Value {
    let mut record = json!({ "a": a, "b": b, "hashA": h(a), "hashB": h(b), "verdict": verdict, "note": note, "checkedAt": "t" });
    if input_version > 0 {
        record["inputVersion"] = input_version.into();
    }
    record
}

/// a consistent or unrelated verdict on input version 1 with a body past the old cut is asked again; short bodies and later versions stand
#[rt::test]
async fn a_version_1_verdict_on_a_cut_body_is_asked_again() {
    let recheck = |a, b, verdict, version| pair_check_needs_recheck(asked(a, b, verdict, version), &long, None);
    assert!(recheck("ke_long", "ke_short", CONSISTENT, None));
    assert!(recheck("ke_long", "ke_short", UNRELATED, Some(1)));
    assert!(recheck("ke_short", "ke_long", UNRELATED, None), "either side");
    assert!(!recheck("ke_short", "ke_short2", CONSISTENT, None), "both whole: nothing was cut");
    assert!(!recheck("ke_long", "ke_short", CONSISTENT, Some(2)));
    assert!(!recheck("ke_long", "ke_short", UNRELATED, Some(PAIR_CHECK_INPUT_VERSION)));
}

/// every contradicts verdict asked before version 5 is asked again once under the current prompt; consistent and unrelated version-2 verdicts stand
#[rt::test]
async fn a_contradicts_verdict_before_version_5_is_asked_again_once() {
    assert_eq!(PAIR_CHECK_INPUT_VERSION, 5);
    let recheck = |verdict, version, reason| pair_check_needs_recheck(asked("ke_a", "ke_b", verdict, version), &no_long, reason);
    assert!(!recheck(CONTRADICTS, Some(5), None), "the current version stands");
    for verdict in [CONSISTENT, UNRELATED] {
        assert!(!recheck(verdict, Some(4), Some(PairCandidateReason::Numbers)), "a version-4 {verdict} verdict stands, even for its numbers");
    }
    for version in [None, Some(1), Some(2), Some(3), Some(4)] {
        assert!(recheck(CONTRADICTS, version, None), "contradicts on version {version:?}");
    }
    for verdict in [CONSISTENT, UNRELATED] {
        assert!(!recheck(verdict, Some(2), None), "{verdict}");
    }

    let root = dir();
    let path = root.join("pair-checks.json");
    let records =
        [stored("ke_a", "ke_b", "contradicts", "n", 2), stored("ke_a", "ke_c", "consistent", "n", 2), stored("ke_b", "ke_c", "unrelated", "n", 2)];
    write_json(&path, &json!({ "version": 1, "checks": records })).await;
    let checks = checks_at(&path, h);
    checks.load().await;
    let index = Rc::new(FakeVectorIndex::new()); // good = 0.5
    let ids = ids(["ke_a", "ke_b", "ke_c"]);
    for (i, id) in ids.iter().enumerate() {
        index.set(id, [around(8, 0, 1 + i, 0.9)]);
    }
    let view = View { concepts: Rc::new(|_| vec![concept("Tactic", "t", "Warm up")]), ..view(&index, Concepts::new()) };
    let is_checked = |pair: &PairKey, _: PairCandidateReason| checks.is_checked(pair, Some(&no_long), None);
    let round = pair_check_candidates(PairCheckCandidatesOptions { is_checked: &is_checked, ..options(&ids, &view) }).await;
    assert_eq!(found(&round), ["ke_a ke_b shared"], "only the contradicts verdict is asked again");
    assert_eq!(checks.get("ke_a", "ke_b").unwrap().verdict, CONTRADICTS, "it shows until the new answer replaces it");
    checks.record(&h_pair("ke_a", "ke_b"), CONSISTENT, Some("B quotes A's guide and agrees with it."), PAIR_CHECK_INPUT_VERSION).await;
    assert!(checks.is_checked(&h_pair("ke_a", "ke_b"), Some(&no_long), None), "asked once");
}

/// the pair is a candidate again once: its new check is recorded on the current version; bounded by the round's limit, tiers first
#[rt::test]
async fn a_pair_asked_again_is_recorded_on_the_current_version() {
    let root = dir();
    let path = root.join("pair-checks.json");
    let records = [
        stored("ke_long", "ke_short", "consistent", "n", 0),
        stored("ke_long2", "ke_short", "contradicts", "n", 3),
        stored("ke_short", "ke_short2", "unrelated", "n", 0),
        stored("ke_long", "ke_long2", "consistent", "n", 2),
    ];
    write_json(&path, &json!({ "version": 1, "checks": records })).await;
    let checks = checks_at(&path, h);
    checks.load().await;
    assert_eq!(
        checks.recheck_entry_ids(),
        ["ke_long", "ke_long2", "ke_short", "ke_short2"],
        "the entries of version-1 consistent/unrelated checks and of the version-3 contradicts"
    );
    let pair = h_pair("ke_long", "ke_short");
    assert!(checks.is_checked(&pair, None, None), "without body lengths: checked, as before");
    assert!(!checks.is_checked(&pair, Some(&long), None), "asked again");
    assert!(checks.is_checked(&h_pair("ke_long", "ke_long2"), Some(&long), None), "version 2");
    assert!(!checks.is_checked(&h_pair("ke_long2", "ke_short"), Some(&long), None), "a version-3 contradicts is asked again (its note calls the sides A and B)");
    assert!(checks.is_checked(&h_pair("ke_short", "ke_short2"), Some(&long), None), "nothing was cut");
    assert_eq!(checks.get("ke_long", "ke_short").unwrap().verdict, CONSISTENT, "the old verdict shows until it is replaced");

    checks.record(&pair, CONTRADICTS, Some("Gmail vs Outlook/Proton."), PAIR_CHECK_INPUT_VERSION).await;
    assert!(checks.is_checked(&pair, Some(&long), None), "asked once");
    checks.flush().await;
    let written = read_json(&path).await;
    let record = written["checks"].as_array().unwrap().iter().find(|c| c["a"] == "ke_long" && c["b"] == "ke_short").unwrap();
    assert_eq!(record["inputVersion"], PAIR_CHECK_INPUT_VERSION);
    let reread = checks_at(&path, h);
    reread.load().await;
    assert!(reread.is_checked(&pair, Some(&long), None), "and after a restart");
    assert!(PAIR_CHECK_V1_BODY_CHARS < PAIR_CHECK_BODY_CHARS);
}

/// re-asks go through the candidates like new pairs: their tier order and the round's limit
#[rt::test]
async fn re_asks_go_through_the_candidates_like_new_pairs() {
    let index = Rc::new(FakeVectorIndex::new()); // good = 0.5
    let mut concepts = Concepts::new();
    let ids: Vec<String> = (0..12).map(|i| format!("ke_{i:02}")).collect();
    for (i, id) in ids.iter().enumerate() {
        index.set(id, [around(16, 0, 1 + i, 0.9)]);
        let mut linked = vec![concept("Tactic", "t-shared", "Shared tactic")];
        match i {
            11 => linked.push(concept("Tactic", "t-48h", "48h")),
            10 => linked.push(concept("Tactic", "t-72h", "72h")),
            _ => {}
        }
        concepts.insert(id.clone(), linked);
    }
    let view = View { contradicting: Rc::new(hours_contradict), ..view(&index, concepts) };
    let root = dir();
    let path = root.join("pair-checks.json");
    // Every pair was checked on version 1 and found consistent; every body is long.
    let mut records = Vec::new();
    for i in 0..ids.len() {
        for j in i + 1..ids.len() {
            records.push(stored(&ids[i], &ids[j], "consistent", "n", 0));
        }
    }
    write_json(&path, &json!({ "version": 1, "checks": records })).await;
    let checks = checks_at(&path, h);
    checks.load().await;
    let limit = PAIR_CHECK_MAX_PER_RUN;
    let is_checked = |pair: &PairKey, _: PairCandidateReason| checks.is_checked(pair, Some(&|_| true), None);
    let round = pair_check_candidates(PairCheckCandidatesOptions { is_checked: &is_checked, limit, ..options(&ids, &view) }).await;
    assert_eq!(round.len(), limit, "{} re-asks, {limit} a round", records.len());
    assert_eq!(found(&round)[0], "ke_10 ke_11 contradicts", "the contradicts tier first");
    let is_checked = |pair: &PairKey, _: PairCandidateReason| checks.is_checked(pair, None, None);
    let without = pair_check_candidates(PairCheckCandidatesOptions { is_checked: &is_checked, limit, ..options(&ids, &view) }).await;
    assert!(without.is_empty(), "without the rule: nothing to ask");
}

// the pair checks' inbox

#[derive(Default)]
struct Recorded(RefCell<Vec<(PairKey, PairCheckVerdict, Option<String>, i64)>>);
#[async_trait(?Send)]
impl PairCheckRecorder for Recorded {
    async fn record(&self, pair: &PairKey, verdict: PairCheckVerdict, note: Option<&str>, input_version: i64) -> Result<()> {
        self.0.borrow_mut().push((pair.clone(), verdict, note.map(str::to_owned), input_version));
        Ok(())
    }
}

async fn write_answer(root: &TempDir, id: &str, answer: &str) {
    write_json(&root.join(&format!("agent_outbox/{id}.answer.json")), &json!({ "task_id": id, "answer": answer })).await;
    fs::write_file(&root.join(&format!("agent_outbox/{id}.done")), "").await.unwrap();
}

/// a task carries both trimmed entries and its pair; an answer left before a restart is recorded, every task file removed
#[rt::test]
async fn an_answer_left_before_a_restart_is_recorded_and_every_task_file_removed() {
    let root = dir();
    let ab = pair("ke_a", "ke_b", "ha", "hb");
    let entry = |id, title, body| PairCheckSide { id, title, body, ..Default::default() };
    let long = "y".repeat(PAIR_CHECK_BODY_CHARS + 500);
    let input = pair_check_input(&entry("ke_a", "Alt pages", "Wait 48 hours."), &entry("ke_b", "Other", &long), &[]);
    assert!(re!(r"FIRST ENTRY \(ke_a\)[\s\S]*Title: Alt pages[\s\S]*Wait 48 hours\.[\s\S]*SECOND ENTRY \(ke_b\)").test(&input));
    assert!(!input.contains(&long) && input.contains("[…]"), "bodies are trimmed");

    let entries = |b| PairCheckTaskEntries { a: entry("ke_a", "A", "x"), b, focus: &[] };
    let answered = write_pair_check_task(root.path(), &ab, entries(entry("ke_b", "B", "y")), now()).await.unwrap();
    let ac = PairKey { b: "ke_c".into(), ..ab.clone() };
    let open = write_pair_check_task(root.path(), &ac, entries(entry("ke_c", "C", "z")), now()).await.unwrap();
    let task = read_json(&root.join(&format!("agent_inbox/{answered}.task.json"))).await;
    assert_eq!(task["step"], PAIR_CHECK_STEP);
    assert_eq!(task["pair"], json!({ "a": "ke_a", "b": "ke_b", "hashA": "ha", "hashB": "hb" }));
    assert_eq!(task["inputVersion"], PAIR_CHECK_INPUT_VERSION);
    write_answer(&root, &answered, r#"{"verdict":"contradicts","note":"48h vs 72h"}"#).await;
    // A task an older build wrote (no input version) and answered before the restart: version 1.
    let legacy = pair("ke_a", "ke_d", "ha", "hd");
    write_json(
        &root.join("agent_inbox/legacy.task.json"),
        &json!({
            "task_id": "legacy", "step": PAIR_CHECK_STEP, "context_label": "pair-check ke_a ke_d", "system": "S", "user": "U",
            "max_tokens": 1024, "timeout_seconds": 0, "created_at": NOW_ISO, "pair": legacy
        }),
    )
    .await;
    write_answer(&root, "legacy", r#"{"verdict":"consistent","note":"Same."}"#).await;

    let recorded = Recorded::default();
    let count = harvest_pair_check_inbox(root.path(), &recorded, &IndexMap::new(), &IndexSet::new()).await.unwrap();
    assert_eq!(count, 2);
    let mut recorded = recorded.0.take();
    recorded.sort_by(|x, y| x.0.b.cmp(&y.0.b));
    assert_eq!(
        recorded,
        [(ab, CONTRADICTS, Some("48h vs 72h".to_owned()), PAIR_CHECK_INPUT_VERSION), (legacy, CONSISTENT, Some("Same.".to_owned()), 1)]
    );
    let left = fs::readdir(&root.join("agent_inbox")).await.unwrap();
    assert!(left.is_empty(), "the open task ({open}) goes too: written again while still worth checking");
    assert!(fs::readdir(&root.join("agent_outbox")).await.unwrap().is_empty());
    let missing = harvest_pair_check_inbox(&root.join("missing"), &Recorded::default(), &IndexMap::new(), &IndexSet::new()).await.unwrap();
    assert_eq!(missing, 0);
}

#[derive(Default)]
struct NameSource(RefCell<Vec<(Value, String)>>);
#[async_trait(?Send)]
impl KnowledgeRoundTaskSource for NameSource {
    fn step(&self) -> &str {
        "cluster-name"
    }
    async fn tasks(&self, _: orq_knowledge_linking_1::knowledge::ports::KnowledgeRoundTaskOptions) -> Result<Vec<KnowledgeRoundTask>> {
        Ok(Vec::new())
    }
    fn validate(&self, value: &Value, _: &Value) -> Option<String> {
        (!json::truthy_opt(value.get("label"))).then(|| "a label".to_owned())
    }
    async fn record(&self, payload: &Value, answer: &str) -> Result<()> {
        self.0.borrow_mut().push((payload.clone(), answer.to_owned()));
        Ok(())
    }
}

/// a round task source's task carries its payload; an answer left before a restart goes to its source only if it validates
#[rt::test]
async fn a_round_task_answer_left_before_a_restart_goes_to_its_source_if_it_validates() {
    let root = dir();
    let write = async |step: &str, label: &str, user: &str, payload: Value| {
        let task = KnowledgeRoundTask { label: label.into(), system: "S".into(), user: user.into(), payload };
        write_round_task(root.path(), step, &task, now()).await.unwrap()
    };
    let good = write("cluster-name", "cluster-name k1", "U1", json!({ "key": "k1" })).await;
    let bad = write("cluster-name", "cluster-name k2", "U2", json!({ "key": "k2" })).await;
    let orphan = write("unknown-step", "x", "U3", json!(1)).await;
    let task = read_json(&root.join(&format!("agent_inbox/{good}.task.json"))).await;
    assert_eq!(task["step"], "cluster-name");
    assert_eq!(task["payload"], json!({ "key": "k1" }));
    for (id, answer) in [(good, r#"{"label":"App Store review"}"#), (bad, r#"{"label":""}"#), (orphan, "{}")] {
        write_answer(&root, &id, answer).await;
    }
    let source = Rc::new(NameSource::default());
    let sources = IndexMap::from([("cluster-name".to_owned(), source.clone() as Rc<dyn KnowledgeRoundTaskSource>)]);
    let count = harvest_pair_check_inbox(root.path(), &Recorded::default(), &sources, &IndexSet::new()).await.unwrap();
    assert_eq!(count, 1);
    assert_eq!(source.0.take(), [(json!({ "key": "k1" }), r#"{"label":"App Store review"}"#.to_owned())]);
    assert!(fs::readdir(&root.join("agent_inbox")).await.unwrap().is_empty());
}

// input version 4: notes name each side

/// the input shows each side's author (handle, else a short title) and the name to call it by; the prompt forbids A and B
#[rt::test]
async fn the_input_names_each_side() {
    let input = pair_check_input(
        &PairCheckSide {
            id: "ke_a",
            title: "Make any phone hit a US audience on TikTok",
            body: "warm it up for 48 hours",
            author: Some("jason"),
            handle: Some("jasonugc"),
            concepts: &[],
        },
        &PairCheckSide { id: "ke_b", title: "Step-by-step iPhone setup: TikTok", body: "post after 1-2 days", handle: Some("@alexn"), ..Default::default() },
        &[],
    );
    assert!(re!(r"FIRST ENTRY \(ke_a\)\n=+\nTitle: [^\n]*\nAuthor: jason @jasonugc\nName it in the note as: jason\n").test(&input), "{input}");
    assert!(re!(r"SECOND ENTRY \(ke_b\)\n=+\nTitle: [^\n]*\nAuthor: @alexn\nName it in the note as: @alexn\n").test(&input), "{input}");
    assert!(input.contains(r#"never "A" or "B""#));
    let same = pair_check_input(
        &PairCheckSide { id: "ke_a", title: "First note: on warm-up", body: "x", author: Some("Claude"), ..Default::default() },
        &PairCheckSide { id: "ke_b", title: "Second note", body: "y", author: Some("claude"), ..Default::default() },
        &[],
    );
    assert!(
        re!("Name it in the note as: “First note”\n[\\s\\S]*Name it in the note as: “Second note”\n").test(&same),
        "the same author on both sides: short titles"
    );
    assert!(PAIR_CHECK_SYSTEM.contains("call each side by the name shown for it"));
    assert!(PAIR_CHECK_SYSTEM.contains("Never call them A and B"));
    assert!(PAIR_CHECK_SYSTEM.contains("different number, duration, quantity or limit for the same step"));
}

/// an answer whose note calls the sides A and B is refused, so the worker answers again
#[rt::test]
async fn a_note_that_calls_the_sides_a_and_b_is_refused() {
    let refused = |verdict: &str, note: &str| validate_pair_check_answer(&json!({ "verdict": verdict, "note": note })).is_some();
    assert!(refused("contradicts", "A says 48 hours. B says 5-7 days."));
    assert!(refused("contradicts", "Both target the US, but A recommends a proxy while B says to self-host."));
    assert!(!refused("contradicts", "jason says to warm up for 48 hours; Ema Totaro says 5-7 days."));
    assert!(!refused("consistent", "Both run A/B tests on the paywall. A residential IP helps both."), "A/B and an article are no sides");
}

/// every stored contradicts verdict below version 5 is asked again once, whatever tier finds the pair, or none, ranked with the contradicts tier
#[rt::test]
async fn a_stored_contradicts_verdict_is_asked_again_though_no_tier_finds_the_pair() {
    let root = dir();
    let path = root.join("pair-checks.json");
    let note = "A says x. B says y.";
    let records =
        [stored("ke_a", "ke_b", "contradicts", note, 4), stored("ke_a", "ke_c", "contradicts", note, 5), stored("ke_b", "ke_c", "consistent", note, 3)];
    write_json(&path, &json!({ "version": 1, "checks": records })).await;
    let checks = checks_at(&path, h);
    checks.load().await;
    assert_eq!(checks.recheck_pairs(), [h_pair("ke_a", "ke_b")]);
    // Far apart, no concept in common: no tier finds the pair.
    let index = Rc::new(FakeVectorIndex::new());
    index.set("ke_a", [axis(8, 0)]);
    index.set("ke_b", [axis(8, 3)]);
    index.set("ke_c", [axis(8, 6)]);
    let view = view(&index, Concepts::new());
    let ids = ids(["ke_a", "ke_b", "ke_c"]);
    let is_checked = |pair: &PairKey, reason: PairCandidateReason| checks.is_checked(pair, Some(&no_long), Some(reason));
    let plain = PairCheckCandidatesOptions { is_checked: &is_checked, ..options(&ids, &view) };
    assert_eq!(pair_check_candidates(plain).await, [], "without the re-asks: nothing");
    let round = pair_check_candidates(PairCheckCandidatesOptions { recheck: &checks.recheck_pairs(), ..plain }).await;
    assert_eq!(found(&round), ["ke_a ke_b contradicts"]);
    checks.record(&h_pair("ke_a", "ke_b"), CONTRADICTS, Some("jason says x; Alex says y."), PAIR_CHECK_INPUT_VERSION).await;
    assert_eq!(checks.recheck_pairs(), [], "asked once");
}

// the numbers tier

/// names that say one thing but for their numbers; number words count; a held subset, two unnumbered names or few shared words do not
#[rt::test]
async fn names_that_differ_in_their_numbers_only() {
    let said = |x: &str, y: &str, unsaid: bool| numbers_only_differ(&claim_numbers(x), &claim_numbers(y), unsaid);
    let differ = |x: &str, y: &str| said(x, y, true);
    assert_eq!(claim_numbers("One new device for each US number/TikTok account").numbers, IndexSet::from(["1".to_owned()]));
    let words = sorted(claim_numbers("Warm up the TikTok account for 5-7 days").words.into_iter().collect());
    assert_eq!(words, ["account", "tiktok", "up", "warm"]);
    assert!(!differ("Use constructor injection for services", "Use dependency injection for services"), "neither names a number");
    assert!(differ("Warm up the TikTok account for 5-7 days", "TikTok account warm-up"), "advice may leave the number unsaid");
    assert!(!said("Warm up the TikTok account for 5-7 days", "TikTok account warm-up", false), "a result or metric without one is the same figure");
    assert!(differ("Warm up the TikTok account for 5-7 days", "Warm up each account for 3 days"));
    assert!(differ("Create TikTok accounts (2–3 maximum per device)", "One new device for each US number/TikTok account"));
    assert!(!differ("3-5 days of warming up", "Warm up each account for 3 days"), "3 is within 3-5: one holds the other's numbers");
    assert!(!differ("Get keywords from 1-2 star reviews of top 30 competitors", "Mine 1-2 star reviews of competitors"));
    assert!(!differ("Warm up the account for 48 hours before posting", "2 posts per account per day"), "too few words in common");
    assert!(!differ("TikTok account warm-up", "Warm up every TikTok account"), "no number on either side");
    assert!(!differ("Warm up for 48 hours", "Warm up for 48 hours"));
}

fn vectors<const N: usize>(vectors: [(&'static str, Vec<f32>); N]) -> Option<Rc<dyn Fn(&str) -> Option<Rc<[f32]>>>> {
    let vectors: HashMap<&str, Rc<[f32]>> = vectors.into_iter().map(|(id, vector)| (id, vector.into())).collect();
    Some(Rc::new(move |id| vectors.get(id).cloned()))
}

/// claim concepts close by concept vector whose numbers differ, on entries by different authors: ranked after opposite advice, before shared claims; a
/// version-3 consistent verdict is asked again for them
#[rt::test]
async fn close_claims_with_other_numbers_are_a_tier_of_their_own() {
    let index = Rc::new(FakeVectorIndex::new()); // good = 0.5
    index.set("ke_alex", [axis(16, 0)]);
    // Below `good` by entry vector: no other tier finds them (whatever the entries' closeness).
    index.set("ke_ema", [around(16, 0, 1, 0.3)]);
    index.set("ke_ema2", [around(16, 0, 2, 0.3)]); // Ema again: the same author
    index.set("ke_jason", [around(16, 0, 3, 0.95)]); // shares a claim with Alex: the shared tier
    index.set("ke_far", [axis(16, 9)]); // its warm-up concept is far from the others by concept vector
    let shared = concept("Tactic", "t-shared", "Factory reset the iPhone");
    let view = View {
        concept_vector: vectors([
            ("t-warm", axis(8, 0)),
            ("t-warm57", around(8, 0, 1, 0.95)),
            ("t-warm3", around(8, 0, 2, 0.93)),
            ("t-warm48", axis(8, 5)),
            ("t-shared", axis(8, 7)),
        ]),
        ..view(
            &index,
            concepts([
                ("ke_alex", vec![concept("Tactic", "t-warm", "TikTok account warm-up"), shared.clone()]),
                ("ke_ema", vec![concept("Tactic", "t-warm57", "Warm up the TikTok account for 5-7 days")]),
                ("ke_ema2", vec![concept("Tactic", "t-warm3", "Warm up each TikTok account for 3 days")]),
                ("ke_jason", vec![shared]),
                ("ke_far", vec![concept("Tactic", "t-warm48", "Warm up the TikTok account for 48 hours")]),
            ]),
        )
    };
    let entry_of = |id: &str| {
        let author = match id {
            "ke_alex" => "Alex",
            "ke_ema" | "ke_ema2" => "Ema",
            "ke_jason" => "jason",
            _ => "Far",
        };
        info("post", None, Some(author), None)
    };
    let ids = index.embedded_ids();
    let base = PairCheckCandidatesOptions { entry_of: Some(&entry_of), ..options(&ids, &view) };
    let all = pair_check_candidates(base).await;
    assert_eq!(
        found(&all),
        ["ke_alex ke_ema numbers", "ke_alex ke_ema2 numbers", "ke_alex ke_jason shared"],
        "not Ema with Ema (one author), not the 48 hours (far by concept vector)"
    );
    assert_eq!(sorted_focus(&all[0]), ["t-warm", "t-warm57"], "the two numbers' passages first");
    // A version-3 consistent check of a pair found for its numbers is asked again; any other stands.
    let recheck = |version, reason| pair_check_needs_recheck(asked("ke_alex", "ke_ema", CONSISTENT, Some(version)), &no_long, Some(reason));
    assert!(recheck(3, PairCandidateReason::Numbers));
    assert!(!recheck(3, PairCandidateReason::Shared));
    assert!(!recheck(4, PairCandidateReason::Numbers), "asked once");
    let is_checked = |pair: &PairKey, reason: PairCandidateReason| pair.b != "ke_ema" || !recheck(3, reason);
    let checked = pair_check_candidates(PairCheckCandidatesOptions { is_checked: &is_checked, ..base }).await;
    assert_eq!(found(&checked), ["ke_alex ke_ema numbers"]);
    let without_vectors = View { concept_vector: None, ..view.clone() };
    let plain = pair_check_candidates(PairCheckCandidatesOptions { view: &without_vectors, ..base }).await;
    assert_eq!(plain.iter().map(|c| c.reason).collect::<Vec<_>>(), [PairCandidateReason::Shared], "without concept vectors: no numbers tier");
}

/// claims that answer the same question with different figures are candidates though their names differ, whatever their concept vectors; never the same
/// figures or one author
#[rt::test]
async fn claims_that_answer_the_same_question_with_other_figures_are_candidates() {
    let index = Rc::new(FakeVectorIndex::new()); // good = 0.5
    for (i, id) in ["ke_jason", "ke_evgeniy", "ke_yanme", "ke_jason2", "ke_alex"].into_iter().enumerate() {
        index.set(id, [axis(16, i)]);
    }
    let asked: Rc<RefCell<Vec<String>>> = Rc::default();
    let log = asked.clone();
    let view = View {
        // Far apart by concept vector: only the same-question rule pairs them.
        concept_vector: vectors([("t-48h", axis(8, 0)), ("t-35d", axis(8, 1)), ("t-3d", axis(8, 2)), ("t-2d", axis(8, 3)), ("t-posts", axis(8, 4))]),
        same_question: Some(Rc::new(move |a, b| {
            log.borrow_mut().push(format!("{} {}", a.id, b.id));
            let warm_up = ["t-48h", "t-35d", "t-3d", "t-2d"];
            warm_up.contains(&&*a.id) && warm_up.contains(&&*b.id)
        })),
        ..view(
            &index,
            concepts([
                ("ke_jason", vec![concept("Tactic", "t-48h", "Warm up the account for 48 hours before posting")]),
                ("ke_evgeniy", vec![concept("Tactic", "t-35d", "3-5 days of warming up")]),
                ("ke_yanme", vec![concept("Tactic", "t-3d", "3 days of warming up")]), // within 3-5: no different figure
                ("ke_jason2", vec![concept("Tactic", "t-2d", "Two days of warming up")]), // jason again
                ("ke_alex", vec![concept("Tactic", "t-posts", "2 posts per day")]),    // another question
            ]),
        )
    };
    let entry_of = |id: &str| {
        let author = match id {
            "ke_jason" | "ke_jason2" => "jason",
            "ke_evgeniy" => "Evgeniy",
            "ke_yanme" => "yanme",
            _ => "Alex",
        };
        info("post", None, Some(author), None)
    };
    let ids = index.embedded_ids();
    let base = PairCheckCandidatesOptions { entry_of: Some(&entry_of), ..options(&ids, &view) };
    let candidates = pair_check_candidates(base).await;
    assert_eq!(
        sorted(found(&candidates)),
        ["ke_evgeniy ke_jason numbers", "ke_evgeniy ke_jason2 numbers", "ke_jason ke_yanme numbers", "ke_jason2 ke_yanme numbers"],
        "not jason with jason (one author), not 3 within 3-5, not the posts (another question)"
    );
    assert_eq!(sorted_focus(candidates.iter().find(|c| c.b == "ke_jason").unwrap()), ["t-35d", "t-48h"]);
    assert!(!asked.borrow().iter().any(|pair| pair == "t-35d t-3d" || pair == "t-3d t-35d"), "the same figures are never asked about");
    let without_rule = View { same_question: None, ..view.clone() };
    let without = pair_check_candidates(PairCheckCandidatesOptions { view: &without_rule, ..base }).await;
    assert_eq!(without, [], "without the rule: names that differ beyond their numbers are no candidates");
}
