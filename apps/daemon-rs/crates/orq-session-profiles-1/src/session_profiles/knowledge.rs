//! Port of apps/daemon/src/session-profiles/knowledge.ts
//!
//! Agent Profiles × Knowledge Graph plugin: the reads the plugin makes of `settings.knowledgeCollections` (ticked collections) and
//! `settings.knowledgeGraphs` (graphs seen whole). Fresh on every call: a profile edit takes effect on the next tool call, nothing is cached
//! here.
use super::store::SessionProfileReader;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{KnowledgeProfileRef, SessionProfileErrorCode};
use orq_root_3::session_profiles::errors::SessionProfileError;
use orq_root_3::session_profiles::resolve::{knowledge_collections_of, knowledge_graphs_of};
use rt::intl::locale_compare;
use rt::sort::sort_by;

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
    let mut profiles = store.list().await?.profiles;
    let mut by_selected: IndexMap<String, Vec<KnowledgeProfileRef>> = IndexMap::new();
    sort_by(&mut profiles, |a, b| locale_compare(&a.manifest.name, &b.manifest.name));
    for profile in &profiles {
        let settings = Some(&profile.manifest.settings);
        let mut selected: IndexSet<String> = knowledge_collections_of(settings).unwrap_or_default().into_iter().collect();
        selected.extend(knowledge_graphs_of(settings).unwrap_or_default());
        for id in selected {
            by_selected
                .entry(id)
                .or_default()
                .push(KnowledgeProfileRef { id: profile.manifest.id.clone(), name: profile.manifest.name.clone() });
        }
    }
    Ok(by_selected)
}

/// What one profile selects (nothing when absent, or a value this build cannot read); `None` (TS `"missing"`) when there is no such profile
/// (deleted: its chats fall back to Global at their next start). An error when the profile exists but cannot be read.
pub async fn profile_knowledge_selection(store: &dyn SessionProfileReader, profile_id: &str) -> rt::Result<Option<ProfileKnowledgeSelection>> {
    match store.read(profile_id).await {
        Ok(profile) => {
            let settings = Some(&profile.manifest.settings);
            Ok(Some(ProfileKnowledgeSelection {
                collections: knowledge_collections_of(settings).unwrap_or_default(),
                graphs: knowledge_graphs_of(settings).unwrap_or_default(),
            }))
        }
        Err(error) if error.downcast_ref::<SessionProfileError>().is_some_and(|error| error.code == SessionProfileErrorCode::ProfileNotFound) => Ok(None),
        Err(error) => Err(error),
    }
}

/// The collection ids one profile ticks ([`profile_knowledge_selection`]'s `collections`); `None` (TS `"missing"`) as there.
pub async fn profile_knowledge_collections(store: &dyn SessionProfileReader, profile_id: &str) -> rt::Result<Option<Vec<String>>> {
    Ok(profile_knowledge_selection(store, profile_id).await?.map(|selection| selection.collections))
}
