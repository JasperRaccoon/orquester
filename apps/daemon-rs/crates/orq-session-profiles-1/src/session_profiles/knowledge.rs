//! Port of apps/daemon/src/session-profiles/knowledge.ts
//!
//! Agent Profiles × Knowledge Graph plugin: the reads the plugin makes of `settings.knowledgeCollections` (ticked collections) and
//! `settings.knowledgeGraphs` (graphs seen whole). Fresh on every call: a profile edit takes effect on the next tool call, nothing is cached
//! here.
use super::store::SessionProfileReader;
use indexmap::IndexMap;
use orq_api_5::api_pkg::KnowledgeProfileRef;

/// What one profile selects of the knowledge graphs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProfileKnowledgeSelection {
    /// Ticked collection ids (of any graph: collection ids are unique across graphs).
    pub collections: Vec<String>,
    /// Graph ids seen whole.
    pub graphs: Vec<String>,
}

/// Per selected id (a collection a profile ticks, or a graph it selects whole) the profiles that select it, by profile name: the list view's
/// "SEO · SaaS expert, Mobile expert" and a graph's "seen whole by". Unreadable profiles are left out; ids of deleted collections and graphs
/// appear as keys too (the caller looks up what it has).
pub async fn profiles_for_collection(store: &dyn SessionProfileReader) -> rt::Result<IndexMap<String, Vec<KnowledgeProfileRef>>> {
    todo!()
}

/// What one profile selects (nothing when absent, or a value this build cannot read); `None` (TS `"missing"`) when there is no such profile
/// (deleted: its chats fall back to Global at their next start). An error when the profile exists but cannot be read.
pub async fn profile_knowledge_selection(store: &dyn SessionProfileReader, profile_id: &str) -> rt::Result<Option<ProfileKnowledgeSelection>> {
    todo!()
}

/// The collection ids one profile ticks ([`profile_knowledge_selection`]'s `collections`); `None` (TS `"missing"`) as there.
pub async fn profile_knowledge_collections(store: &dyn SessionProfileReader, profile_id: &str) -> rt::Result<Option<Vec<String>>> {
    todo!()
}
