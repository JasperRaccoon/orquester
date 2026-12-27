//! Port of apps/daemon/src/agent-host/adapters/profile-manifest.test.ts
use super::*;
use orq_session_profiles_3::session_profiles::manifest::{PreparedManifest, write_prepared_manifest};
use serde_json::json;

/// answers null for a Global thread, without touching the disk
#[rt::test]
async fn answers_none_for_a_global_thread() {
    assert_eq!(load_profile_manifest::<CodexPreparedSection>(None).await.unwrap(), None);
    assert_eq!(load_profile_manifest_of(None, SessionProfileAgentId::Codex).await.unwrap(), None);
}

/// answers the agent's section of a matching manifest
#[rt::test]
async fn answers_the_agents_section_of_a_matching_manifest() {
    let dir = rt::testing::temp_dir("profile-manifest-");
    let section: CodexPreparedSection = serde_json::from_value(json!({ "codexHome": "/x" })).unwrap();
    let manifest = PreparedManifest {
        profile_id: "p1".to_owned(),
        revision: "3".to_owned(),
        account_key: "acc1".to_owned(),
        prepared_at: "2026-10-18T00:00:00.000Z".to_owned(),
        fingerprint: None,
        agent_section: section.into(),
        extra: Default::default(),
    };
    write_prepared_manifest(dir.path(), &manifest).await.unwrap();
    let profile = HostThreadProfile { profile_id: "p1".to_owned(), revision: "3".to_owned(), prepared_dir: dir.path().to_owned() };
    let loaded = load_profile_manifest::<CodexPreparedSection>(Some(&profile)).await.unwrap();
    assert_eq!(rt::json::to_value(&loaded), json!({ "codexHome": "/x" }));
    let loaded = load_profile_manifest_of(Some(&profile), SessionProfileAgentId::Codex).await.unwrap();
    assert_eq!(rt::json::to_value(&loaded), json!({ "codexHome": "/x" }));

    // Everything else FAILS the start with a message the thread shows, never Global.
    for (label, input, agent) in [
        ("another revision", HostThreadProfile { revision: "4".to_owned(), ..profile.clone() }, SessionProfileAgentId::Codex),
        ("another profile", HostThreadProfile { profile_id: "p2".to_owned(), ..profile.clone() }, SessionProfileAgentId::Codex),
        ("another agent", profile.clone(), SessionProfileAgentId::Grok),
        ("no manifest", HostThreadProfile { prepared_dir: dir.join("missing"), ..profile.clone() }, SessionProfileAgentId::Codex),
    ] {
        let error = load_profile_manifest_of(Some(&input), agent).await.expect_err(label);
        assert!(error.is::<ProfileLaunchError>(), "{label}");
    }
}
