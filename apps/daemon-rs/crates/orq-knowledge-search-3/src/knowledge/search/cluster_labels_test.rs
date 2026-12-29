//! Port of apps/daemon/src/knowledge/search/cluster-labels.test.ts
use super::test_fakes::{FakeStore, silent_logger};
use super::test_kit::{graph_over, only, similarity_options, strings};
use orq_api_5::api_pkg::{KnowledgeSimilarityGraphResponse, KnowledgeVisibility};
use orq_knowledge_linking_1::knowledge::ports::{KnowledgeRoundTask, KnowledgeRoundTaskOptions, KnowledgeRoundTaskSource};
use orq_knowledge_search_1::knowledge::search::fake_vector_index::{FakeVectorIndex, around, axis};
use orq_knowledge_search_1::knowledge::search::visibility::{KnowledgeScope, knowledge_scope};
use orq_knowledge_search_2::knowledge::search::cluster_labels::{
    CLUSTER_NAME_STEP, CLUSTER_NAME_SYSTEM, ClusterDescription, ClusterDescriptionConcept, KnowledgeClusterLabels,
    KnowledgeClusterLabelsOptions, KnowledgeClusterLabelsPort, cluster_key, cluster_name_input, parse_cluster_label_answer, validate_cluster_label_answer,
};
use orq_knowledge_search_2::knowledge::search::similarity::{KnowledgeSimilarity, KnowledgeSimilarityGraphOptions};
use rt::json::{self, Value};
use rt::testing::{TempDir, temp_dir};
use rt::{date, fs, re};
use serde_json::json;
use std::cell::Cell;
use std::rc::Rc;

fn members(prefix: &str, n: usize) -> Vec<String> {
    (0..n).map(|i| format!("ke_{prefix}{i}")).collect()
}
fn paywall() -> Vec<ClusterDescriptionConcept> {
    vec![ClusterDescriptionConcept { name: "Paywall".into(), r#type: "Tactic".into() }]
}
fn named(label: &str) -> String {
    json::stringify(&json!({ "label": label }))
}

struct Labels {
    port: Rc<KnowledgeClusterLabels>,
    path: String,
    dir: TempDir,
    refreshed: Rc<Cell<usize>>,
}
type Describe = Rc<dyn Fn(&[String]) -> Option<ClusterDescription>>;

/// The labels over a file with this text (`None`: no file).
async fn labels_with(file: Option<String>, describe: Option<Describe>, limit: Option<usize>) -> Labels {
    let dir = temp_dir("kg-cluster-labels-");
    let path = dir.join("cluster-labels.json");
    if let Some(file) = file {
        fs::write_file(&path, file).await.unwrap();
    }
    let refreshed = Rc::new(Cell::new(0));
    let counted = refreshed.clone();
    let port = KnowledgeClusterLabels::new(KnowledgeClusterLabelsOptions {
        path: path.clone(),
        describe: describe.unwrap_or_else(|| {
            Rc::new(|ids| {
                let titles = ids.iter().map(|id| format!("Title of {id}")).collect();
                Some(ClusterDescription { titles, concepts: paywall(), forbidden: strings(["Candy Crush", "@jasonugc"]) })
            })
        }),
        refresh: Some(Rc::new(move || {
            counted.set(counted.get() + 1);
            Box::pin(async { Ok(()) })
        })),
        limit,
        now: Some(Rc::new(|| date::Date::new(date::parse("2026-10-27T12:00:00.000Z")))),
        logger: Some(silent_logger()),
    });
    port.load().await;
    Labels { port, path, dir, refreshed }
}
async fn labels() -> Labels {
    labels_with(None, None, None).await
}
impl Labels {
    async fn read(&self) -> String {
        fs::read_file_to_string(&self.path).await.unwrap()
    }
    async fn tasks(&self) -> Vec<KnowledgeRoundTask> {
        self.port.tasks(KnowledgeRoundTaskOptions::default()).await.unwrap()
    }
    fn label_for(&self, ids: &[String], hidden: &dyn Fn(&str) -> bool) -> Option<String> {
        self.port.label_for(ids, hidden).map(|label| label.label)
    }
    fn label(&self, ids: &[String]) -> Option<String> {
        self.label_for(ids, &|_| false)
    }
    /// Counts the `on_work` calls.
    fn work(&self) -> Rc<Cell<usize>> {
        let work = Rc::new(Cell::new(0));
        let counted = work.clone();
        self.port.on_work(Rc::new(move || counted.set(counted.get() + 1))).expect("the source says when it has work");
        work
    }
}
fn task_labels(tasks: &[KnowledgeRoundTask]) -> Vec<&str> {
    tasks.iter().map(|task| task.label.as_str()).collect()
}
fn name_task(ids: &[String]) -> String {
    format!("{CLUSTER_NAME_STEP} {}", cluster_key(ids))
}

/// answers: exactly {label}, 2–5 words, ≤ 40 characters, no quotes, never an author or a brand alone; bad JSON refused
#[test]
fn answers_are_validated() {
    let forbidden = strings(["Candy Crush", "@jasonugc", "App Store Preflight", "Яндекс Директ", "小紅書"]);
    // An apostrophe is no quote.
    for label in [
        "Paywall pricing",
        "App Store review rules",
        "Apple's review rules",
        "Founders' pricing",
        "App Store’s review",
        "Don't-miss growth tactics",
        "Реклама у блогеров",
        "広告 戦略",
        "広告戦略",
        "การตลาดออนไลน์",
    ] {
        assert_eq!(validate_cluster_label_answer(&json!({ "label": label }), &forbidden), None, "{label}");
    }
    for bad in [
        json!(null),
        json!([]),
        json!({ "label": 3 }),
        json!({ "label": "" }),
        json!({ "label": "ChatGPT" }),
        json!({ "label": "One two three four five six" }),
        json!({ "label": "A label that is far too long for a cluster name" }),
        json!({ "label": "\"Paywall pricing\"" }),
        json!({ "label": "'Paywall pricing'" }),
        json!({ "label": "‘Paywall pricing’" }),
        json!({ "label": "Candy  crush" }),
        json!({ "label": "Candy Crush's" }),
        json!({ "label": "@JasonUGC" }),
        json!({ "label": "App Store Preflight" }),
        json!({ "label": "яндекс директ" }),
        json!({ "label": "Реклама" }),
        json!({ "label": "小紅書" }),
        json!({ "label": "広" }),
        json!({ "label": "広告の戦略".repeat(9) }),
        json!({ "label": "❤️ 🔥" }),
        json!({ "label": "Paywall pricing", "extra": 1 }),
    ] {
        assert!(validate_cluster_label_answer(&bad, &forbidden).is_some(), "{bad}");
    }
    assert_eq!(parse_cluster_label_answer(r#"{"label": " User   retention "}"#, &[]).as_deref(), Some("User retention"));
    assert_eq!(parse_cluster_label_answer("{label: x}", &[]), None);
    assert_eq!(parse_cluster_label_answer(r#"{"label": "Candy Crush"}"#, &forbidden), None);
}

/// the task shows the titles and shared concepts; the instructions ask for {label}
#[test]
fn the_task_shows_titles_and_shared_concepts() {
    let input = cluster_name_input(&ClusterDescription {
        titles: strings(["Paywall A/B tests", "Annual vs weekly plans"]),
        concepts: paywall(),
        forbidden: Vec::new(),
    });
    assert_eq!(
        input,
        "ENTRY TITLES (2)\n- Paywall A/B tests\n- Annual vs weekly plans\n\nSHARED CONCEPTS\n- Paywall (Tactic)\n\n\
         Name the topic these entries share. Answer with the JSON object only."
    );
    assert!(re!(r#"\{"label": "<topic name>"\}"#).test(CLUSTER_NAME_SYSTEM));
}

/// clusters of 3+ are queued once, asked largest first up to the cap, named once; a label is reused while 80% of the members stay
#[rt::test]
async fn clusters_are_queued_asked_and_named_once() {
    let h = labels_with(None, None, Some(2)).await;
    let work = h.work();
    let (big, mid, small) = (members("a", 5), members("b", 4), members("c", 3));
    let with = |ids: &[String], more: &[&str]| -> Vec<String> { ids.iter().cloned().chain(strings(more)).collect() };
    h.port.request(&[small.clone(), big.clone(), mid.clone(), members("d", 2)]);
    assert_eq!(work.get(), 1);
    h.port.request(&[small.clone(), big.clone(), mid.clone()]);
    assert_eq!(work.get(), 1, "already queued: no new work");
    assert_eq!(h.port.waiting().len(), 3, "the pair is too small");
    let tasks = h.tasks().await;
    assert_eq!(h.refreshed.get(), 1, "the clusters are drawn before a round takes its tasks");
    assert_eq!(task_labels(&tasks), [name_task(&big), name_task(&mid)]);
    assert!(re!(r"ENTRY TITLES \(5\)\n- Title of ke_a0").test(&tasks[0].user));
    assert_eq!(tasks[0].system, CLUSTER_NAME_SYSTEM);
    // A cluster rounds gave up on naming is skipped; the next one takes its place under the cap, and it stays queued.
    let given_up = tasks[0].label.clone();
    let skip = KnowledgeRoundTaskOptions { skip: Some(Rc::new(move |task| task.label == given_up)) };
    let skipping = h.port.tasks(skip).await.unwrap();
    assert_eq!(task_labels(&skipping), [name_task(&mid), name_task(&small)]);
    assert_eq!(h.port.waiting().len(), 3);
    assert!(h.port.validate(&json!({ "label": "Candy Crush" }), &tasks[0].payload).is_some(), "the cluster's forbidden names");
    assert_eq!(h.port.validate(&json!({ "label": "Paywall pricing" }), &tasks[0].payload), None);

    let changes = Rc::new(Cell::new(0));
    let counted = changes.clone();
    h.port.on_change(Rc::new(move || counted.set(counted.get() + 1)));
    let before = h.port.revision();
    h.port.record(&tasks[0].payload, &named("Paywall pricing")).await.unwrap();
    h.port.record(&tasks[1].payload, "not json").await.unwrap();
    assert_eq!(changes.get(), 1);
    assert!(h.port.revision() > before);
    let pricing = Some("Paywall pricing".to_owned());
    assert_eq!(h.label(&big), pricing);
    assert_eq!(h.label(&with(&big, &["ke_new"])), pricing, "5 of 6: reused");
    assert_eq!(h.label(&with(&big[..4], &["ke_new"])), pricing, "4 of 5 the same: reused");
    assert_eq!(h.label(&with(&big[..3], &["ke_x", "ke_y"])), None, "3 of 5: a new cluster");
    assert_eq!(h.label(&with(&big, &["ke_n1", "ke_n2"])), None, "5 of 7: too different");
    assert_eq!(h.label_for(&big, &|id| id == "ke_a2"), None, "named from an entry the caller cannot see");
    // Named: never asked again; the rest are.
    h.port.request(&[big.clone(), with(&big, &["ke_new"])]);
    let next = h.tasks().await;
    let mut asked = task_labels(&next);
    asked.sort_unstable();
    let mut rest = [name_task(&mid), name_task(&small)];
    rest.sort();
    assert_eq!(asked, rest);

    let file = h.read().await;
    let saved = json::parse(&file).unwrap();
    let saved = saved["labels"].as_array().unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!((&saved[0]["key"], &saved[0]["members"], &saved[0]["label"]), (&json!(cluster_key(&big)), &json!(big), &json!("Paywall pricing")));
    let reloaded = labels_with(Some(file), None, None).await;
    assert_eq!(reloaded.label(&big), pricing, "persisted");
}

/// a cluster that changed (mostly the same) replaces its queued version; one no entry of exists any more is dropped
#[rt::test]
async fn a_changed_cluster_replaces_its_queued_version() {
    let describe: Describe = Rc::new(|ids| {
        let gone = ids.iter().any(|id| id == "ke_gone0");
        (!gone).then(|| ClusterDescription { titles: ids.to_vec(), ..Default::default() })
    });
    let h = labels_with(None, Some(describe), None).await;
    h.port.request(&[members("a", 5)]);
    h.port.request(&[members("a", 6)]);
    h.port.request(&[members("gone", 4)]);
    assert_eq!(h.port.waiting().len(), 2);
    let sizes: Vec<usize> = h.tasks().await.iter().map(|task| task.payload["members"].as_array().unwrap().len()).collect();
    assert_eq!(sizes, [6]);
    assert_eq!(h.port.waiting().len(), 1);
}

/// tolerant file: unreadable records and unknown keys survive; a newer file is never written; an unparsable one is moved aside
#[rt::test]
async fn the_file_is_read_tolerantly() {
    let a = members("a", 3);
    let review = Some("App Store review".to_owned());
    let record = json!({ "key": cluster_key(&a), "members": a, "label": "App Store review", "labeledAt": "t", "extra": 1 });
    let file = json!({ "version": 1, "labels": [record, { "broken": true }], "future": "x" });
    let h = labels_with(Some(json::stringify(&file)), None, None).await;
    assert_eq!(h.label(&a), review);
    h.port.request(&[members("b", 3)]);
    let tasks = h.tasks().await;
    h.port.record(&tasks[0].payload, &named("Retention metrics")).await.unwrap();
    let written: Value = json::parse(&h.read().await).unwrap();
    assert_eq!(written["future"], "x");
    assert_eq!(written["labels"][2], json!({ "broken": true }), "kept verbatim");
    assert_eq!(written["labels"][0]["extra"], 1);

    let newer = json::stringify(&json!({ "version": 2, "labels": [record] }));
    let n = labels_with(Some(newer.clone()), None, None).await;
    assert_eq!(n.label(&a), review, "read");
    assert!(n.tasks().await.is_empty(), "nothing asked");
    assert_eq!(n.read().await, newer);

    let bad = labels_with(Some("{ nope".into()), None, None).await;
    assert_eq!(bad.label(&a), None);
    assert!(fs::sync::readdir(bad.dir.path()).unwrap().iter().any(|name| name.starts_with("cluster-labels.json.unreadable-")));
}

/// a file that is there but cannot be read is not written over
#[rt::test]
async fn a_file_that_cannot_be_read_is_not_written_over() {
    let dir = temp_dir("kg-cluster-labels-");
    let path = dir.join("cluster-labels.json");
    // A link to itself: reading it fails (ELOOP) whoever runs the test, renaming a file over it does not.
    fs::symlink(&path, &path).await.unwrap();
    let logger = silent_logger();
    let port = KnowledgeClusterLabels::new(KnowledgeClusterLabelsOptions {
        path: path.clone(),
        describe: Rc::new(|ids| Some(ClusterDescription { titles: ids.to_vec(), ..Default::default() })),
        refresh: None,
        limit: None,
        now: None,
        logger: Some(logger.clone()),
    });
    port.load().await;
    let lines = logger.lines.borrow().clone();
    assert_eq!(lines.len(), 1);
    assert!(re!(r"cluster-labels\.json could not be read.*ELOOP").test(&lines[0]), "{lines:?}");
    let ids = members("a", 3);
    port.request(std::slice::from_ref(&ids));
    assert!(port.tasks(KnowledgeRoundTaskOptions::default()).await.unwrap().is_empty(), "nothing asked");
    port.record(&json!({ "key": cluster_key(&ids), "members": ids, "forbidden": [] }), &named("Paywall pricing")).await.unwrap();
    assert_eq!(fs::sync::readlink(&path).unwrap(), path);
}

// Similarity reads the injected labels

const DIMS: usize = 16;
const STRATEGY: &str = "Comparison page strategy";
fn ke(name: &str) -> String {
    format!("ke_{name:0>12}")
}

/// Similarity over a store with the collections kc_seo and kc_ads.
struct Drawn {
    store: Rc<FakeStore>,
    index: Rc<FakeVectorIndex>,
    similarity: Rc<KnowledgeSimilarity>,
}
impl Drawn {
    fn new() -> Self {
        let store = FakeStore::new();
        store.collection("kc_seo", "SEO");
        store.collection("kc_ads", "Ads");
        let index = Rc::new(FakeVectorIndex::new());
        let similarity = KnowledgeSimilarity::new(similarity_options(&store, &graph_over(&store), index.clone()));
        Self { store, index, similarity }
    }
    fn put(&self, name: &str, body: &str, collection: &str, title: String) {
        self.store.put(&ke(name), body, &[collection], |meta| meta.title = title, true);
    }
    /// An entry of the cluster around axis 0.
    fn page(&self, i: usize, collection: &str) {
        let name = format!("p{i}");
        self.put(&name, &format!("body {name}"), collection, format!("Comparison pages {name}"));
        self.index.set(&ke(&name), [around(DIMS, 0, i, 0.95)]);
    }
    async fn graph(&self, visibility: &KnowledgeVisibility) -> KnowledgeSimilarityGraphResponse {
        self.similarity.graph(KnowledgeSimilarityGraphOptions::default(), &scope(visibility, None)).await
    }
}
fn scope(visibility: &KnowledgeVisibility, filter: Option<&[String]>) -> KnowledgeScope {
    knowledge_scope(visibility, ["kc_seo", "kc_ads"], filter)
}

/// similarity: a cluster takes the LLM label when there is one (scoped: only from entries the caller sees), else its concept label, and asks for it
#[rt::test]
async fn similarity_takes_the_llm_label() {
    let d = Drawn::new();
    for i in 1..=5 {
        d.page(i, if i == 5 { "kc_ads" } else { "kc_seo" });
    }
    d.put("q1", "q1", "kc_seo", "Ads budget one".into());
    d.put("q2", "q2", "kc_seo", "Ads budget two".into());
    d.index.set(&ke("q1"), [axis(DIMS, 10)]);
    d.index.set(&ke("q2"), [around(DIMS, 10, 11, 0.9)]);

    let all = KnowledgeVisibility::All;
    let before = d.graph(&all).await;
    let fallback = before.clusters[0].label.clone();
    assert!(fallback.as_deref().is_some_and(|label| !label.is_empty() && label != STRATEGY));

    let h = labels().await;
    d.similarity.connect_cluster_labels(Some(h.port.clone()));
    assert_eq!(d.graph(&all).await.clusters[0].label, fallback, "no LLM label yet: the concept label");
    let mut waiting = h.port.waiting();
    waiting.iter_mut().for_each(|ids| ids.sort());
    let pages: Vec<String> = (1..=5).map(|i| ke(&format!("p{i}"))).collect();
    assert_eq!(waiting, [pages], "the 5-entry cluster is asked for; the pair is not");
    let tasks = h.tasks().await;
    h.port.record(&tasks[0].payload, &named(STRATEGY)).await.unwrap();

    let after = d.graph(&all).await;
    assert_eq!(after.clusters[0].label.as_deref(), Some(STRATEGY));
    let pair = |graph: &KnowledgeSimilarityGraphResponse| graph.clusters.iter().find(|cluster| cluster.size == 2).unwrap().label.clone();
    assert_eq!(pair(&after), pair(&before));
    // A caller who cannot see p5 sees the concept label: the name came from p5 too.
    assert_ne!(d.graph(&only(&["kc_seo"])).await.clusters[0].label.as_deref(), Some(STRATEGY));
    // Disconnected: back to the concept labels.
    d.similarity.connect_cluster_labels(None);
    assert_eq!(d.graph(&all).await.clusters[0].label, fallback);
}

/// similarity: names are asked for from the unscoped default draw only; a cached graph drops a label whose source left the caller's view
#[rt::test]
async fn names_are_asked_for_from_the_unscoped_default_draw() {
    let d = Drawn::new();
    for i in 1..=4 {
        d.page(i, "kc_seo");
    }
    // Named from p0 too, an entry in kc_seo that is not drawn (not embedded).
    d.put("p0", "body p0", "kc_seo", "Comparison pages p0".into());
    let h = labels().await;
    let work = h.work();
    d.similarity.connect_cluster_labels(Some(h.port.clone()));

    // Scoped draws, or another k or limit, ask for nothing.
    let (all, seo) = (KnowledgeVisibility::All, only(&["kc_seo"]));
    d.graph(&seo).await;
    let options = KnowledgeSimilarityGraphOptions::default;
    d.similarity.graph(options(), &scope(&all, Some(&strings(["kc_seo"])))).await;
    d.similarity.graph(KnowledgeSimilarityGraphOptions { k: Some(5), ..options() }, &scope(&all, None)).await;
    d.similarity.graph(KnowledgeSimilarityGraphOptions { limit: Some(3), ..options() }, &scope(&all, None)).await;
    assert!(h.port.waiting().is_empty());
    assert_eq!(work.get(), 0);
    d.graph(&all).await;
    assert_eq!(h.port.waiting().len(), 1);
    assert_eq!(work.get(), 1);
    let mut payload = h.tasks().await[0].payload.clone();
    payload["members"] = json!((0..=4).map(|i| ke(&format!("p{i}"))).collect::<Vec<_>>());
    h.port.record(&payload, &named(STRATEGY)).await.unwrap();

    assert_eq!(d.graph(&seo).await.clusters[0].label.as_deref(), Some(STRATEGY));
    // p0 moves to a collection the caller cannot see: no drawn entry changed, so the graph is served from its cache, but the label named from p0 is not.
    d.put("p0", "body p0", "kc_ads", "Comparison pages p0".into());
    assert_ne!(d.graph(&seo).await.clusters[0].label.as_deref(), Some(STRATEGY));
    assert_eq!(d.graph(&all).await.clusters[0].label.as_deref(), Some(STRATEGY), "a caller who sees p0 still gets it");
}

/// cluster names: new work only for a cluster never queued before, not for one evicted and drawn again or a changed one replacing its queued version
#[rt::test]
async fn new_work_only_for_a_cluster_never_queued_before() {
    let h = labels().await;
    let work = h.work();
    let many: Vec<Vec<String>> = (0..70).map(|i| members(&format!("m{i}x"), 5)).collect();
    h.port.request(&many);
    assert_eq!(work.get(), 1);
    assert_eq!(h.port.waiting().len(), 64, "the oldest were evicted");
    // The evicted ones drawn again: queued again, but no new work.
    h.port.request(&many[..6]);
    assert_eq!(work.get(), 1);
    // A changed cluster (mostly the same) replaces its queued version: no new work either.
    h.port.request(&[many[30].iter().cloned().chain(strings(["ke_extra"])).collect()]);
    assert_eq!(work.get(), 1);
    h.port.request(&[members("fresh", 3)]);
    assert_eq!(work.get(), 2);
}
