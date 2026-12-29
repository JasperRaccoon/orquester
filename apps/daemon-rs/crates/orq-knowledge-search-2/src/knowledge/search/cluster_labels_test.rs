//! What cluster-labels.test.ts leaves out: odd answers, and writes that wait or fail. That file is ported in `orq-knowledge-search-3` (it needs
//! its fakes). The expected answers are what the TS module gives.
use super::{
    ClusterDescription, KnowledgeClusterLabels, KnowledgeClusterLabelsOptions, KnowledgeClusterLabelsPort, cluster_key, cluster_name_input,
    parse_cluster_label_answer, validate_cluster_label_answer,
};
use orq_knowledge_linking_1::knowledge::ports::KnowledgeRoundTaskSource;
use orq_knowledge_linking_1::knowledge::store::errors::KnowledgeLogger;
use rt::json::Value;
use rt::testing::temp_dir;
use rt::{fs, json};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

fn strings<const N: usize>(items: [&str; N]) -> Vec<String> {
    items.map(str::to_owned).to_vec()
}

/// Lengths are UTF-16 units, spaces JavaScript's, and a name compares without case, accents, "@", possessives or apostrophes.
#[test]
fn odd_answers() {
    let long = "x".repeat(20);
    let quotes = Some("\"label\" must have no quotes and be one line.");
    let length = Some("\"label\" must be at most 40 characters.");
    let words = Some("\"label\" must be a topic name of 2 to 5 words.");
    let name = Some("\"label\" must name the topic, not an author, a product, a tool or another brand alone.");
    for (label, forbidden, expected) in [
        ("App Store's rules", "", None),
        ("the best rules'", "", None),
        ("the best rule'", "", quotes),
        ("the best rule’ ", "", quotes),
        ("the 'best rules", "", quotes),
        ("a\tb", "", quotes),
        ("Día uno", "", None),
        ("日本 語", "", None),
        ("— ❤️", "", Some("\"label\" must name the topic in words.")),
        (&format!("{long} {}", "😀".repeat(10)), "", length),
        (&format!("{long} {}", "y".repeat(20)), "", length),
        (&format!("{long} {}", "y".repeat(19)), "", None),
        ("a\u{a0}b", "", None),
        ("a\u{2028}b", "", None),
        ("a\u{85}b", "", words),
        ("\u{feff}a b\u{feff}", "", None),
        ("The Verge", "@@the-verge", name),
        ("Café Olé", "cafe ole", name),
        ("Rock n Roll", "Rock ’n’ Roll", name),
        ("İstanbul guide", "istanbul GUIDE", name),
    ] {
        assert_eq!(validate_cluster_label_answer(&json!({ "label": label }), &strings([forbidden])).as_deref(), expected, "{label:?}");
    }
    let shape = "The answer must be a JSON object {\"label\": \"<topic name>\"}.";
    for (answer, expected) in [
        ("[]", shape),
        ("null", shape),
        ("{}", "\"label\" must be a string."),
        (r#"{"label":"  "}"#, "\"label\" must not be empty."),
        (r#"{"b":1,"label":"x","2":0,"a":1,"c":3}"#, "The answer has keys it must not have (2, b, a): only \"label\"."),
    ] {
        assert_eq!(validate_cluster_label_answer(&json::parse(answer).unwrap(), &[]).as_deref(), Some(expected), "{answer}");
    }
    assert_eq!(parse_cluster_label_answer(r#"{"label":"  a \u00a0 b\u3000c "}"#, &[]).as_deref(), Some("a b c"));
    assert_eq!(parse_cluster_label_answer(r#"{"label":"a b","label":"c d"}"#, &[]).as_deref(), Some("c d"));
    assert_eq!(parse_cluster_label_answer(r#"{"label":"a b"} x"#, &[]), None);
}

/// A key is the hash of the ids in UTF-16 order, each once; titles go on one line each.
#[test]
fn keys_and_input() {
    assert_eq!(cluster_key(&strings(["b", "a", "b", "\u{ffff}", "😀"])), "93c6f3cb2bf7d2daff49d12e");
    let input = cluster_name_input(&ClusterDescription { titles: strings([" a\n b "]), ..Default::default() });
    let expected =
        "ENTRY TITLES (1)\n- a b\n\nSHARED CONCEPTS\n- (none)\n\nName the topic these entries share. Answer with the JSON object only.";
    assert_eq!(input, expected);
}

#[derive(Default)]
struct Lines(RefCell<Vec<String>>);
impl KnowledgeLogger for Lines {
    fn warn(&self, line: &str) {
        self.0.borrow_mut().push(line.to_owned());
    }
    fn error(&self, line: &str) {
        self.warn(line);
    }
}

fn labels(path: String, logger: Rc<Lines>) -> Rc<KnowledgeClusterLabels> {
    KnowledgeClusterLabels::new(KnowledgeClusterLabelsOptions {
        path,
        describe: Rc::new(|_| None),
        refresh: None,
        limit: None,
        now: None,
        logger: Some(logger),
    })
}
fn payload(members: &[String]) -> Value {
    json!({ "key": cluster_key(members), "members": members, "forbidden": [] })
}

/// Two labels recorded at once are written one after the other: the second write does not undo the first.
#[rt::test]
async fn labels_recorded_at_once_are_all_kept() {
    let dir = temp_dir("kg-cluster-labels-");
    let path = dir.join("cluster-labels.json");
    let labels = labels(path.clone(), Rc::default());
    let (a, b) = (strings(["a1", "a2", "a3"]), strings(["b1", "b2", "b3"]));
    let answers = [(payload(&a), r#"{"label":"Topic one"}"#), (payload(&b), r#"{"label":"Topic two"}"#)];
    let recorded = answers.map(|(payload, answer)| {
        let labels = labels.clone();
        rt::spawn(async move { labels.record(&payload, answer).await })
    });
    for one in recorded {
        one.await.unwrap();
    }
    let file = json::parse(&fs::read_file_to_string(&path).await.unwrap()).unwrap();
    let written: Vec<&Value> = file["labels"].as_array().unwrap().iter().map(|record| &record["label"]).collect();
    assert_eq!(written, ["Topic one", "Topic two"]);
    let shown = |ids: &[String]| labels.label_for(ids, &|_| false).map(|named| named.label);
    assert_eq!((shown(&a).as_deref(), shown(&b).as_deref()), (Some("Topic one"), Some("Topic two")));
}

/// A label that cannot be saved is logged and not taken; the change listeners are told all the same, and the next label is saved.
#[rt::test]
async fn a_label_that_cannot_be_saved_is_logged() {
    let dir = temp_dir("kg-cluster-labels-");
    let blocked = dir.join("blocked");
    fs::write_file(&blocked, "").await.unwrap();
    let lines = Rc::new(Lines::default());
    let labels = labels(format!("{blocked}/cluster-labels.json"), lines.clone());
    let changes = Rc::new(Cell::new(0));
    let counted = changes.clone();
    labels.on_change(Rc::new(move || counted.set(counted.get() + 1)));
    let ids = strings(["a1", "a2", "a3"]);
    labels.request(std::slice::from_ref(&ids));

    labels.record(&payload(&ids), r#"{"label":"Topic one"}"#).await.unwrap();
    let logged = format!("knowledge: a cluster label could not be saved (Error: EEXIST: file already exists, mkdir '{blocked}')");
    assert_eq!(*lines.0.borrow(), [logged]);
    assert_eq!((labels.label_for(&ids, &|_| false), labels.revision(), changes.get()), (None, 0, 1));
    assert_eq!(labels.waiting(), std::slice::from_ref(&ids), "it still waits for a name");

    fs::rm(&blocked, fs::RmOptions::FORCE).await.unwrap();
    labels.record(&payload(&ids), r#"{"label":"Topic one"}"#).await.unwrap();
    assert_eq!(labels.label_for(&ids, &|_| false).map(|named| named.label).as_deref(), Some("Topic one"));
    assert_eq!((labels.revision(), changes.get(), labels.waiting().len()), (1, 2, 0));
}
