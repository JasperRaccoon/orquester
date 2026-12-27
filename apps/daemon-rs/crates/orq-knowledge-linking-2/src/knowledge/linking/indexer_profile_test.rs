//! Port of apps/daemon/src/knowledge/linking/indexer-profile.test.ts
use super::*;
use orq_api_5::api_pkg::SessionProfileAgentId;
use orq_root_3::session_profiles::resolve::{ResolvedAgentSettings, resolve_for_agent};
use orq_session_profiles_1::session_profiles::store::{SessionProfileStore, SessionProfileStoreOptions};
use orq_session_profiles_3::session_profiles::service::SessionProfileServiceOptions;
use rt::testing::temp_dir;
use std::cell::Cell;
use std::rc::Rc;

/// the Knowledge indexer profile: is ensured idempotently, hidden from users, empty, and launches Claude without built-in tools
#[rt::test]
async fn the_profile_is_ensured_idempotently_hidden_empty_and_without_builtin_tools() {
    let appdir = temp_dir("orq-indexer-profile-");
    let store = SessionProfileStore::new(SessionProfileStoreOptions { appdir: appdir.path().to_owned(), now: None, new_id: None });
    store.init().await.unwrap();
    let service = SessionProfileService::new(SessionProfileServiceOptions::new(store.clone()));
    let changed = Rc::new(Cell::new(0));
    let count = changed.clone();
    let _changed = service.events.changed.on(move |_| count.set(count.get() + 1));
    assert_eq!(ensure_knowledge_indexer_profile(&*service).await.unwrap(), KNOWLEDGE_INDEXER_PROFILE_ID);
    assert_eq!(ensure_knowledge_indexer_profile(&*service).await.unwrap(), KNOWLEDGE_INDEXER_PROFILE_ID);
    assert_eq!(changed.get(), 1, "prepared once, not on every ensure");
    assert_eq!(service.list().await.unwrap().profiles, [], "never in a user-facing list");

    let source = store.read_source(KNOWLEDGE_INDEXER_PROFILE_ID).await.unwrap();
    assert!(source.items.is_empty());
    let claude = resolve_for_agent(&source, SessionProfileAgentId::Claude);
    assert_eq!(
        claude.settings,
        ResolvedAgentSettings { hide_builtin_skills: true, claude_workflow_tool: false, claude_builtin_tools: Some(false) }
    );
    assert!(claude.skills.is_empty() && claude.commands.is_empty() && claude.mcp_servers.is_empty() && claude.hooks.is_empty() && claude.plugins.is_empty());
    for agent in [SessionProfileAgentId::Codex, SessionProfileAgentId::Grok, SessionProfileAgentId::Opencode] {
        assert!(resolve_for_agent(&source, agent).settings.hide_builtin_skills);
    }
}
