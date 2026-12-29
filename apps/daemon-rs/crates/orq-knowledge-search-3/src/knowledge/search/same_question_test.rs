//! Port of apps/daemon/src/knowledge/search/same-question.test.ts
use super::test_fakes::{FakeStore, load_graph, node};
use super::test_kit::{graph_over, sorted, strings};
use indexmap::IndexSet;
use orq_knowledge_search_1::knowledge::search::concept_families::KnowledgeConceptFamilyLookup;
use orq_knowledge_search_1::knowledge::search::graph::KnowledgeGraph;
use orq_knowledge_search_1::knowledge::search::same_question::{
    SAME_QUESTION_MIN_SIMILARITY, SameQuestion, SameQuestionConcept, answered_elsewhere_test, compound_main_step, concepts_by_type, names_topic,
    question_words, same_question_by_vectors, same_question_with_families,
};
use rt::json::Value;
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

fn concept(id: &str, r#type: &str, name: &str) -> SameQuestionConcept {
    SameQuestionConcept { id: id.into(), r#type: r#type.into(), name: name.into() }
}
fn tactic(id: &str, name: &str) -> SameQuestionConcept {
    concept(id, "Tactic", name)
}
fn set(words: &[&str]) -> IndexSet<String> {
    strings(words).into_iter().collect()
}

/// question words: forms folded; numbers, units, action words and words common to many names left out
#[test]
fn question_words_of_a_name() {
    let words = |name: &str, common: &[&str]| sorted(question_words(name, &set(common)));
    assert_eq!(words("Warm up the account for 48 hours before posting", &["account", "post"]), ["warm"]);
    assert_eq!(words("3-5 days of warming up", &[]), ["warm"], "warming and warm meet; days is a unit");
    assert_eq!(words("Remove the SIM card and stay on VPN 24/7", &["card"]), ["sim", "vpn"]);
    assert_eq!(words("Use an erased iPhone", &[]), ["eras", "iphon"], "erased and erase meet");
    let numbered = words("One new device for each US number/TikTok account", &["new", "device", "tiktok", "account"]);
    assert!(numbered.is_empty(), "a number counts, it names no subject");
}

/// the fallback rule: one type, concept vectors at the bar, and a telling name word in common
#[test]
fn the_fallback_rule() {
    let similarity = |x: &str, y: &str| match (x.min(y), x.max(y)) {
        ("a", "b") => Some(SAME_QUESTION_MIN_SIMILARITY),
        ("a", "c") => Some(0.99),
        ("a", "d") => Some(SAME_QUESTION_MIN_SIMILARITY - 0.001),
        _ => None,
    };
    let warm48 = tactic("a", "Warm up the account for 48 hours before posting");
    let common = set(&["account", "post"]);
    let same = |other: &SameQuestionConcept| same_question_by_vectors(&warm48, other, &similarity, &common);
    assert!(same(&tactic("b", "3-5 days of warming up")));
    assert!(!same(&tactic("c", "2 posts per account per day")), "close, but only common words and units in common");
    assert!(!same(&tactic("d", "Warm up each account for 3 days")), "below the bar");
    assert!(!same(&concept("b", "Result", "3-5 days of warming up")), "another type");
    assert!(!same(&tactic("x", "Warm up for a week")), "no vectors: no answer");
    assert!(same_question_by_vectors(&warm48, &warm48, &|_, _| None, &common), "a concept answers its own question");
}

/// concept families decide for their members, the fallback for concepts in none
#[test]
fn families_decide_for_their_members() {
    let family_of = |id: &str| -> Option<Rc<[String]>> {
        let families = [["w48", "w35"], ["d23", "d5"]];
        families.iter().find(|family| family.contains(&id)).map(|family| strings(family).into())
    };
    let asked: Rc<RefCell<Vec<String>>> = Rc::default();
    let seen = asked.clone();
    let fallback: SameQuestion = Rc::new(move |a, b| {
        seen.borrow_mut().push(format!("{}|{}", a.id, b.id));
        true
    });
    let rule = same_question_with_families(Rc::new(family_of), fallback);
    let w48 = tactic("w48", "Warm up for 48 hours");
    assert!(rule(&w48, &tactic("w35", "3-5 days of warming up")), "one family");
    assert!(!rule(&w48, &tactic("d5", "5 accounts per iPhone")), "two families: different questions, whatever the fallback says");
    assert!(asked.borrow().is_empty());
    assert!(rule(&w48, &tactic("lone", "Scroll 15-30 min")), "a concept in no family: the fallback");
    assert_eq!(*asked.borrow(), ["w48|lone"]);
}

/// a compound's main step: before a colon, else its first part without a trailing qualifier; none for one part
#[test]
fn a_compounds_main_step() {
    let step = |name: &str| compound_main_step(name);
    assert_eq!(step("Create a new iCloud account with fresh Gmail and Apple ID").as_deref(), Some("Create a new iCloud account"));
    assert_eq!(step("Remove the SIM card and stay on VPN 24/7").as_deref(), Some("Remove the SIM card"));
    let system = "UGC and slideshows system: research, make a lot, kill losers, remake winners";
    assert_eq!(step(system).as_deref(), Some("UGC and slideshows system"));
    assert_eq!(step("Remove the SIM card and reply at 18:00").as_deref(), Some("Remove the SIM card"), "a time's colon ends no step");
    assert_eq!(step("Post at 18:00: hook first, then the offer").as_deref(), Some("Post at 18:00"));
    assert_eq!(step("Use an erased iPhone"), None);
    assert_eq!(step("Show up on both ChatGPT and Gemini"), None, "an \"and\" between names joins no steps");
    let parentheses = step("Install a VPN (NordVPN, Los Angeles or San Francisco) before downloading TikTok");
    assert_eq!(parentheses, None, "parentheses never split");
}

/// a concept names a topic when two or more of its words, half of them, are the topic's
#[test]
fn a_concept_names_a_topic() {
    let title = "How to create a US TikTok account and target only the US (7 steps)";
    assert!(names_topic("Making a US-based TikTok account", title), "an entry's title");
    assert!(names_topic("Targeting US users on TikTok", "US TikTok account targeting"), "a cluster's label");
    assert!(!names_topic("Warm up the TikTok account for 5-7 days", "US TikTok account targeting"), "a claim made under the topic");
    assert!(!names_topic("TikTok", "US TikTok account targeting"), "one word is no topic");
}

/// answered elsewhere: another entry's concept of the type answers the same question, or names a compound's main step
#[test]
fn answered_elsewhere() {
    let of = |id: &str| match id {
        "ke_ema" => vec![
            tactic("t-icloud", "Create a US iCloud account using a virtual number via TextMe"),
            concept("r-warm", "Result", "Warm-up length"),
        ],
        "ke_claude" => vec![tactic("t-nosim", "No SIM in the phone"), tactic("t-real", "Warm up by hand like a real user")],
        _ => Vec::new(),
    };
    let others = concepts_by_type(["ke_ema", "ke_claude"], of);
    assert_eq!(sorted(others.keys()), ["result", "tactic"]);
    let rule: SameQuestion = Rc::new(|a, b| a.id == "t-sim" && b.id == "t-real");
    let common = Rc::new(set(&["account", "new", "card"]));
    let answered = answered_elsewhere_test(others.clone(), Some(rule), common.clone());
    let simulate = tactic("t-sim", "Simulate real user behavior");
    let sim_vpn = tactic("t-simvpn", "Remove the SIM card and stay on VPN 24/7");
    assert!(answered(&simulate, None), "the rule");
    assert!(answered(&tactic("t-gmail", "Create a new iCloud account with fresh Gmail and Apple ID"), None), "its iCloud account step");
    assert!(answered(&sim_vpn, None), "its SIM step");
    assert!(!answered(&tactic("t-sim1", "Remove the SIM card"), None), "one part: words alone are no answer");
    assert!(!answered(&tactic("t-five", "Do it daily, then weekly"), None), "a main step with no telling word");
    assert!(!answered(&concept("t-sim", "Result", "Simulate real user behavior"), None), "the rule is asked of the same type only");
    // Only concepts on another entry count (`elsewhere`), and no rule (nothing can answer) asks nothing.
    assert!(!answered(&simulate, Some(&|other| other.id != "t-real")));
    assert!(!answered(&sim_vpn, Some(&|other| other.id != "t-nosim")));
    let unasked = answered_elsewhere_test(others, None, common);
    assert!(!unasked(&simulate, None));
    assert!(unasked(&sim_vpn, None), "the main step needs no rule");
}

async fn loaded(nodes: &[(&str, &str, &str)]) -> Rc<KnowledgeGraph> {
    let graph = graph_over(&FakeStore::new());
    let nodes: Vec<Value> = nodes.iter().map(|(id, name, file)| node(id, name, &strings([file]), json!({}))).collect();
    load_graph(&graph, &nodes, &[]).await.unwrap();
    graph
}
const W48: (&str, &str, &str) = ("tactic-w48", "Warm up the account for 48 hours before posting", "ke_jason00000000.md");
const W35: (&str, &str, &str) = ("tactic-w35", "3-5 days of warming up", "ke_evgeniy000000.md");

/// the graph answers with the injected rule, else the fallback over concept merges' vectors; both move the backing revision
#[rt::test]
async fn the_graph_answers_with_the_injected_rule() {
    const P2: (&str, &str, &str) = ("tactic-p2", "Buy 3 used iPhones (~$100 each)", "ke_yanme000000000.md");
    let graph = loaded(&[W48, W35, P2]).await;
    let [w48, w35, p2] = [W48, W35, P2].map(|(id, name, _)| tactic(id, name));
    assert!(!graph.same_question(&w48, &w35), "no vectors yet: none");
    assert!(!graph.answers_same_questions(), "callers need not ask");
    let before = graph.backing_revision();
    graph.set_concept_similarity(Some(Rc::new(|_, _| Some(0.95))));
    assert!(graph.backing_revision() > before);
    assert!(graph.answers_same_questions());
    assert!(graph.same_question(&w48, &w35));
    assert!(!graph.same_question(&w48, &p2), "no telling word in common");
    let revision = graph.backing_revision();
    graph.set_same_question(Some(Rc::new(|a, b| a.id == b.id || (a.id == "tactic-w48" && b.id == "tactic-p2"))));
    assert!(graph.backing_revision() > revision);
    assert!(graph.same_question(&w48, &p2), "the injected rule");
    assert!(!graph.same_question(&w48, &w35), "only the injected rule");
    graph.set_same_question(None);
    assert!(graph.same_question(&w48, &w35), "the fallback again");
}

/// Families the test regroups.
struct Groups {
    groups: RefCell<Vec<Vec<String>>>,
    revision: Cell<i64>,
}
impl KnowledgeConceptFamilyLookup for Groups {
    fn family_of(&self, concept_id: &str) -> Option<Rc<[String]>> {
        self.groups.borrow().iter().find(|group| group.iter().any(|id| id == concept_id)).map(|group| group.clone().into())
    }
    fn revision(&self) -> i64 {
        self.revision.get()
    }
}

/// concept families drive the graph's rule: members of one family match, different families don't, others fall back; a regrouping moves the backing
/// revision
#[rt::test]
async fn concept_families_drive_the_graphs_rule() {
    const ERASED: (&str, &str, &str) = ("tactic-erased", "Use an erased iPhone", "ke_evgeniy000000.md");
    const RESET: (&str, &str, &str) = ("tactic-reset", "Factory reset the iPhone", "ke_alex0000000000.md");
    let graph = loaded(&[W48, ERASED, RESET, W35]).await;
    graph.set_concept_similarity(Some(Rc::new(|_, _| Some(0.95))));
    let [w48, w35, erased, reset] = [W48, W35, ERASED, RESET].map(|(id, name, _)| tactic(id, name));
    let families = Rc::new(Groups { groups: RefCell::new(vec![strings(["tactic-erased", "tactic-reset"])]), revision: Cell::new(1) });
    graph.set_concept_families(Some(families.clone()));
    assert!(graph.same_question(&erased, &reset), "one family, though no telling word in common");
    assert!(!graph.same_question(&erased, &w48), "a family member and a concept outside it");
    assert!(graph.same_question(&w48, &w35), "both outside any family: the vector fallback");
    let before = graph.backing_revision();
    families.groups.borrow_mut().extend([strings(["tactic-w48"]), strings(["tactic-w35"])]);
    families.revision.set(2);
    assert_ne!(graph.backing_revision(), before, "a regrouping invalidates insights' cache");
    assert!(!graph.same_question(&w48, &w35), "two different families");
    graph.set_concept_families(None);
    assert!(graph.same_question(&w48, &w35), "no families: the vector fallback again");
}
