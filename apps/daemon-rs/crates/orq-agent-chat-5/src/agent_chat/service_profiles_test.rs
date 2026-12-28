//! Port of apps/daemon/src/agent-chat/service-profiles.test.ts
//!
//! Agent Profiles' launch plumbing on the daemon side: create, fork, its reconcile, the account
//! switch and the profile switch all resolve the profile (a fake lifecycle + contributor), apply the contribution over the account's launch, send
//! `profile` to the host and persist `profileId` on the tab; the refresh the host asks before every session start; the leases read; the capability
//! refusal; the unattended fail-fast.
use super::service_boxes_test::{Answer, FakeHost, assert_refused, health, options};
use super::*;
use fastify::{Fastify, FastifyOptions, Inject, InjectResponse};
use orq_agent_chat_2::agent_chat::profile_launch_route::{ThreadLaunchProfileRouteDeps, register_thread_launch_profile_route};
use orq_agent_host_support_1::agent_host::host_protocol::{HostThreadProfile, HostThreadProfileFallback, daemon_routes_for_host};
use orq_api_agent_chat_13::api_pkg::agent_chat::{ChatBusySwitchState, ChatBusySwitchStep};
use orq_root_3::session_profiles::errors::session_profile_errors;
use orq_session_profiles_3::session_profiles::launch::{
    ProfileLaunchContribution, ProfileLaunchRequest, ResolvedProfileLaunch, apply_profile_contribution,
};
use rt::json::{self, from_value};
use rt::Error;
use serde_json::json;

fn codex() -> Value {
    json!({
        "id": "codex",
        "name": "Codex",
        "kind": "agent",
        "bin": ["codex"],
        "resolvedBin": "/usr/bin/codex",
        "enabled": true,
        "installState": "idle",
        "env": { "FROM_ENV_FILE": "1" },
        "chat": { "adapter": "codex" }
    })
}

/// What the fake lifecycle answers per profile id.
#[derive(Clone, Copy, PartialEq)]
enum ProfileBehaviour {
    Ready,
    Deleted,
    NotReady,
}
use ProfileBehaviour::{Deleted, NotReady, Ready};

struct HostState {
    created: RefCell<Vec<Value>>,
    /// `(parent id, body)`.
    forks: RefCell<Vec<(String, Value)>>,
    /// The `POST …/identity` bodies.
    identities: RefCell<Vec<Value>>,
    refuse_identity: RefCell<Option<(i64, Value)>>,
    /// Drop the next fork's answer after the host took it (a lost answer), once.
    drop_fork_answer: Cell<bool>,
    /// Set: the `lineage` a fork is answered with.
    fork_lineage: RefCell<Option<Value>>,
    leases_answer: RefCell<(i64, Value)>,
    /// Set: the identity answer's `profileId` (what the host's thread names, e.g. a replayed receipt's).
    identity_profile_id: RefCell<Option<Value>>,
    /// What `/health` reports as the host's instance (a change = another host took over).
    host_instance_id: Cell<&'static str>,
}
impl HostState {
    fn answer(&self, capability: bool, method: &str, url: &str, body: &str) -> Answer {
        if url == "/health" {
            return Answer::Json(200, health(self.host_instance_id.get(), capability.then(|| json!({ "sessionProfiles": 1 }))));
        }
        let segments: Vec<&str> = url.split('/').skip(1).collect();
        match (method, segments.as_slice()) {
            ("POST", ["threads"]) => {
                self.created.borrow_mut().push(json::parse(body).unwrap());
                Answer::Json(200, json!({}))
            }
            ("POST", ["threads", parent_id, "fork"]) => {
                let request = json::parse(body).unwrap();
                let child_id = request["threadId"].clone();
                self.forks.borrow_mut().push(((*parent_id).to_owned(), request));
                if self.drop_fork_answer.take() {
                    return Answer::Destroy;
                }
                let lineage = self.fork_lineage.borrow().clone().unwrap_or_else(|| {
                    json!({
                        "parentThreadId": parent_id,
                        "relation": "fork",
                        "forkedFrom": { "turnId": "t1" },
                        "createdAt": "2026-10-18T00:00:00.000Z"
                    })
                });
                Answer::Json(200, json!({ "head": { "id": child_id, "lineage": lineage }, "strategy": "native", "lineage": lineage }))
            }
            ("POST", ["threads", _, "identity"]) => {
                self.identities.borrow_mut().push(json::parse(body).unwrap());
                if let Some((status, body)) = self.refuse_identity.borrow().clone() {
                    return Answer::Json(status, body);
                }
                let mut answer = json!({ "seq": 42 });
                if let Some(profile_id) = self.identity_profile_id.borrow().clone() {
                    answer["profileId"] = profile_id;
                }
                Answer::Json(200, answer)
            }
            ("GET", ["profiles", "leases"]) => {
                let (status, body) = self.leases_answer.borrow().clone();
                Answer::Json(status, body)
            }
            _ => Answer::Json(200, json!({})),
        }
    }
}

struct Fixture {
    host: FakeHost,
    state: Rc<HostState>,
    service: Rc<AgentChatService>,
    resolves: Rc<RefCell<Vec<ProfileLaunchRequest>>>,
    profiles: Rc<RefCell<IndexMap<String, ProfileBehaviour>>>,
}

/// The fake per-agent contribution: a prepared CODEX_HOME and a keyed server, per profile.
fn contribution_for(profile_id: &str) -> ProfileLaunchContribution {
    ProfileLaunchContribution {
        env: Some(Env::from([
            ("CODEX_HOME".to_owned(), format!("/prepared/{profile_id}/home")),
            ("PROFILE_MARK".to_owned(), profile_id.to_owned()),
        ])),
        unset_env: Some(vec!["OPENAI_API_KEY".into()]),
        home_path: None,
        server_pool: Some(from_value(json!({ "key": format!("profile:{profile_id}") })).unwrap()),
    }
}

impl Fixture {
    async fn new() -> Self {
        Self::with(true, true).await
    }
    async fn with(capability: bool, wired: bool) -> Self {
        let state = Rc::new(HostState {
            created: RefCell::default(),
            forks: RefCell::default(),
            identities: RefCell::default(),
            refuse_identity: RefCell::default(),
            drop_fork_answer: Cell::default(),
            fork_lineage: RefCell::default(),
            leases_answer: RefCell::new((200, json!({ "preparedDirs": ["/prepared/p1/v3"] }))),
            identity_profile_id: RefCell::default(),
            host_instance_id: Cell::new("host-1"),
        });
        let answering = state.clone();
        let host = FakeHost::start("orq-chat-profiles-", move |method, url, body| answering.answer(capability, method, url, body)).await;
        let resolves: Rc<RefCell<Vec<ProfileLaunchRequest>>> = Rc::default();
        let profiles = Rc::new(RefCell::new(IndexMap::from([("p1".to_owned(), Ready), ("p2".to_owned(), Ready)])));
        let mut opts = options(host.dir.path(), codex(), |account| ChatLaunchEnv {
            env: Env::from([
                ("CODEX_HOME".to_owned(), format!("/homes/{account}")),
                ("OPENAI_API_KEY".to_owned(), "never-in-a-profile".to_owned()),
            ]),
            ..Default::default()
        });
        opts.list_managed_accounts = Some(Rc::new(|| {
            let account = |id: &str| {
                json!({ "id": id, "agent": "codex", "label": id, "createdAt": "2026-10-18T00:00:00.000Z" })
            };
            from_value(json!({ "accounts": [account("acc-1"), account("acc-2")], "defaults": {} })).unwrap()
        }));
        opts.session_profiles = wired.then(|| Self::session_profiles(&resolves, &profiles));
        let service = AgentChatService::new(opts);
        service.init().await.unwrap();
        Self { host, state, service, resolves, profiles }
    }
    fn session_profiles(
        resolves: &Rc<RefCell<Vec<ProfileLaunchRequest>>>, profiles: &Rc<RefCell<IndexMap<String, ProfileBehaviour>>>,
    ) -> ChatSessionProfiles {
        let (resolves, profiles) = (resolves.clone(), profiles.clone());
        ChatSessionProfiles {
            resolve: Rc::new(move |request| {
                resolves.borrow_mut().push(request.clone());
                let behaviour = profiles.borrow().get(&request.profile_id).copied().unwrap_or(Deleted);
                Box::pin(async move {
                    let id = &request.profile_id;
                    match behaviour {
                        Deleted => Err(session_profile_errors::not_found(id).into()),
                        NotReady => Err(session_profile_errors::not_ready("Preparing Codex failed: no login.").into()),
                        Ready => {
                            let account_key = if request.account_id.is_empty() { "system" } else { &request.account_id };
                            Ok(ResolvedProfileLaunch {
                                profile: HostThreadProfile {
                                    profile_id: id.clone(),
                                    revision: "3".into(),
                                    prepared_dir: format!("/prepared/{id}/codex/{account_key}"),
                                },
                                fields: apply_profile_contribution(&request.base, &contribution_for(id), "CODEX_HOME"),
                            })
                        }
                    }
                })
            }),
            // As `index.ts` wires it: the store's durable `deleted.json`, read on demand.
            profile_name: Some(Rc::new(|profile_id| Box::pin(async move { Ok((profile_id == "gone").then(|| "Video".to_owned())) }))),
            catalog: Some(Rc::new(|profile_id, agent| {
                Box::pin(async move {
                    if profile_id == "gone" {
                        return Err(session_profile_errors::not_found(&profile_id).into());
                    }
                    Ok(composer_catalog(&profile_id, agent.as_str()))
                })
            })),
        }
    }

    async fn create(&self, extra: Value) -> Result<SessionSummary> {
        let mut body = json!({ "kind": "agent-chat", "refId": "codex", "projectPath": "/w/p", "cwd": "/w/p", "accountId": "acc-1" });
        body.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        self.service.create_session(CreateAgentChatRequest::from_body(&body), 0).await
    }
    fn set_profile(&self, id: &str, behaviour: ProfileBehaviour) {
        self.profiles.borrow_mut().insert(id.into(), behaviour);
    }
    fn switch_profile(&self, id: &str, command_id: &str, profile_id: Value) -> Promise<Result<CommandReceiptResponse>> {
        self.service.switch_profile(id, SwitchProfileInput { command_id: command_id.into(), profile_id: Some(profile_id) })
    }
    async fn switch_account(&self, id: &str, command_id: &str, account_id: &str) -> Result<CommandReceiptResponse> {
        let input = from_value(json!({ "commandId": command_id, "accountId": account_id })).unwrap();
        self.service.switch_account(id, input).await
    }
    fn created(&self, index: usize) -> Value {
        self.state.created.borrow()[index].clone()
    }
    /// A fork's body.
    fn fork(&self, index: usize) -> Value {
        self.state.forks.borrow()[index].1.clone()
    }
    fn identity(&self, index: usize) -> Value {
        self.state.identities.borrow()[index].clone()
    }
    /// `(profile, account)` of every resolve.
    fn resolved(&self) -> Vec<(String, String)> {
        self.resolves.borrow().iter().map(|r| (r.profile_id.clone(), r.account_id.clone())).collect()
    }
    fn last_resolve(&self) -> ProfileLaunchRequest {
        self.resolves.borrow().last().unwrap().clone()
    }
    fn tab(&self, id: &str) -> SessionSummary {
        self.service.chat.get(id).unwrap()
    }
    fn record(&self, id: &str) -> Value {
        json::to_value(self.service.chat.records().iter().find(|record| record.id == id).unwrap())
    }
    async fn cleanup(self) {
        self.service.stop().await;
        self.host.close().await;
    }
}

fn composer_catalog(profile_id: &str, agent: &str) -> ProfileCatalog {
    ProfileCatalog {
        slash_commands: vec![from_value(json!({ "name": "compact" })).unwrap()],
        skills: vec![from_value(json!({ "name": format!("{profile_id}-{agent}"), "path": "/s/SKILL.md", "enabled": true })).unwrap()],
    }
}

fn prepared(profile_id: &str, account_id: &str) -> Value {
    json!({ "profileId": profile_id, "revision": "3", "preparedDir": format!("/prepared/{profile_id}/codex/{account_id}") })
}

fn pair(profile_id: &str, account_id: &str) -> (String, String) {
    (profile_id.into(), account_id.into())
}

fn named(profile_id: &str) -> Option<Option<String>> {
    Some(Some(profile_id.into()))
}
/// `profileId: null`.
const GLOBAL: Option<Option<String>> = Some(None);

/// "a create with a profile applies its contribution, sends it to the host and records it on the tab"
#[rt::test]
async fn a_create_with_a_profile_applies_its_contribution_sends_it_to_the_host_and_records_it_on_the_tab() {
    let f = Fixture::new().await;
    let summary = f.create(json!({ "profileId": "p1" })).await.unwrap();
    {
        let resolves = f.resolves.borrow();
        assert_eq!(resolves.len(), 1);
        let r = &resolves[0];
        assert_eq!([&*r.profile_id, &*r.agent, &*r.account_id, &*r.project_path], ["p1", "codex", "acc-1", "/w/p"]);
    }
    let body = f.created(0);
    assert_eq!(body["profile"], prepared("p1", "acc-1"));
    assert_eq!(body["profileId"], "p1");
    assert_eq!(body["launchEnv"]["CODEX_HOME"], "/prepared/p1/home", "the contribution wins over the account's home");
    assert_eq!(body["launchEnv"]["FROM_ENV_FILE"], "1", "the registry entry's env is still there");
    assert!(body["launchEnv"].get("OPENAI_API_KEY").is_none(), "unset by the contribution");
    assert_eq!(body["unsetEnv"], json!(["OPENAI_API_KEY"]));
    assert_eq!(body["homePath"], "/prepared/p1/home", "homePath follows the home variable to the prepared home");
    assert_eq!(body["serverPool"], json!({ "key": "profile:p1" }));
    assert_eq!(summary.profile_id, named("p1"));
    let record = f.record(&summary.id);
    assert_eq!(record["chat"]["profileId"], "p1");
    assert!(record["chat"].get("unattended").is_none());
    f.cleanup().await;
}

/// "the composer's fallback catalog is the chat's profile's, for the chat's agent; none for Global or a gone profile"
#[rt::test]
async fn the_composers_fallback_catalog_is_the_chats_profiles_for_the_chats_agent_none_for_global_or_a_gone_profile() {
    let f = Fixture::new().await;
    let catalog = f.service.route_deps().profile_catalog.unwrap();
    let profiled = f.create(json!({ "profileId": "p1" })).await.unwrap();
    assert_eq!(catalog(profiled.clone()).await.unwrap(), Some(composer_catalog("p1", "codex")));
    assert_eq!(catalog(f.create(json!({})).await.unwrap()).await.unwrap(), None, "a Global chat");
    let gone = SessionSummary { profile_id: named("gone"), ..profiled };
    assert_eq!(catalog(gone).await.unwrap(), None, "a profile that cannot be read");
    f.cleanup().await;
}

/// "a create without one is Global: no profile on the wire, null on the summary"
#[rt::test]
async fn a_create_without_one_is_global_no_profile_on_the_wire_null_on_the_summary() {
    let f = Fixture::new().await;
    let summary = f.create(json!({})).await.unwrap();
    assert_eq!(f.resolves.borrow().len(), 0);
    let body = f.created(0);
    assert!(body.get("profile").is_none());
    assert_eq!(body["launchEnv"]["CODEX_HOME"], "/homes/acc-1");
    assert_eq!(body["homePath"], "/homes/acc-1");
    assert_eq!(summary.profile_id, GLOBAL);
    f.cleanup().await;
}

/// "a create naming a profile that is gone or not ready fails with the profile's code, and opens no tab"
#[rt::test]
async fn a_create_naming_a_profile_that_is_gone_or_not_ready_fails_with_the_profiles_code_and_opens_no_tab() {
    let f = Fixture::new().await;
    f.set_profile("p3", NotReady);
    assert_refused(f.create(json!({ "profileId": "gone" })).await, "PROFILE_NOT_FOUND");
    let refusal = assert_refused(f.create(json!({ "profileId": "p3" })).await, "PROFILE_NOT_READY");
    assert!(refusal.message().contains("no login"));
    assert_refused(f.create(json!({ "profileId": "" })).await, "INVALID_COMMAND");
    assert_eq!(f.state.created.borrow().len(), 0);
    assert_eq!(f.service.chat.list(None).len(), 0);
    f.cleanup().await;
}

/// "a profile is refused while the host does not run profile threads, or before profiles are wired"
#[rt::test]
async fn a_profile_is_refused_while_the_host_does_not_run_profile_threads_or_before_profiles_are_wired() {
    let older = Fixture::with(false, true).await;
    let refusal = assert_refused(older.create(json!({ "profileId": "p1" })).await, "COMMAND_REJECTED");
    assert!(refusal.message().contains("updated agent host"));
    assert_eq!(older.state.created.borrow().len(), 0);
    let global = older.create(json!({})).await.unwrap();
    assert_refused(older.switch_profile(&global.id, "c1", json!("p1")).await, "COMMAND_REJECTED");
    assert_eq!(older.state.identities.borrow().len(), 0);
    older.cleanup().await;
    let unwired = Fixture::with(true, false).await;
    assert_refused(unwired.create(json!({ "profileId": "p1" })).await, "COMMAND_REJECTED");
    unwired.cleanup().await;
}

/// "an unattended create persists the flag on the tab record"
#[rt::test]
async fn an_unattended_create_persists_the_flag_on_the_tab_record() {
    let f = Fixture::new().await;
    let extra = json!({ "profileId": "p1", "chat": { "modelSelection": { "model": "" }, "unattended": true } });
    let summary = f.create(extra).await.unwrap();
    assert_eq!(f.record(&summary.id)["chat"]["unattended"], true);
    assert!(f.service.chat.is_unattended(&summary.id));
    f.cleanup().await;
}

/// "a fork inherits the parent's profile under the parent's account unless the request names one"
#[rt::test]
async fn a_fork_inherits_the_parents_profile_under_the_parents_account_unless_the_request_names_one() {
    let f = Fixture::new().await;
    let parent = f.create(json!({ "profileId": "p1" })).await.unwrap();
    f.resolves.borrow_mut().clear();
    let inherited = f.service.fork_session(&parent.id, json!({}), 1).await.unwrap();
    assert_eq!(f.resolved(), [pair("p1", "acc-1")]);
    assert_eq!(f.fork(0)["profile"], prepared("p1", "acc-1"));
    assert_eq!(f.fork(0)["launchEnv"]["CODEX_HOME"], "/prepared/p1/home");
    assert_eq!(inherited.session.profile_id, named("p1"));

    let other = f.service.fork_session(&parent.id, json!({ "profileId": "p2" }), 2).await.unwrap();
    assert_eq!(f.fork(1)["profile"]["profileId"], "p2");
    assert_eq!(f.fork(1)["serverPool"], json!({ "key": "profile:p2" }));
    assert_eq!(other.session.profile_id, named("p2"));

    let global = f.service.fork_session(&parent.id, json!({ "profileId": null }), 3).await.unwrap();
    let body = f.fork(2);
    assert_eq!(body.get("profile"), Some(&Value::Null), "Global, said explicitly so the host does not inherit");
    assert_eq!(body.get("profileId"), Some(&Value::Null));
    assert_eq!(body["launchEnv"]["CODEX_HOME"], "/homes/acc-1");
    assert_eq!(global.session.profile_id, GLOBAL);
    f.cleanup().await;
}

/// "a fork of a chat whose profile was deleted goes ahead interactively as Global with the notice, never unattended"
#[rt::test]
async fn a_fork_of_a_chat_whose_profile_was_deleted_goes_ahead_interactively_as_global_with_the_notice_never_unattended() {
    let f = Fixture::new().await;
    f.set_profile("doomed", Ready);
    let parent = f.create(json!({ "profileId": "doomed" })).await.unwrap();
    f.set_profile("doomed", Deleted);
    let child = f.service.fork_session(&parent.id, json!({}), 1).await.unwrap();
    let body = f.fork(0);
    // Global now, said explicitly: the parent's launch.json names a version the delete may have collected.
    assert_eq!(body.get("profile"), Some(&Value::Null));
    assert_eq!(body.get("profileId"), Some(&Value::Null));
    let fallback = json!({ "previousProfileId": "doomed", "notice": "This chat's Agent Profile was deleted; it now uses Global." });
    assert_eq!(body["profileFallback"], fallback);
    assert_eq!(body["launchEnv"]["CODEX_HOME"], "/homes/acc-1");
    assert_eq!(child.session.profile_id, GLOBAL, "the tab mirrors Global");
    assert_refused(f.service.fork_session(&parent.id, json!({ "unattended": true }), 2).await, "PROFILE_NOT_FOUND");
    // A profile the request names must apply.
    assert_refused(f.service.fork_session(&parent.id, json!({ "profileId": "doomed" }), 3).await, "PROFILE_NOT_FOUND");
    assert_eq!(f.state.forks.borrow().len(), 1);
    f.cleanup().await;
}

/// "a fork's reconcile re-sends the child's profile with confirmOnly"
#[rt::test]
async fn a_forks_reconcile_re_sends_the_childs_profile_with_confirm_only() {
    let f = Fixture::new().await;
    let parent = f.create(json!({ "profileId": "p1" })).await.unwrap();
    f.state.drop_fork_answer.set(true);
    let lost = f.service.fork_session(&parent.id, json!({ "commandId": "k1", "profileId": "p2" }), 1).await;
    assert!(lost.is_err());
    f.service.reconcile_forks().await;
    let forks = f.state.forks.borrow().clone();
    let (_, confirm) = forks.iter().find(|(_, body)| body["confirmOnly"] == true).expect("the reconcile asked the host");
    assert_eq!(confirm["profile"]["profileId"], "p2");
    assert_eq!(confirm["launchEnv"]["CODEX_HOME"], "/prepared/p2/home");
    f.cleanup().await;
}

/// "an account switch sends the profile prepared for the NEW account; a deleted one is left to the refresh"
#[rt::test]
async fn an_account_switch_sends_the_profile_prepared_for_the_new_account_a_deleted_one_is_left_to_the_refresh() {
    let f = Fixture::new().await;
    let summary = f.create(json!({ "profileId": "p1" })).await.unwrap();
    f.resolves.borrow_mut().clear();
    f.switch_account(&summary.id, "c1", "acc-2").await.unwrap();
    assert_eq!(f.resolved(), [pair("p1", "acc-2")]);
    let body = f.identity(0);
    assert_eq!(body["accountId"], "acc-2");
    assert_eq!(body["profile"], prepared("p1", "acc-2"));
    assert_eq!(body["homePath"], "/prepared/p1/home");

    f.set_profile("p1", NotReady);
    assert_refused(f.switch_account(&summary.id, "c2", "acc-1").await, "PROFILE_NOT_READY");
    assert_eq!(f.tab(&summary.id).account_id.as_deref(), Some("acc-2"), "a refused switch moves nothing");

    f.set_profile("p1", Deleted);
    f.switch_account(&summary.id, "c3", "acc-1").await.unwrap();
    let last = f.state.identities.borrow().last().unwrap().clone();
    assert!(last.get("profile").is_none(), "absent = the thread keeps its profile until its next start's refresh");
    assert_eq!(last["launchEnv"]["CODEX_HOME"], "/homes/acc-1");
    f.cleanup().await;
}

/// "a profile switch resolves the profile, switches the host with it, THEN records it on the tab"
#[rt::test]
async fn a_profile_switch_resolves_the_profile_switches_the_host_with_it_then_records_it_on_the_tab() {
    let f = Fixture::new().await;
    let summary = f.create(json!({})).await.unwrap();
    let receipt = f.switch_profile(&summary.id, "c1", json!("p2")).await.unwrap();
    assert_eq!(json::to_value(&receipt), json!({ "seq": 42 }));
    let body = f.identity(0);
    assert_eq!(body["commandId"], "c1");
    assert_eq!(body["accountId"], "acc-1", "the account stays pinned");
    assert_eq!(body["profile"], prepared("p2", "acc-1"));
    assert_eq!(body["profileId"], "p2");
    assert_eq!(body["launchEnv"]["CODEX_HOME"], "/prepared/p2/home");
    assert_eq!(body["serverPool"], json!({ "key": "profile:p2" }));
    assert_eq!(f.tab(&summary.id).profile_id, named("p2"));
    assert_eq!(f.record(&summary.id)["chat"]["profileId"], "p2");

    f.switch_profile(&summary.id, "c2", Value::Null).await.unwrap();
    let back = f.identity(1);
    assert_eq!(back.get("profile"), Some(&Value::Null));
    assert_eq!(back.get("profileId"), Some(&Value::Null));
    assert_eq!(back["launchEnv"]["CODEX_HOME"], "/homes/acc-1");
    assert_eq!(f.tab(&summary.id).profile_id, GLOBAL);
    assert!(f.record(&summary.id)["chat"].get("profileId").is_none());
    f.cleanup().await;
}

/// "an account switch and a profile switch asked together run in turn: neither undoes the other"
#[rt::test]
async fn an_account_switch_and_a_profile_switch_asked_together_run_in_turn_neither_undoes_the_other() {
    let f = Fixture::new().await;
    let id = f.create(json!({})).await.unwrap().id;
    let to_account = |command_id: &str, account_id: &str| {
        let input = from_value(json!({ "commandId": command_id, "accountId": account_id })).unwrap();
        let (service, id) = (f.service.clone(), id.clone());
        rt::spawn(async move { service.switch_account(&id, input).await })
    };
    let (account, profile) = (to_account("c1", "acc-2"), f.switch_profile(&id, "c2", json!("p1")));
    account.await.unwrap();
    profile.await.unwrap();
    let (profile, account) = (f.switch_profile(&id, "c3", json!("p2")), to_account("c4", "acc-1"));
    profile.await.unwrap();
    account.await.unwrap();
    let sent: Vec<_> = f.state.identities.borrow().iter().map(|body| (body["accountId"].clone(), body["profile"]["preparedDir"].clone())).collect();
    let expected = [
        (json!("acc-2"), Value::Null),
        (json!("acc-2"), json!("/prepared/p1/codex/acc-2")),
        (json!("acc-2"), json!("/prepared/p2/codex/acc-2")),
        (json!("acc-1"), json!("/prepared/p2/codex/acc-1")),
    ];
    assert_eq!(sent, expected, "each is composed from what the one before left");
    let tab = f.tab(&id);
    assert_eq!((tab.account_id.as_deref(), tab.profile_id), (Some("acc-1"), named("p2")));
    f.cleanup().await;
}

/// "while a busy account switch stands on the tab, a profile switch is refused before it reaches the host"
#[rt::test]
async fn while_a_busy_account_switch_stands_on_the_tab_a_profile_switch_is_refused_before_it_reaches_the_host() {
    let f = Fixture::new().await;
    let summary = f.create(json!({})).await.unwrap();
    let state = ChatBusySwitchState {
        command_id: "sw-1".into(),
        from_account_id: "acc-1".into(),
        to_account_id: "acc-2".into(),
        started_at: rt::date::now_iso(),
        step: ChatBusySwitchStep::Settling,
        goal: None,
    };
    f.service.chat.set_account_switch(&summary.id, Some(SwitchState { state, nonce: None }));
    let refusal = assert_refused(f.switch_profile(&summary.id, "c1", json!("p2")).await, "COMMAND_REJECTED");
    assert_eq!(refusal.message(), "This chat is moving to another account. Switch the profile once the switch is done.");
    assert_eq!(f.state.identities.borrow().len(), 0);
    f.cleanup().await;
}

/// "a profile switch is idempotent by commandId; a reused id with another profile conflicts; a refusal moves nothing"
#[rt::test]
async fn a_profile_switch_is_idempotent_by_command_id_a_reused_id_with_another_profile_conflicts_a_refusal_moves_nothing() {
    let f = Fixture::new().await;
    let summary = f.create(json!({})).await.unwrap();
    let id = &summary.id;
    let both = [f.switch_profile(id, "c1", json!("p1")), f.switch_profile(id, "c1", json!("p1"))];
    let [a, b] = both.map(|switch| async move { switch.await.unwrap() });
    let (a, b) = (a.await, b.await);
    assert_eq!(a, b);
    assert_eq!(f.switch_profile(id, "c1", json!("p1")).await.unwrap(), a);
    assert_eq!(f.state.identities.borrow().len(), 1, "one host call for every repeat");
    assert_refused(f.switch_profile(id, "c1", json!("p2")).await, "COMMAND_ID_CONFLICT");

    let refusal = json!({ "error": { "code": "COMMAND_REJECTED", "message": "Wait for the turn to finish." } });
    f.state.refuse_identity.replace(Some((409, refusal)));
    assert_refused(f.switch_profile(id, "c2", json!("p2")).await, "COMMAND_REJECTED");
    assert_eq!(f.tab(id).profile_id, named("p1"), "the tab keeps what the host has");
    f.state.refuse_identity.take();
    f.switch_profile(id, "c2", json!("p2")).await.unwrap();
    assert_eq!(f.tab(id).profile_id, named("p2"), "a refused commandId may be retried");

    f.set_profile("p3", NotReady);
    assert_refused(f.switch_profile(id, "c3", json!("p3")).await, "PROFILE_NOT_READY");
    assert_refused(f.switch_profile(id, "c4", json!(5)).await, "INVALID_COMMAND");
    assert_refused(f.switch_profile("nope", "c5", json!("p1")).await, "THREAD_NOT_FOUND");
    f.cleanup().await;
}

/// A refusal frees its command id before whoever awaited it runs on, as TS's `answer.catch(..)`, registered before any caller's, does.
#[rt::test]
async fn a_refused_command_id_is_free_the_moment_its_caller_sees_the_refusal() {
    let f = Rc::new(Fixture::new().await);
    let id = f.create(json!({})).await.unwrap().id;
    let refusal = json!({ "error": { "code": "COMMAND_REJECTED", "message": "Wait for the turn to finish." } });
    f.state.refuse_identity.replace(Some((409, refusal)));
    let (caller, tab) = (f.clone(), id.clone());
    let (refused, retried) = rt::spawn(async move {
        // A task of its own from here on, as a route's handler is.
        rt::promise::tick().await;
        let refused = caller.switch_profile(&tab, "c1", json!("p2")).await;
        caller.state.refuse_identity.take();
        (refused, caller.switch_profile(&tab, "c1", json!("p2")).await)
    })
    .await;
    assert_refused(refused, "COMMAND_REJECTED");
    retried.expect("the retry asks the host again");
    assert_eq!(f.tab(&id).profile_id, named("p2"));
    Rc::into_inner(f).unwrap().cleanup().await;
}

/// A host's fork answer is only cast in TS: an odd `lineage` keeps what the tab recorded, a missing one is the destructuring's `TypeError`. The
/// host holds the child either way, so the tab stays.
#[rt::test]
async fn an_odd_lineage_in_the_hosts_fork_answer_does_not_lose_the_fork() {
    let f = Fixture::new().await;
    let parent = f.create(json!({})).await.unwrap();
    f.state.fork_lineage.replace(Some(json!({ "relation": "grafted" })));
    let forked = f.service.fork_session(&parent.id, json!({}), 1).await.unwrap();
    assert_eq!(forked.lineage.parent_thread_id, parent.id);
    assert_eq!(forked.session.lineage, Some(forked.lineage));

    f.state.fork_lineage.replace(Some(Value::Null));
    let error = f.service.fork_session(&parent.id, json!({ "commandId": "k1" }), 2).await.err().unwrap();
    assert_eq!(error.message(), "Cannot destructure property 'delegationDepth' of 'lineage' as it is null.");
    assert_eq!(f.service.chat.list(None).len(), 3);
    f.cleanup().await;
}

/// "a reused commandId the host answers with another profile (a receipt this daemon forgot) conflicts, and the tab mirrors the host"
#[rt::test]
async fn a_reused_command_id_the_host_answers_with_another_profile_conflicts_and_the_tab_mirrors_the_host() {
    let f = Fixture::new().await;
    let summary = f.create(json!({ "profileId": "p1" })).await.unwrap();
    // As after a daemon restart: the host replays an earlier receipt of this command id, whose command left the thread on p1, not the p2 asked now.
    f.state.identity_profile_id.replace(Some(json!("p1")));
    assert_refused(f.switch_profile(&summary.id, "c-old", json!("p2")).await, "COMMAND_ID_CONFLICT");
    assert_eq!(f.tab(&summary.id).profile_id, named("p1"), "never a profile the host did not apply");
    // An answer that matches records it; an older host's answer (no profileId) records the request.
    f.state.identity_profile_id.replace(Some(json!("p2")));
    f.switch_profile(&summary.id, "c-new", json!("p2")).await.unwrap();
    assert_eq!(f.tab(&summary.id).profile_id, named("p2"));
    f.state.identity_profile_id.take();
    f.switch_profile(&summary.id, "c-newer", Value::Null).await.unwrap();
    assert_eq!(f.tab(&summary.id).profile_id, GLOBAL);
    f.cleanup().await;
}

/// "the refresh at a session start answers the current version, or the deleted profile's fallback with its notice"
#[rt::test]
async fn the_refresh_at_a_session_start_answers_the_current_version_or_the_deleted_profiles_fallback_with_its_notice() {
    let f = Fixture::new().await;
    let summary = f.create(json!({ "profileId": "p1" })).await.unwrap();
    let current = f.service.thread_launch_profile(&summary.id, "p1", None).await.unwrap();
    assert_eq!(json::to_value(&current.profile), prepared("p1", "acc-1"));
    assert_eq!(current.launch_env.unwrap()["CODEX_HOME"], "/prepared/p1/home");
    assert_eq!(current.home_path.as_deref(), Some("/prepared/p1/home"));
    assert_eq!(current.fallback, None);

    f.set_profile("p1", Deleted);
    f.set_profile("gone", Deleted);
    let fallback = f.service.thread_launch_profile(&summary.id, "gone", None).await.unwrap();
    assert_eq!(fallback.profile, None);
    assert_eq!(fallback.launch_env.unwrap()["CODEX_HOME"], "/homes/acc-1", "the account's own launch");
    let expected = HostThreadProfileFallback {
        previous_profile_id: "gone".into(),
        notice: "Agent Profile \"Video\" was deleted; this chat now uses Global.".into(),
    };
    assert_eq!(fallback.fallback, Some(expected));
    assert_eq!(f.tab(&summary.id).profile_id, GLOBAL, "the tab mirrors the fallback");
    f.cleanup().await;
}

/// "the refresh never falls back for an unattended chat, and passes every other refusal through"
#[rt::test]
async fn the_refresh_never_falls_back_for_an_unattended_chat_and_passes_every_other_refusal_through() {
    let f = Fixture::new().await;
    let summary = f.create(json!({ "profileId": "p1", "unattended": true })).await.unwrap();
    f.set_profile("p1", Deleted);
    let refusal = assert_refused(f.service.thread_launch_profile(&summary.id, "p1", None).await, "PROFILE_NOT_FOUND");
    assert!(refusal.message().contains("unattended"));
    assert_eq!(f.tab(&summary.id).profile_id, named("p1"));
    f.set_profile("p1", NotReady);
    assert_refused(f.service.thread_launch_profile(&summary.id, "p1", None).await, "PROFILE_NOT_READY");
    assert_refused(f.service.thread_launch_profile("nope", "p1", None).await, "THREAD_NOT_FOUND");
    f.cleanup().await;
}

/// "the leases are the host's live prepared dirs, and unknown (a rejection) whenever the host cannot say"
#[rt::test]
async fn the_leases_are_the_hosts_live_prepared_dirs_and_unknown_a_rejection_whenever_the_host_cannot_say() {
    let f = Fixture::new().await;
    assert_eq!(f.service.profile_leases().await.unwrap().into_iter().collect::<Vec<_>>(), ["/prepared/p1/v3"]);
    f.state.leases_answer.replace((404, json!({ "error": { "message": "No route for GET /profiles/leases" } })));
    assert!(f.service.profile_leases().await.unwrap_err().message().contains("did not report"));
    f.state.leases_answer.replace((200, json!({ "preparedDirs": [7] })));
    assert!(f.service.profile_leases().await.is_err());
    f.cleanup().await;
}

/// "the refresh realigns the tab with the account the host's thread names (an account switch whose answer was lost)"
#[rt::test]
async fn the_refresh_realigns_the_tab_with_the_account_the_hosts_thread_names() {
    let f = Fixture::new().await;
    let summary = f.create(json!({ "profileId": "p1" })).await.unwrap();
    assert_eq!(f.tab(&summary.id).account_id.as_deref(), Some("acc-1"));
    // The host accepted a switch to acc-2, the daemon died before it recorded it: the host says so.
    let answer = f.service.thread_launch_profile(&summary.id, "p1", Some("acc-2")).await.unwrap();
    assert_eq!(f.last_resolve().account_id, "acc-2", "the profile prepared for the host's account");
    assert_eq!(answer.launch_env.unwrap()["FROM_ENV_FILE"], "1");
    assert_eq!(f.last_resolve().base.launch_env["CODEX_HOME"], "/homes/acc-2", "that account's credentials, never the stale tab's");
    assert_eq!(f.tab(&summary.id).account_id.as_deref(), Some("acc-2"), "the tab mirrors the host again");
    // An older host (no account in the request): the tab's.
    f.service.thread_launch_profile(&summary.id, "p1", None).await.unwrap();
    assert_eq!(f.last_resolve().account_id, "acc-2");
    f.cleanup().await;
}

/// "onHostHealthy fires when a host becomes healthy (the leases are knowable again), not on every health tick"
///
/// TS replaces the supervisor's `onChange`; here each health check of the fake host is the status event (every adoption emits one).
#[rt::test]
async fn on_host_healthy_fires_when_a_host_becomes_healthy_not_on_every_health_tick() {
    let f = Fixture::new().await;
    let emit = async |host_instance_id: &'static str| {
        f.state.host_instance_id.set(host_instance_id);
        f.service.supervisor.check_health().await.unwrap();
    };
    let events = Rc::new(Cell::new(0));
    let heard = events.clone();
    let _statuses = f.service.supervisor.on_change(move |_| heard.set(heard.get() + 1));
    let fired = Rc::new(Cell::new(0));
    let firing = fired.clone();
    let subscription = f.service.on_host_healthy(Rc::new(move || firing.set(firing.get() + 1)));
    emit("host-1").await;
    assert_eq!(fired.get(), 0, "the same healthy host: no edge");
    emit("host-2").await;
    assert_eq!(fired.get(), 1, "another host took over");
    emit("host-2").await;
    assert_eq!(fired.get(), 1);
    subscription.off();
    emit("host-3").await;
    assert_eq!(fired.get(), 1, "unsubscribed");
    assert!(events.get() >= 4, "every check was a status event");
    f.cleanup().await;
}

/// "the host's refresh route is the host's alone, and maps each answer to the status the host reads"
#[rt::test]
async fn the_hosts_refresh_route_is_the_hosts_alone_and_maps_each_answer_to_the_status_the_host_reads() {
    let app = Fastify::new(FastifyOptions::default());
    let accounts: Rc<RefCell<Vec<Option<String>>>> = Rc::default();
    let heard = accounts.clone();
    register_thread_launch_profile_route(&app, ThreadLaunchProfileRouteDeps {
        authorize_host: Rc::new(|authorization| authorization == Some("Bearer host")),
        resolve: Rc::new(move |thread_id, _profile_id, account_id| {
            heard.borrow_mut().push(account_id);
            Box::pin(async move {
                let refuse = |message: &str, code: &str| Err(ChatSessionError::with_code(message, code).into());
                match thread_id.as_str() {
                    "ok" => from_value(json!({ "profile": null, "launchEnv": {} })),
                    "missing" => refuse("No chat session with that id.", "THREAD_NOT_FOUND"),
                    "refused" => refuse("Preparing Codex failed.", "PROFILE_NOT_READY"),
                    "starting" => refuse("Orquester is still starting.", "PROFILES_UNAVAILABLE"),
                    _ => Err(Error::new("boom")),
                }
            })
        }),
        logger: None,
    });
    app.ready().await.unwrap();
    let send = async |body: Value, authorization: &str| -> InjectResponse {
        let request = Inject::post(daemon_routes_for_host::THREAD_LAUNCH_PROFILE).header("authorization", authorization).payload(body);
        app.inject(request).await.unwrap()
    };
    let post = async |thread_id: &str| send(json!({ "threadId": thread_id, "profileId": "p1" }), "Bearer host").await;
    assert_eq!(send(json!({ "threadId": "ok", "profileId": "p1" }), "Bearer nope").await.status_code, 401);
    assert_eq!(send(json!({ "threadId": "ok", "profileId": 3 }), "Bearer host").await.status_code, 400);
    assert_eq!(post("ok").await.status_code, 200);
    let with_account = send(json!({ "threadId": "ok", "profileId": "p1", "accountId": "acc-2" }), "Bearer host").await;
    assert_eq!(with_account.status_code, 200);
    // The host's account passes through; absent from an older host.
    assert_eq!(*accounts.borrow(), [None, Some("acc-2".to_owned())]);
    let missing = post("missing").await;
    assert_eq!(missing.json().unwrap(), json!({ "code": "THREAD_NOT_FOUND", "message": "No chat session with that id." }));
    assert_eq!(missing.status_code, 404);
    let refused = post("refused").await;
    assert_eq!(refused.status_code, 409);
    assert_eq!(refused.json().unwrap()["code"], "PROFILE_NOT_READY");
    assert_eq!(post("starting").await.status_code, 503);
    assert_eq!(post("broken").await.status_code, 503);
    app.close().await.unwrap();
}
