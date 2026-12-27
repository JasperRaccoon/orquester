//! Port of apps/daemon/src/knowledge/visibility.test.ts
//!
//! What a calling chat sees (spec goal 2, "Collections and profiles"; multiple graphs spec, "Who sees what"): no session and Global chats see everything of an open
//! graph, a profile chat exactly what it selects, a worker nothing, an unknown session or an unreadable profile nothing (fail closed), read fresh on every call, and
//! the manifest's knowledge view built from it. A private graph does not exist for a chat that selects nothing in it.
use super::*;
use orq_boxes_service_2::session_tools::instructions::KnowledgeGraphNames;
use rt::console::Logger;
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;

#[derive(Default)]
struct World {
    sessions: RefCell<HashMap<String, KnowledgeSessionRecord>>,
    profiles: RefCell<HashMap<String, ProfileKnowledgeSelection>>,
    reads: RefCell<Vec<String>>,
    warnings: Rc<Warnings>,
}
#[derive(Default)]
struct Warnings(RefCell<Vec<String>>);
impl Logger for Warnings {
    fn info(&self, _message: &str) {}
    fn warn(&self, message: &str) {
        self.0.borrow_mut().push(message.to_owned());
    }
    fn error(&self, _message: &str) {}
}

fn ids(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|id| (*id).to_owned()).collect()
}

fn session(profile_id: Option<&str>, owner_kind: Option<&str>) -> KnowledgeSessionRecord {
    KnowledgeSessionRecord { profile_id: profile_id.map(str::to_owned), owner_kind: owner_kind.map(str::to_owned) }
}

fn selection(collections: &[&str], graphs: &[&str]) -> ProfileKnowledgeSelection {
    ProfileKnowledgeSelection { collections: ids(collections), graphs: ids(graphs) }
}

struct Deps(Rc<World>);
#[async_trait(?Send)]
impl KnowledgeVisibilityDeps for Deps {
    async fn session(&self, session_id: &str) -> Result<Option<KnowledgeSessionRecord>> {
        if session_id == "throws" {
            return Err(Error::new("tabs unreadable"));
        }
        Ok(self.0.sessions.borrow().get(session_id).cloned())
    }
    async fn profile_selection(&self, profile_id: &str) -> Result<Option<ProfileKnowledgeSelection>> {
        self.0.reads.borrow_mut().push(profile_id.to_owned());
        if profile_id == "p-broken" {
            return Err(Error::new("profile.json is not JSON"));
        }
        Ok(self.0.profiles.borrow().get(profile_id).cloned())
    }
    fn logger(&self) -> Option<Rc<dyn KnowledgeLogger>> {
        Some(self.0.warnings.clone())
    }
}

/// (TS's `{ profileId: null }` and `{}` are one record here.)
fn world() -> (Rc<World>, Rc<KnowledgeSessionVisibility>) {
    let sessions = [
        ("global", session(None, None)),
        ("global-null", session(None, None)),
        ("workflow", session(None, Some("workflow"))),
        ("saas", session(Some("p-saas"), None)),
        ("blind", session(Some("p-blind"), None)),
        ("legal", session(Some("p-legal"), None)),
        ("contracts", session(Some("p-contracts"), None)),
        ("both", session(Some("p-both"), None)),
        ("orphan", session(Some("p-deleted"), None)),
        ("broken", session(Some("p-broken"), None)),
        ("worker", session(Some("p-indexer"), Some("knowledge-indexer"))),
    ];
    let profiles = [
        ("p-saas", selection(&["kc_seo", "kc_saas", "kc_seo"], &[])),
        ("p-blind", selection(&[], &[])),
        ("p-legal", selection(&[], &["kg_legal"])),
        ("p-contracts", selection(&["kc_contracts"], &[])),
        ("p-both", selection(&["kc_seo"], &["kg_legal"])),
        ("p-indexer", selection(&["kc_seo"], &["kg_legal"])),
    ];
    let world = Rc::new(World {
        sessions: RefCell::new(sessions.map(|(id, record)| (id.to_owned(), record)).into()),
        profiles: RefCell::new(profiles.map(|(id, selected)| (id.to_owned(), selected)).into()),
        ..World::default()
    });
    let visibility = KnowledgeSessionVisibility::new(Rc::new(Deps(world.clone())));
    (world, visibility)
}

fn graph(id: &str, name: &str, global_chats: bool, collections: &[(&str, &str)]) -> KnowledgeManifestGraph {
    let collections = collections.iter().map(|(id, name)| KnowledgeManifestCollection { id: (*id).to_owned(), name: (*name).to_owned() }).collect();
    KnowledgeManifestGraph { id: id.to_owned(), name: name.to_owned(), global_chats, collections }
}
/// An open graph (the knowledge base as it always was).
fn main_graph() -> KnowledgeManifestGraph {
    graph("kg_main", "Main", true, &[("kc_seo", "SEO"), ("kc_ads", "Ads"), ("kc_saas", "SaaS")])
}
/// A private one.
fn legal_graph() -> KnowledgeManifestGraph {
    graph("kg_legal", "Legal", false, &[("kc_contracts", "Contracts"), ("kc_bylaws", "Bylaws")])
}

fn sees(collections: &[&str]) -> KnowledgeVisibility {
    KnowledgeVisibility::Collections { ids: ids(collections) }
}

/// for_session, which never fails.
async fn seen(visibility: &KnowledgeSessionVisibility, session: Option<&str>) -> KnowledgeVisibility {
    visibility.for_session(session).await.unwrap()
}

/// forSession: no session and Global chats see all; a profile chat its ticked ids; a worker, an unknown session and an unreadable profile nothing
#[rt::test]
async fn for_session_sees_all_its_ticked_ids_or_nothing() {
    let (world, visibility) = world();
    for id in [None, Some(""), Some("global"), Some("global-null"), Some("workflow")] {
        assert_eq!(seen(&visibility, id).await, KnowledgeVisibility::All, "{id:?}");
    }
    assert_eq!(seen(&visibility, Some("saas")).await, sees(&["kc_seo", "kc_saas"]));
    // A chat whose profile was deleted still runs that profile's kit until its next start re-homes it as Global (the daemon then records no profile), and an
    // unattended one never does: it sees nothing meanwhile, never everything.
    for id in ["blind", "orphan", "worker", "nobody", "throws", "broken"] {
        assert_eq!(seen(&visibility, Some(id)).await, sees(&[]), "{id}");
    }
    assert_eq!(world.warnings.0.borrow().len(), 2, "an unreadable session and an unreadable profile are warned");
}

/// forSession is fresh: a profile edit or a profile switch shows on the next call
#[rt::test]
async fn for_session_is_fresh() {
    let (world, visibility) = world();
    assert_eq!(seen(&visibility, Some("saas")).await, sees(&["kc_seo", "kc_saas"]));
    world.profiles.borrow_mut().insert("p-saas".to_owned(), selection(&["kc_ads"], &[]));
    assert_eq!(seen(&visibility, Some("saas")).await, sees(&["kc_ads"]));
    world.sessions.borrow_mut().insert("saas".to_owned(), session(None, None));
    assert_eq!(seen(&visibility, Some("saas")).await, KnowledgeVisibility::All);
    assert_eq!(*world.reads.borrow(), ["p-saas", "p-saas"]);
}

/// isWorker and ownerKindOf read the owner's kind whatever the owner union holds
#[rt::test]
async fn is_worker_and_owner_kind_of() {
    let (_, visibility) = world();
    assert!(visibility.is_worker("worker").await);
    for id in ["global", "workflow", "saas", "nobody", "throws"] {
        assert!(!visibility.is_worker(id).await, "{id}");
    }
    assert_eq!(owner_kind_of(&json!({ "kind": "knowledge-indexer", "runId": "r1" })).as_deref(), Some("knowledge-indexer"));
    assert_eq!(owner_kind_of(&json!({ "kind": "workflow", "workflowId": "w", "runId": "r" })).as_deref(), Some("workflow"));
    for owner in [json!(null), json!("workflow"), json!({ "kind": 3 }), json!({})] {
        assert_eq!(owner_kind_of(&owner), None);
    }
}

async fn access_of(visibility: &KnowledgeSessionVisibility, session: Option<&str>, graph: &KnowledgeManifestGraph) -> KnowledgeGraphAccess {
    knowledge_graph_access(&visibility.access(session).await, &graph.id, graph.global_chats, graph.collections.iter().map(|collection| &collection.id))
}

/// one graph per caller: a private graph does not exist for a chat that selects nothing in it; an open one may still be saved into
#[rt::test]
async fn one_graph_per_caller() {
    let (_, visibility) = world();
    let (main, legal) = (main_graph(), legal_graph());
    let nothing = KnowledgeGraphAccess { knows: false, searchable: false, visibility: sees(&[]) };
    let all = KnowledgeGraphAccess { knows: true, searchable: true, visibility: KnowledgeVisibility::All };
    let only = |collections: &[&str]| KnowledgeGraphAccess { knows: true, searchable: true, visibility: sees(collections) };

    // The user sees every graph whole.
    assert_eq!(access_of(&visibility, None, &main).await, all);
    assert_eq!(access_of(&visibility, None, &legal).await, all);
    // A chat without a profile: the open graph whole, the private one not at all.
    assert_eq!(access_of(&visibility, Some("global"), &main).await, all);
    assert_eq!(access_of(&visibility, Some("global"), &legal).await, nothing);
    // A profile selecting a graph whole sees all of it, open or private.
    assert_eq!(access_of(&visibility, Some("legal"), &legal).await, all);
    // …and, selecting nothing in the open graph, may still save into it but searches nothing there.
    let saves_only = KnowledgeGraphAccess { knows: true, searchable: false, visibility: sees(&[]) };
    assert_eq!(access_of(&visibility, Some("legal"), &main).await, saves_only);
    // Ticked collections: exactly those, in the graph that has them.
    assert_eq!(access_of(&visibility, Some("contracts"), &legal).await, only(&["kc_contracts"]));
    assert_eq!(access_of(&visibility, Some("saas"), &main).await, only(&["kc_seo", "kc_saas"]));
    assert_eq!(access_of(&visibility, Some("saas"), &legal).await, nothing);
    // Nothing selected, a deleted or unreadable profile, an unknown session: no private graph.
    for session in ["blind", "orphan", "broken", "nobody", "throws"] {
        assert_eq!(access_of(&visibility, Some(session), &legal).await, nothing, "{session}");
    }
    // A worker knows no graph at all, whatever its profile ticks.
    assert_eq!(access_of(&visibility, Some("worker"), &main).await, nothing);
    assert_eq!(access_of(&visibility, Some("worker"), &legal).await, nothing);
    // A ticked collection that no longer exists in the graph counts for nothing.
    assert_eq!(knowledge_graph_access(&visibility.access(Some("contracts")).await, &legal.id, legal.global_chats, ["kc_bylaws"]), nothing);
}

/// A chat that searches these collections of one graph.
fn searches(names: &[&str]) -> ManifestKnowledge {
    ManifestKnowledge { enabled: true, worker: false, searchable: true, visible_collection_names: ids(names), graphs: None }
}
/// A chat with knowledge tools and nothing to search.
fn blind() -> ManifestKnowledge {
    ManifestKnowledge { searchable: false, ..searches(&[]) }
}

fn manifests(visibility: &Rc<KnowledgeSessionVisibility>, enabled: &Rc<Cell<bool>>, graphs: Vec<KnowledgeManifestGraph>) -> KnowledgeForSession {
    let enabled = enabled.clone();
    create_knowledge_for_session(KnowledgeForSessionDeps {
        enabled: Rc::new(move || enabled.get()),
        visibility: visibility.clone(),
        graphs: Rc::new(move || {
            let graphs = graphs.clone();
            Box::pin(async move { Ok(graphs) })
        }),
    })
}

/// createKnowledgeForSession: off, Global, a profile with and without collections, deleted ids dropped, a worker
#[rt::test]
async fn create_knowledge_for_session_for_one_graph() {
    let (_, visibility) = world();
    let enabled = Rc::new(Cell::new(true));
    let for_session = manifests(&visibility, &enabled, vec![main_graph()]);
    assert_eq!(for_session("global").await.unwrap(), searches(&["SEO", "Ads", "SaaS"]));
    assert_eq!(for_session("saas").await.unwrap(), searches(&["SEO", "SaaS"]));
    assert_eq!(for_session("blind").await.unwrap(), blind());
    assert_eq!(for_session("worker").await.unwrap(), ManifestKnowledge { worker: true, ..blind() });
    // A deleted profile: nothing to search until the chat restarts as Global.
    assert_eq!(for_session("orphan").await.unwrap(), blind());
    // Only deleted collections ticked: nothing to search.
    let stale = manifests(&visibility, &enabled, vec![graph("kg_main", "Main", true, &[("kc_ads", "Ads")])]);
    assert_eq!(stale("saas").await.unwrap(), blind());
    enabled.set(false);
    assert_eq!(for_session("global").await.unwrap(), ManifestKnowledge { enabled: false, ..blind() });
    // A worker stays a worker with the plugin off: it keeps only its two tools.
    assert_eq!(for_session("worker").await.unwrap(), ManifestKnowledge { enabled: false, worker: true, ..blind() });
}

/// createKnowledgeForSession with several graphs: a chat is told only of graphs it knows, and names them only when it searches several
#[rt::test]
async fn create_knowledge_for_session_with_several_graphs() {
    let (_, visibility) = world();
    let enabled = Rc::new(Cell::new(true));
    let for_session = manifests(&visibility, &enabled, vec![main_graph(), legal_graph()]);
    // A chat without a profile reads exactly as with the single knowledge base: the private graph is not named.
    assert_eq!(for_session("global").await.unwrap(), searches(&["SEO", "Ads", "SaaS"]));
    assert_eq!(for_session("saas").await.unwrap(), searches(&["SEO", "SaaS"]));
    // A "Legal" profile searches one graph: its collections, no graph named.
    assert_eq!(for_session("legal").await.unwrap(), searches(&["Contracts", "Bylaws"]));
    // A chat that searches two graphs is told both by name.
    let names = |name: &str, collections: &[&str]| KnowledgeGraphNames { name: name.to_owned(), collections: ids(collections) };
    let graphs = vec![names("Main", &["SEO"]), names("Legal", &["Contracts", "Bylaws"])];
    assert_eq!(for_session("both").await.unwrap(), ManifestKnowledge { graphs: Some(graphs), ..searches(&["SEO", "Contracts", "Bylaws"]) });
    // With only a private graph on the server, a chat without a profile has no knowledge tools at all.
    let only_private = manifests(&visibility, &enabled, vec![legal_graph()]);
    assert_eq!(only_private("global").await.unwrap(), ManifestKnowledge::default());
    assert_eq!(only_private("saas").await.unwrap(), ManifestKnowledge::default());
}
