//! Port of apps/daemon/src/knowledge/search/concept-attribution.test.ts
use super::test_fakes::{FakeStore, edge, load_graph, node};
use super::test_kit::{files, graph_over, strings};
use indexmap::IndexMap;
use orq_knowledge_search_1::knowledge::search::concept_attribution::{ConceptAttribution, ConceptAttributionInput, concept_attributions};
use orq_knowledge_search_1::knowledge::search::graph::KnowledgeGraph;
use orq_knowledge_search_2::knowledge::search::similarity::KnowledgeSimilarityStore;
use serde_json::{Value, json};
use std::rc::Rc;

const TIKTOK: &str = "kc_tiktoktikt";
const ALEX_POST: &str = "ke_alexalexale1";
const JASON_POST: &str = "ke_jasonjasonj1";
const NOTE: &str = "ke_notenotenot1";
const SYNTH: &str = "ke_synthsynths1";
const ALEX_OTHER: &str = "ke_alexothero1";
const IMPOSTOR: &str = "ke_impostorimp1";
const CLAUDE_NOTE: &str = "ke_claudeclaud1";
const NO_SIM: &str = "tactic-no-sim-in-the-phone";

/// The live case: a research note links Alex and jason to "Use Gmail only" and "No SIM in the phone"; their own posts sit on other concepts ("Gmail",
/// "Remove the SIM card…", "Buy a used iPhone 12…").
struct Fixture {
    store: Rc<FakeStore>,
    graph: Rc<KnowledgeGraph>,
}
impl Fixture {
    /// An entry by `author`, whose handle is `handle`, as `(title, kind)`.
    fn put(&self, id: &str, body: &str, (title, kind): (&str, &str), author: &str, handle: Option<&str>, posted_at: Option<&str>) {
        let extra = |meta: &mut orq_api_5::api_pkg::KnowledgeEntryMeta| {
            meta.title = title.into();
            meta.kind = kind.into();
            meta.author = Some(author.into());
            meta.handle = handle.map(Into::into);
            meta.posted_at = posted_at.map(Into::into);
        };
        self.store.put(id, body, &[TIKTOK], extra, true);
    }
    /// jason's post again, by this author.
    fn jasons_post(&self, title: &str, author: &str, handle: Option<&str>) {
        self.put(JASON_POST, "Take the SIM out.", (title, "post"), author, handle, None);
    }
    async fn load(&self, nodes: &[Value], edges: &[Value]) {
        load_graph(&self.graph, nodes, edges).await.unwrap();
    }
    fn attributions(&self) -> IndexMap<String, Vec<ConceptAttribution>> {
        concept_attributions(ConceptAttributionInput {
            concepts: &self.graph.current_concepts(),
            edges: &self.graph.base_edges(),
            canonical: &|id| self.graph.canonical_concept_id(id),
            entries: &self.store.list_meta(),
            concepts_of_entry: &|id| self.graph.concept_ids_of_entry(id),
            vocabulary: None,
        })
    }
    /// Whether "No SIM in the phone" is attributed to jason's post.
    fn no_sim_is_jasons(&self) -> bool {
        self.attributions().get(NO_SIM).is_some_and(|found| found.iter().any(|a| a.entry_id == JASON_POST))
    }
}

fn tactic(id: &str, name: &str, entries: &[&str]) -> Value {
    node(id, name, &files(entries), json!({ "type": "Tactic" }))
}
fn person(id: &str, name: &str, handle: &str) -> Value {
    node(id, name, &files(&[NOTE]), json!({ "type": "Person", "attributes": { "handle": { "value": handle, "confidence": 1 } } }))
}
fn recommends(id: &str, from: &str, to: &str, entry: &str) -> Value {
    edge(id, from, to, Some(&files(&[entry])), "recommends")
}

async fn fixture() -> Fixture {
    let store = FakeStore::new();
    store.collection(TIKTOK, "TikTok");
    let graph = graph_over(&store);
    let f = Fixture { store, graph };
    let (alex, claude) = ("Alex Nguyen", "Claude (research)");
    let body = "Create a new iCloud account with a fresh Gmail. Remove the SIM card and stay on VPN.";
    f.put(ALEX_POST, body, ("US TikTok in 10 steps", "post"), alex, Some("alexcooldev"), Some("2026-09-01"));
    f.put(ALEX_OTHER, "My favourite pasta recipes.", ("Pasta", "post"), alex, Some("alexcooldev"), Some("2026-10-01"));
    let body = "Buy a used iPhone 12, factory reset it and take the SIM out.";
    f.put(JASON_POST, body, ("jason's guide", "post"), "jason", Some("jasonugc"), None);
    let body = "Alex and jason recommend Gmail only and no SIM in the phone.";
    f.put(NOTE, body, ("US TikTok setup notes", "research note"), claude, None, None);
    f.put(SYNTH, "Guides on SIMs.", ("SIM map across guides", "synthesis"), alex, None, None);
    // Same display name, another account.
    f.put(IMPOSTOR, "Gmail tips: remove the SIM.", ("Other Alex", "post"), alex, Some("alex_other"), None);
    f.put(CLAUDE_NOTE, "Gmail only, no SIM.", ("Another note", "research note"), claude, None, None);
    let mut alex_person = person("person-alex-nguyen", "Alex Nguyen", "alexcooldev");
    alex_person["aliases"] = json!(["alexcooldev", "person-personalexnguyen"]);
    f.load(
        &[
            tactic("tactic-use-gmail-only", "Use Gmail only", &[NOTE, CLAUDE_NOTE]),
            tactic(NO_SIM, "No SIM in the phone", &[NOTE]),
            tactic("tactic-remove-the-sim-card", "Remove the SIM card and stay on VPN", &[ALEX_POST]),
            node("tool-gmail", "Gmail", &files(&[ALEX_POST, IMPOSTOR]), json!({ "type": "Tool" })),
            tactic("tactic-buy-a-used-iphone", "Buy a used iPhone 12, factory reset it and take the SIM out", &[JASON_POST]),
            tactic("tactic-pasta", "Cook pasta al dente", &[ALEX_OTHER]),
            tactic("tactic-factory-reset", "Factory reset the iPhone", &[ALEX_POST, NOTE]),
            alex_person,
            person("person-jason", "jason", "jasonugc"),
            person("person-yuan", "Yuan", "yuanmunjal"),
            node("person-claude-research", "Claude (research)", &files(&[NOTE]), json!({ "type": "Person" })),
        ],
        &[
            recommends("e1", "person-alex-nguyen", "tactic-use-gmail-only", NOTE),
            recommends("e2", "person-alex-nguyen", NO_SIM, NOTE),
            recommends("e3", "person-jason", NO_SIM, NOTE),
            recommends("e4", "person-yuan", NO_SIM, NOTE),
            // Alex's own post is behind it already: nothing to add.
            recommends("e5", "person-alex-nguyen", "tactic-factory-reset", ALEX_POST),
            recommends("e6", "person-claude-research", "tactic-use-gmail-only", NOTE),
            // Not a claim type.
            edge("e7", "person-jason", "person-alex-nguyen", Some(&files(&[NOTE])), "related_to"),
        ],
    )
    .await;
    f
}

/// a Person linked as recommending a concept: that Person's own entry about it is attributed to it
#[rt::test]
async fn a_persons_own_entry_is_attributed_to_the_concept() {
    let map = fixture().await.attributions();
    // Alex's post (on "Gmail" and "Remove the SIM card…") for "Use Gmail only"; not his pasta post, not the other Alex's (another handle), not the
    // synthesis under his name; not Claude's own notes.
    let alexs = ConceptAttribution { entry_id: ALEX_POST.into(), person_id: "person-alex-nguyen".into(), basis: strings([NOTE]) };
    assert_eq!(map.get("tactic-use-gmail-only"), Some(&vec![alexs]));
    // jason's and Alex's posts for "No SIM in the phone"; Yuan has no entry.
    let no_sim: Vec<(&str, &str)> = map[NO_SIM].iter().map(|a| (a.entry_id.as_str(), a.person_id.as_str())).collect();
    assert_eq!(no_sim, [(ALEX_POST, "person-alex-nguyen"), (JASON_POST, "person-jason")]);
    // Alex's own entry is behind "Factory reset the iPhone" already.
    assert_eq!(map.get("tactic-factory-reset"), None);
    assert_eq!(map.get("person-alex-nguyen"), None);
}

/// an author is matched by handle, or by name unless the entry's handle is another; slugs are no names
#[rt::test]
async fn an_author_is_matched_by_handle_or_name() {
    let f = fixture().await;
    // No handle on the entry: the display name decides.
    f.jasons_post("jason's guide", "Jason", None);
    assert!(f.no_sim_is_jasons());
    // A handle written as the author.
    f.jasons_post("jason's guide", "@jasonugc", None);
    assert!(f.no_sim_is_jasons());
    // Another account under the same name: not his.
    f.jasons_post("jason's guide", "jason", Some("jason_elsewhere"));
    assert!(!f.no_sim_is_jasons());
    // A Person known only by a machine slug matches nobody named like it.
    const SLUG: &str = "person-personalexnguyen";
    f.jasons_post("x", SLUG, None);
    f.load(
        &[
            tactic(NO_SIM, "No SIM in the phone", &[NOTE]),
            tactic("tactic-buy-a-used-iphone", "Take the SIM out", &[JASON_POST]),
            node(SLUG, SLUG, &files(&[NOTE]), json!({ "type": "Person", "aliases": [SLUG] })),
        ],
        &[recommends("e1", SLUG, NO_SIM, NOTE)],
    )
    .await;
    assert_eq!(f.attributions().get(NO_SIM), None);
}

/// only an entry about the concept: one linking a concept that shares a topic word with it
#[rt::test]
async fn only_an_entry_about_the_concept() {
    let f = fixture().await;
    // jason's post links only a pasta concept now: nothing of his is about SIMs.
    f.load(
        &[
            tactic(NO_SIM, "No SIM in the phone", &[NOTE]),
            tactic("tactic-pasta", "Cook pasta al dente", &[JASON_POST]),
            person("person-jason", "jason", "jasonugc"),
        ],
        &[recommends("e3", "person-jason", NO_SIM, NOTE)],
    )
    .await;
    assert_eq!(f.attributions().get(NO_SIM), None);
}
