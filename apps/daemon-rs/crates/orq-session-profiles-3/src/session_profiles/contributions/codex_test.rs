//! Port of apps/daemon/src/session-profiles/contributions/codex.test.ts
use super::*;
use crate::session_profiles::launch::{
    ChatLaunchFields, ProfileLaunchLifecycle, ProfileLaunchRequest, ProfileLaunchResolverOptions, ResolveProfileLaunch,
    create_profile_launch_resolver,
};
use crate::session_profiles::lifecycle::SessionProfileReady;
use crate::session_profiles::manifest::codex::CodexPreparedSection;
use crate::session_profiles::manifest::{PreparedManifestFor, write_prepared_manifest};
use async_trait::async_trait;
use orq_api_5::api_pkg::SessionProfileAgentId;
use orq_root_3::session_profiles::errors::SessionProfileError;
use rt::fs;
use rt::path::join;
use rt::testing::{TempDir, temp_dir};
use std::rc::Rc;

/// A published, seeded Codex version dir: its manifest and its state DB.
async fn prepared() -> (TempDir, String) {
    let root = temp_dir("codex-contribution-");
    let db = root.write(&format!("prepared/p1/codex/acc-1/v-1/{CODEX_STATE_DB_FILE}"), "");
    let dir = rt::path::dirname(&db);
    let manifest = PreparedManifestFor {
        profile_id: "p1".into(),
        revision: "7".into(),
        account_key: "acc-1".into(),
        prepared_at: "2026-10-18T00:00:00.000Z".into(),
        fingerprint: None,
        agent_section: CodexPreparedSection { state_db_file: Some(CODEX_STATE_DB_FILE.into()), ..Default::default() },
        extra: Default::default(),
    };
    write_prepared_manifest(&dir, &manifest.into()).await.unwrap();
    (root, dir)
}

struct ReadyAt(String);
#[async_trait(?Send)]
impl ProfileLaunchLifecycle for ReadyAt {
    async fn ensure_ready(&self, _: &str, _: SessionProfileAgentId, _: Option<&str>) -> rt::Result<SessionProfileReady> {
        Ok(SessionProfileReady {
            profile_id: "p1".into(),
            agent: SessionProfileAgentId::Codex,
            account_key: "acc-1".into(),
            revision: "7".into(),
            prepared_dir: self.0.clone(),
        })
    }
}

fn resolver_for(dir: &str) -> ResolveProfileLaunch {
    create_profile_launch_resolver(ProfileLaunchResolverOptions { lifecycle: Rc::new(ReadyAt(dir.to_owned())), account_home: None })
}

fn env(entries: &[(&str, &str)]) -> Env {
    entries.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())).collect()
}

/// points CODEX_HOME and the resume home at the prepared home, over the account's launch
#[rt::test]
async fn points_codex_home_and_the_resume_home_at_the_prepared_home() {
    let (_root, dir) = prepared().await;
    let base = ChatLaunchFields {
        launch_env: env(&[("CODEX_HOME", "/homes/acc-1"), ("PATH", "/bin")]),
        unset_env: Some(vec!["OPENAI_API_KEY".into()]),
        home_path: Some("/homes/acc-1".into()),
        server_pool: None,
    };
    let request =
        ProfileLaunchRequest { profile_id: "p1".into(), agent: "codex".into(), account_id: "acc-1".into(), project_path: "/w/p".into(), base };
    let launch = resolver_for(&dir)(request).await.unwrap();
    assert_eq!(launch.profile, HostThreadProfile { profile_id: "p1".into(), revision: "7".into(), prepared_dir: dir.clone() });
    let fields = ChatLaunchFields {
        launch_env: env(&[("CODEX_HOME", &dir), ("PATH", "/bin")]),
        unset_env: Some(vec!["OPENAI_API_KEY".into()]),
        home_path: Some(dir),
        server_pool: None,
    };
    assert_eq!(launch.fields, fields);
}

/// refuses an unseeded home: PROFILE_NOT_READY, never a launch
#[rt::test]
async fn refuses_an_unseeded_home() {
    let (_root, dir) = prepared().await;
    fs::unlink(&join(&[&dir, CODEX_STATE_DB_FILE])).await.unwrap();
    let request = ProfileLaunchRequest { profile_id: "p1".into(), agent: "codex".into(), ..Default::default() };
    let error = resolver_for(&dir)(request).await.unwrap_err();
    assert_eq!(error.downcast_ref::<SessionProfileError>().unwrap().code.as_str(), "PROFILE_NOT_READY");
    assert!(error.message().contains("not seeded"), "{error}");
}
