//! Port of apps/daemon/src/knowledge/visibility.ts
//!
//! Knowledge Graph plugin: what a calling chat can see (specs docs/superpowers/specs/2026-10-23-knowledge-graph-plugin-design.md, goal 2 and "Collections and
//! profiles", and docs/superpowers/specs/2026-12-03-knowledge-multiple-graphs-design.md, "Who sees what").
//!
//! Who the caller is ([`KnowledgeChatAccess`]):
//! - no session (the user in the Knowledge tab) → `User`: every graph, all of it;
//! - a chat without an Agent Profile (Global) → `Global`;
//! - a chat with a profile → `Profile`, with the collections it ticks (`knowledgeCollections`) and the graphs it selects whole (`knowledgeGraphs`); ids of
//!   collections and graphs deleted since are passed on (what does not exist is ignored);
//! - a chat whose profile was deleted, a session the daemon does not know, a profile that cannot be read → a profile that selects nothing (fail closed). A
//!   chat whose profile was deleted still runs that profile's kit until its next start, when the daemon re-homes an interactive chat as Global; an unattended
//!   chat is never re-homed;
//! - one of the plugin's own worker sessions (`owner.kind === "knowledge-indexer"`) → `Worker`: it works through the two worker tools only and knows no graph.
//!
//! What that caller has of ONE graph ([`knowledge_graph_access`]):
//!
//! | caller                         | open graph                         | private graph   |
//! |--------------------------------|------------------------------------|-----------------|
//! | user                           | all                                | all             |
//! | global                         | all, Unfiled included              | nothing         |
//! | profile selecting it whole     | all, Unfiled included              | the same        |
//! | profile ticking collections    | those collections                  | the same        |
//! | profile selecting nothing      | no collection, but may save into it| nothing         |
//! | worker                         | nothing                            | nothing         |
//!
//! A chat **knows** a graph it has anything of (searching it, or only saving into it); a graph it does not know is never named to it. Fresh on every call: a
//! profile edit or a graph's switch takes effect on the chat's next tool call, and nothing is cached in the chat (spec).
use async_trait::async_trait;
use orq_api_5::api_pkg::KnowledgeVisibility;
use orq_boxes_service_2::session_tools::manifest::ManifestKnowledge;
use orq_knowledge_linking_1::knowledge::ports::KnowledgeVisibilityPort;
use orq_knowledge_linking_1::knowledge::store::errors::KnowledgeLogger;
use orq_session_profiles_1::session_profiles::knowledge::ProfileKnowledgeSelection;
use rt::json::Value;
use rt::{LocalBoxFuture, Result};
use std::rc::Rc;

/// `KnowledgeSessionOwner.kind`: a session the plugin started to answer myKG's inbox.
pub const KNOWLEDGE_WORKER_OWNER_KIND: &str = "knowledge-indexer";

/// What the daemon's records say about one session, as visibility reads it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KnowledgeSessionRecord {
    /// Its Agent Profile; `None` = Global.
    pub profile_id: Option<String>,
    /// Its owner's `kind` (`"workflow"`, `"knowledge-indexer"`, …), read as a plain string; `None` = none.
    pub owner_kind: Option<String>,
}

/// Who is asking, before any one graph is looked at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KnowledgeChatAccess {
    User,
    Worker,
    Global,
    Profile { collections: Vec<String>, graphs: Vec<String> },
}

/// What a caller has of one graph.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KnowledgeGraphAccess {
    /// The caller may be told the graph exists, list its collections and save into it.
    pub knows: bool,
    /// The caller can search something in it.
    pub searchable: bool,
    /// What it sees of the graph's entries (no collection when it only knows the graph).
    pub visibility: KnowledgeVisibility,
}

/// The records visibility reads, on every call.
#[async_trait(?Send)]
pub trait KnowledgeVisibilityDeps {
    /// The session now, or `None` when the daemon knows no such session.
    async fn session(&self, session_id: &str) -> Result<Option<KnowledgeSessionRecord>>;
    /// What the profile selects now (empty lists for nothing), or `None` (TS `"missing"`) when there is no such profile (also nothing: the chat is not Global
    /// until it restarts as Global). An error (unreadable) counts as nothing. `profile_knowledge_selection(store, id)` is this read.
    async fn profile_selection(&self, profile_id: &str) -> Result<Option<ProfileKnowledgeSelection>>;
    /// Nothing is logged when `None`; only `warn` is used.
    fn logger(&self) -> Option<Rc<dyn KnowledgeLogger>> {
        None
    }
}

/// An owner record's `kind`, whatever the owner union holds (`WorkflowSessionOwner`, `KnowledgeSessionOwner`, a newer one).
pub fn owner_kind_of(owner: &Value) -> Option<String> {
    owner.as_object()?.get("kind")?.as_str().map(str::to_owned)
}

/// What `access` has of one graph (its id and its `globalChats` switch). `collection_ids`: the collections that exist in it (a ticked id no collection has
/// any more counts for nothing).
pub fn knowledge_graph_access(
    access: &KnowledgeChatAccess,
    graph_id: &str,
    global_chats: bool,
    collection_ids: impl IntoIterator<Item = impl AsRef<str>>,
) -> KnowledgeGraphAccess {
    let _ = (access, graph_id, global_chats, collection_ids);
    todo!()
}

/// Who a session is, and what it sees. Its `for_session` is its [`KnowledgeVisibilityPort`]: the session's visibility in a knowledge base with no graphs to
/// tell apart, which never fails.
pub struct KnowledgeSessionVisibility {
    _deps: Rc<dyn KnowledgeVisibilityDeps>,
}
impl KnowledgeSessionVisibility {
    pub fn new(deps: Rc<dyn KnowledgeVisibilityDeps>) -> Rc<Self> {
        Rc::new(Self { _deps: deps })
    }
    /// Who the session is (see the module comment). `None` or empty: the user.
    pub async fn access(&self, session_id: Option<&str>) -> KnowledgeChatAccess {
        let _ = session_id;
        todo!()
    }
    /// Whether the session is one of the plugin's worker sessions (`owner.kind === "knowledge-indexer"`).
    pub async fn is_worker(&self, session_id: &str) -> bool {
        let _ = session_id;
        todo!()
    }
}
#[async_trait(?Send)]
impl KnowledgeVisibilityPort for KnowledgeSessionVisibility {
    /// Everything for the user and a Global chat, a profile's ticked collections otherwise.
    async fn for_session(&self, session_id: Option<&str>) -> Result<KnowledgeVisibility> {
        let _ = session_id;
        todo!()
    }
}

/// One collection of a [`KnowledgeManifestGraph`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KnowledgeManifestCollection {
    pub id: String,
    pub name: String,
}

/// One graph as the manifest read sees it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KnowledgeManifestGraph {
    pub id: String,
    pub name: String,
    pub global_chats: bool,
    /// Its collections, in the order chats are told about them.
    pub collections: Vec<KnowledgeManifestCollection>,
}

/// What [`create_knowledge_for_session`] reads, on every call.
#[derive(Clone)]
pub struct KnowledgeForSessionDeps {
    /// Whether the plugin is enabled on this server (`KnowledgeSettingsPort::enabled`).
    pub enabled: Rc<dyn Fn() -> bool>,
    pub visibility: Rc<KnowledgeSessionVisibility>,
    /// Every graph that is open, in order (the default graph first).
    pub graphs: Rc<dyn Fn() -> LocalBoxFuture<'static, Result<Vec<KnowledgeManifestGraph>>>>,
}

/// The session-tools manifest's knowledge input for one chat, by session id (`SessionToolsRefreshDeps.knowledgeForSession`).
pub type KnowledgeForSession = Rc<dyn Fn(&str) -> LocalBoxFuture<'static, Result<ManifestKnowledge>>>;

/// The session-tools manifest's knowledge input for one chat: whether it has knowledge tools at all (the plugin is on and it knows a graph), whether it is a
/// worker, whether it can search, and what it searches by NAME: the collections it sees that exist (deleted ids are dropped) and, when it searches several
/// graphs, each graph with its collections. A worker is a worker with the plugin off too (it keeps only its two tools); otherwise, with the plugin off,
/// nothing else is read.
pub fn create_knowledge_for_session(deps: KnowledgeForSessionDeps) -> KnowledgeForSession {
    let _ = deps;
    todo!()
}
