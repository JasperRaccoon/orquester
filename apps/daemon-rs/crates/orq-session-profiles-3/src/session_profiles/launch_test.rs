//! Port of apps/daemon/src/session-profiles/launch.test.ts
use super::*;
use crate::session_profiles::manifest::{PreparedManifest, parse_prepared_manifest, write_prepared_manifest};
use orq_api_5::api_pkg::{SessionProfileChangedPayload, SessionProfileDeletedPayload, SessionProfileListError, SessionProfileSummary};
use rt::testing::{TempDir, temp_dir};
use rt::{Deferred, Error};
use serde_json::json;

async fn prepared_dir(agent: &str) -> TempDir {
    let dir = temp_dir("orq-launch-");
    let manifest: PreparedManifest = parse_prepared_manifest(&json!({
        "schema": 1,
        "profileId": "p1",
        "revision": "7",
        "agent": agent,
        "accountKey": "acc-1",
        "preparedAt": "2026-10-18T00:00:00.000Z",
        "agentSection": {},
    }))
    .unwrap();
    write_prepared_manifest(&dir, &manifest).await.unwrap();
    dir
}

struct FakeLifecycle(rt::Result<SessionProfileReady>);
#[async_trait(?Send)]
impl ProfileLaunchLifecycle for FakeLifecycle {
    async fn ensure_ready(&self, _: &str, _: SessionProfileAgentId, _: Option<&str>) -> rt::Result<SessionProfileReady> {
        self.0.clone()
    }
}

fn ready(agent: SessionProfileAgentId, account_key: &str, dir: &str) -> rt::Result<SessionProfileReady> {
    Ok(SessionProfileReady {
        profile_id: "p1".into(),
        agent,
        account_key: account_key.into(),
        revision: "7".into(),
        prepared_dir: dir.into(),
    })
}

fn resolver(answer: rt::Result<SessionProfileReady>, account_home: Option<ProfileAccountHome>) -> ResolveProfileLaunch {
    create_profile_launch_resolver(ProfileLaunchResolverOptions { lifecycle: Rc::new(FakeLifecycle(answer)), account_home })
}

fn request(agent: &str, account_id: &str) -> ProfileLaunchRequest {
    ProfileLaunchRequest { profile_id: "p1".into(), agent: agent.into(), account_id: account_id.into(), ..Default::default() }
}

fn env(entries: &[(&str, &str)]) -> Env {
    entries.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())).collect()
}

fn pool(key: &str) -> HostThreadServerPool {
    HostThreadServerPool { key: key.into(), env: None, unset_env: None }
}

/// apply over the account's launch: env wins, unset merges, home follows the home variable, serverPool replaces
#[test]
fn contributions_apply_over_the_accounts_launch() {
    let base = ChatLaunchFields {
        launch_env: env(&[("CODEX_HOME", "/homes/acc-1"), ("A", "1"), ("KEEP", "k")]),
        unset_env: Some(vec!["OPENAI_API_KEY".into(), "B".into()]),
        home_path: Some("/homes/acc-1".into()),
        server_pool: Some(pool("account")),
    };
    let keyed = HostThreadServerPool { env: Some(env(&[("X", "1")]).into_iter().collect()), ..pool("profile:p1") };
    let contribution = ProfileLaunchContribution {
        env: Some(env(&[("CODEX_HOME", "/prepared/p1"), ("B", "2")])),
        unset_env: Some(vec!["A".into()]),
        home_path: None,
        server_pool: Some(keyed.clone()),
    };
    let applied = ChatLaunchFields {
        launch_env: env(&[("CODEX_HOME", "/prepared/p1"), ("B", "2"), ("KEEP", "k")]),
        // B is the profile's now; A is removed.
        unset_env: Some(vec!["OPENAI_API_KEY".into(), "A".into()]),
        home_path: Some("/prepared/p1".into()),
        server_pool: Some(keyed),
    };
    assert_eq!(apply_profile_contribution(&base, &contribution, "CODEX_HOME"), applied);
    let explicit = ProfileLaunchContribution { home_path: Some("/explicit".into()), ..Default::default() };
    assert_eq!(apply_profile_contribution(&base, &explicit, "CODEX_HOME").home_path.as_deref(), Some("/explicit"));
    let nothing = ProfileLaunchContribution::default();
    assert_eq!(apply_profile_contribution(&base, &nothing, "CODEX_HOME"), base, "nothing contributed = the account's launch");
}

/// asks the System account as null, and names its home through accountHome
#[rt::test]
async fn asks_the_system_account_as_null_and_names_its_home() {
    let dir = prepared_dir("grok").await;
    let home: ProfileAccountHome = Rc::new(|agent, account_id| account_id.is_none().then(|| format!("/system/{agent}")));
    let resolve = resolver(ready(SessionProfileAgentId::Grok, "system", &dir), Some(home));
    let resolved = resolve(request("grok", "")).await.unwrap();
    assert_eq!(resolved.fields.launch_env["GROK_AUTH_PATH"], "/system/grok/auth.json");
    assert_eq!(resolved.fields.home_path.as_deref(), Some(dir.path()));
}

/// passes the lifecycle's refusals through and turns a bad manifest or a failing contributor into PROFILE_NOT_READY
#[rt::test]
async fn refusals_pass_through_and_other_failures_are_not_ready() {
    let refused = async |answer, agent: &str, account_id: &str| {
        let error = resolver(answer, None)(request(agent, account_id)).await.unwrap_err();
        error.downcast_ref::<SessionProfileError>().unwrap().clone()
    };
    for error in [
        session_profile_errors::not_found("p1"),
        session_profile_errors::not_ready("Preparing Codex failed: boom"),
        session_profile_errors::unsupported_agent("Codex"),
    ] {
        assert_eq!(refused(Err(error.clone().into()), "codex", "a").await, error);
    }
    let missing = temp_dir("orq-launch-");
    let error = refused(ready(SessionProfileAgentId::Codex, "a", &missing), "codex", "a").await;
    assert_eq!(error.code.as_str(), "PROFILE_NOT_READY");
    assert!(error.message.contains("manifest is missing"), "{}", error.message);
    let dir = prepared_dir("grok").await;
    let error = refused(ready(SessionProfileAgentId::Grok, "a", &dir), "grok", "a").await;
    assert_eq!(error.code.as_str(), "PROFILE_NOT_READY");
    assert!(error.message.contains("account's home is not known"), "{}", error.message);
    let error = refused(Err(Error::new("never asked")), "pi", "").await;
    assert_eq!(error.code.as_str(), "PROFILE_UNSUPPORTED_AGENT");
}

struct FakeSource {
    events: SessionProfileServiceEvents,
    answer: Deferred<rt::Result<SessionProfileListResponse>>,
}
#[async_trait(?Send)]
impl SessionProfileNamesSource for FakeSource {
    async fn list(&self) -> rt::Result<SessionProfileListResponse> {
        self.answer.promise().await
    }
    fn events(&self) -> SessionProfileServiceEvents {
        self.events.clone()
    }
}

fn sorted(names: &SessionProfileNames) -> Option<Vec<String>> {
    let mut ids = names.live_ids()?;
    ids.sort();
    Some(ids)
}

fn ids(ids: &[&str]) -> Option<Vec<String>> {
    Some(ids.iter().map(|&id| id.to_owned()).collect())
}

/// liveIds: unknown until the first list lands, then the existing profiles (unreadable ones too), following creates and deletes
#[rt::test]
async fn live_ids_are_unknown_until_listed_then_follow_creates_and_deletes() {
    let source = Rc::new(FakeSource { events: SessionProfileServiceEvents::default(), answer: Deferred::new() });
    let changed = |id: &str| {
        source.events.changed.emit(&SessionProfileChangedPayload { profile_id: id.into(), ..Default::default() });
    };
    let deleted = |id: &str| {
        source.events.deleted.emit(&SessionProfileDeletedPayload { profile_id: id.into() });
    };
    let names = SessionProfileNames::new();
    let tracked = names.track(source.clone());
    assert_eq!(names.live_ids(), None, "not listed yet: unknown, never none");
    changed("p3");
    deleted("p2");
    let profile = |id: &str, name: &str| SessionProfileSummary { id: id.into(), name: name.into(), ..Default::default() };
    source.answer.resolve(Ok(SessionProfileListResponse {
        profiles: vec![profile("p1", "A"), profile("p2", "B")],
        errors: vec![SessionProfileListError { profile_id: "p-broken".into(), ..Default::default() }],
    }));
    tracked.await;
    assert_eq!(sorted(&names), ids(&["p-broken", "p1", "p3"]), "a list read older than the delete does not revive p2");
    deleted("p1");
    assert_eq!(sorted(&names), ids(&["p-broken", "p3"]));
    changed("p1");
    assert_eq!(sorted(&names), ids(&["p-broken", "p1", "p3"]), "a recreated profile becomes live again");
}

/// liveIds stays unknown when the list cannot be read
#[rt::test]
async fn live_ids_stay_unknown_when_the_list_cannot_be_read() {
    let source = FakeSource { events: SessionProfileServiceEvents::default(), answer: Deferred::new() };
    source.answer.reject(Error::new("EACCES"));
    let names = SessionProfileNames::new();
    names.track(Rc::new(source)).await;
    assert_eq!(names.live_ids(), None);
}
