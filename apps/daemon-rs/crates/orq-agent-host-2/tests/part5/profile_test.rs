//! Port of apps/daemon/src/agent-host/orchestration/profile.test.ts
//!
//! Agent Profiles on the host side (spec 2026-10-18 §5.3, §5.6, §7): the profile a thread was created with is recorded in the log, persisted in
//! `launch.json`, handed to EVERY session start, and switched mid-chat through the identity request: a profile-only switch keeping the conversation and
//! never reading as an account switch.
use crate::kit::{activities, assert_code, calls, cmd, host_event, log_of, only, resume, sink, turn};
use indexmap::IndexMap;
use orq_agent_host_2::agent_host::orchestration::testing::{
    ScriptedAdapterOptions, ScriptedCallKind, TestHost, TestHostOptions, TestThreadInput, ThreadLaunchConfig, create_scripted_adapter, create_test_host,
};
use orq_agent_host_boxes_1::agent_host::adapter::StartSessionInput;
use orq_agent_host_support_1::agent_host::host_protocol::{
    CreateHostThreadRequest, HostThreadCreateFields, HostThreadProfile, HostThreadServerPool, SetThreadIdentityRequest,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AccountHomeKind, AgentAdapterId, PROFILE_CHANGED_ACTIVITY_KIND};
use rt::json;
use serde_json::{Value, json};

fn profile(id: &str, revision: &str) -> HostThreadProfile {
    HostThreadProfile {
        profile_id: id.to_owned(),
        revision: revision.to_owned(),
        prepared_dir: format!("/appdir/daemon/session-profiles/prepared/{id}/claude/shared"),
    }
}
fn p1() -> HostThreadProfile {
    profile("p1", "3")
}
fn p2() -> HostThreadProfile {
    profile("p2", "1")
}

/// Every `startSession` input of the thread, as JSON.
fn starts(host: &TestHost, thread_id: &str) -> Vec<Value> {
    let started = calls(&host.adapter, ScriptedCallKind::StartSession);
    started.into_iter().filter(|call| call.thread_id.as_deref() == Some(thread_id)).filter_map(|call| call.detail).collect()
}

fn kinds(host: &TestHost, thread_id: &str) -> Vec<String> {
    activities(&host.store, thread_id).iter().map(|activity| activity.activity_kind.clone()).collect()
}

fn has_kind(host: &TestHost, thread_id: &str, kind: &str) -> bool {
    kinds(host, thread_id).iter().any(|found| found == kind)
}

/// The payload of the row a profile switch writes.
fn profile_row(host: &TestHost, thread_id: &str) -> Value {
    let row = activities(&host.store, thread_id).into_iter().find(|row| row.activity_kind == PROFILE_CHANGED_ACTIVITY_KIND);
    row.expect("a profile-changed row").payload.clone()
}

/// The payload of the last `thread.meta-updated`.
fn last_meta(host: &TestHost, thread_id: &str) -> Value {
    let log = log_of(&host.store, thread_id);
    let meta = log.iter().rev().find_map(|event| event.as_meta_updated()).expect("a thread.meta-updated");
    json::to_value(meta.payload)
}

fn launch_of(host: &TestHost, thread_id: &str) -> ThreadLaunchConfig {
    host.launch_configs.entries.borrow().get(thread_id).cloned().unwrap_or_default()
}

fn head_profile(host: &TestHost, thread_id: &str) -> Option<String> {
    host.store.heads.borrow().get(thread_id).and_then(|head| head.profile_id.clone())
}

fn head_account(host: &TestHost, thread_id: &str) -> Option<String> {
    host.store.heads.borrow().get(thread_id).map(|head| head.account_id.clone())
}

fn cursor_of(host: &TestHost, thread_id: &str) -> Option<Value> {
    host.store.bindings.borrow().get(thread_id).map(|binding| binding.resume_cursor.clone()).filter(|cursor| !cursor.is_null())
}

fn instance_of(host: &TestHost, thread_id: &str) -> Option<String> {
    host.store.bindings.borrow().get(thread_id).and_then(|binding| binding.provider_instance_id.clone())
}

fn last_start(host: &TestHost) -> StartSessionInput {
    host.adapter.last_start().expect("a session was started")
}

fn env(key: &str, value: &str) -> IndexMap<String, String> {
    IndexMap::from([(key.to_owned(), value.to_owned())])
}

/// A switch to `account_id`, its command id fresh.
fn identity(account_id: &str, home: AccountHomeKind) -> SetThreadIdentityRequest {
    SetThreadIdentityRequest { command_id: cmd(), account_id: Some(account_id.to_owned()), home: Some(home), ..Default::default() }
}

/// As ingestion does at a provider's turn end: the turn settles, the child stays live.
async fn complete_turn(host: &TestHost, thread_id: &str) {
    let event_id = format!("turn-end-{thread_id}-{}", cmd());
    let payload = json!({ "session": { "status": "ready", "activeTurnId": null } });
    sink(host, thread_id, vec![host_event(&event_id, thread_id, "thread.session-set", payload, &host.clock.now_iso())]).await;
    host.settle().await.unwrap();
}

/// A profile thread that ran one turn: it has a cursor, a live session, and is idle.
async fn idle_profile_thread() -> (TestHost, String) {
    let host = create_test_host(TestHostOptions::default());
    host.orchestrator.consume(host.adapter.clone()).detach();
    let created = host.create_thread(TestThreadInput {
        account_id: Some("acc1".to_owned()),
        home: Some(AccountHomeKind::Account),
        home_path: Some("/homes/acc1".to_owned()),
        launch_env: Some(env("CLAUDE_CONFIG_DIR", "/homes/acc1")),
        profile: Some(p1()),
        ..Default::default()
    });
    let thread_id = created.await.unwrap();
    turn(&host, &thread_id, "work").await;
    complete_turn(&host, &thread_id).await;
    (host, thread_id)
}

// a profile thread's durable record and launch config

/// "records the profile on thread.created, the head and launch.json, and starts with it"
#[rt::test]
async fn records_the_profile_and_starts_with_it() {
    let host = create_test_host(TestHostOptions::default());
    let input = TestThreadInput { profile: Some(p1()), home_path: Some("/homes/acc1".to_owned()), ..Default::default() };
    let thread_id = host.create_thread(input).await.unwrap();

    let log = log_of(&host.store, &thread_id);
    let created = log.iter().find_map(|event| event.as_created()).expect("thread.created");
    assert_eq!(created.payload.profile_id.as_deref(), Some("p1"));
    assert_eq!(created.payload.profile_revision.as_deref(), Some("3"));
    assert_eq!(head_profile(&host, &thread_id).as_deref(), Some("p1"));
    assert_eq!(launch_of(&host, &thread_id).profile, Some(p1()));
    assert_eq!(launch_of(&host, &thread_id).home_path.as_deref(), Some("/homes/acc1"));

    turn(&host, &thread_id, "work").await;
    assert_eq!(last_start(&host).profile, Some(p1()));
    host.stop().await.unwrap();
}

/// "a thread without one is Global: no profile anywhere"
#[rt::test]
async fn a_thread_without_one_is_global() {
    let host = create_test_host(TestHostOptions::default());
    let thread_id = host.create_thread(TestThreadInput::default()).await.unwrap();
    turn(&host, &thread_id, "work").await;
    let log = log_of(&host.store, &thread_id);
    let created = log.iter().find_map(|event| event.as_created()).expect("thread.created");
    assert!(json::to_value(created.payload).get("profileId").is_none());
    assert_eq!(head_profile(&host, &thread_id), None);
    assert!(host.launch_configs.entries.borrow().get(&thread_id).is_none_or(|launch| launch.profile.is_none()));
    assert!(json::to_value(&last_start(&host)).get("profile").is_none());
    host.stop().await.unwrap();
}

/// "refuses a profileId without its prepared profile, a mismatch, and a profile that does not read"
#[rt::test]
async fn refuses_a_profile_that_is_not_whole() {
    let host = create_test_host(TestHostOptions::default());
    let relative = HostThreadProfile { prepared_dir: "relative".to_owned(), ..p1() };
    let cases = [
        ("a", Some(Some("p1")), None),
        ("b", Some(Some("p2")), Some(Some(p1()))),
        ("c", None, Some(Some(relative))),
        ("d", None, Some(None)),
    ];
    for (thread_id, profile_id, profile) in cases {
        let request = CreateHostThreadRequest {
            fields: HostThreadCreateFields {
                thread_id: thread_id.to_owned(),
                project_path: "/work/project".to_owned(),
                cwd: "/work/project".to_owned(),
                title: "t".to_owned(),
                ref_id: "claude".to_owned(),
                account_id: "acc1".to_owned(),
                home: Some(AccountHomeKind::Account),
                model_selection: Some(json!({ "model": "m" })),
                runtime_mode: Some(json!("approval-required")),
                ..Default::default()
            },
            profile_id: profile_id.map(|id| id.map(str::to_owned)),
            profile,
        };
        assert_code(host.orchestrator.create_thread(request).await, "INVALID_COMMAND");
        assert!(log_of(&host.store, thread_id).is_empty(), "nothing created for {thread_id}");
    }
    host.stop().await.unwrap();
}

// every session start carries the profile

/// "a create-time resume's eager start"
#[rt::test]
async fn a_create_time_resumes_eager_start_carries_it() {
    let host = create_test_host(TestHostOptions::default());
    let input = TestThreadInput { profile: Some(p1()), resume: resume("conv-profile"), ..Default::default() };
    let thread_id = host.create_thread(input).await.unwrap();
    host.settle().await.unwrap();
    assert_eq!(starts(&host, &thread_id).len(), 1);
    assert_eq!(starts(&host, &thread_id)[0]["profile"], json::to_value(&p1()));
    host.stop().await.unwrap();
}

/// "the restart of a session that crashed into error"
#[rt::test]
async fn the_restart_of_a_crashed_session_carries_it() {
    let (host, thread_id) = idle_profile_thread().await;
    let payload = json!({ "session": { "status": "error", "activeTurnId": null, "lastError": "exited" } });
    sink(&host, &thread_id, vec![host_event("crash", &thread_id, "thread.session-set", payload, &host.clock.now_iso())]).await;
    host.settle().await.unwrap();
    turn(&host, &thread_id, "again").await;
    assert_eq!(starts(&host, &thread_id).len(), 2);
    assert_eq!(starts(&host, &thread_id)[1]["profile"], json::to_value(&p1()));
    host.stop().await.unwrap();
}

fn next_host(first: &TestHost) -> TestHost {
    create_test_host(TestHostOptions {
        store: Some(first.store.clone()),
        launch_configs: Some(first.launch_configs.clone()),
        ..Default::default()
    })
}

/// "a host restart's rehydrate, from launch.json and the log alone"
#[rt::test]
async fn a_host_restarts_rehydrate_carries_it() {
    let (first, thread_id) = idle_profile_thread().await;
    first.stop().await.unwrap();

    let next = next_host(&first);
    turn(&next, &thread_id, "after the restart").await;
    assert_eq!(last_start(&next).profile, Some(p1()));
    assert_eq!(head_profile(&next, &thread_id).as_deref(), Some("p1"));
    next.stop().await.unwrap();
}

/// "is REFUSED, not started as Global, when the log names a profile launch.json lost"
#[rt::test]
async fn is_refused_when_launch_json_lost_the_profile() {
    let (first, thread_id) = idle_profile_thread().await;
    first.stop().await.unwrap();
    let without_profile = ThreadLaunchConfig { profile: None, ..launch_of(&first, &thread_id) };
    first.launch_configs.entries.borrow_mut().insert(thread_id.clone(), without_profile);

    let next = next_host(&first);
    turn(&next, &thread_id, "after the restart").await;
    assert_eq!(starts(&next, &thread_id).len(), 0, "no provider child was started");
    let rows = activities(&next.store, &thread_id);
    let failed = rows.iter().rfind(|row| row.activity_kind == "provider.turn.start.failed").expect("the failure is on the timeline");
    assert!(failed.payload["detail"].as_str().unwrap().contains("Agent Profile"), "{}", failed.payload);

    // Naming the profile again repairs it.
    let repair = SetThreadIdentityRequest {
        home_path: Some("/homes/acc1".to_owned()),
        profile: Some(Some(p1())),
        ..identity("acc1", AccountHomeKind::Account)
    };
    next.orchestrator.set_identity(&thread_id, repair).await.unwrap();
    turn(&next, &thread_id, "repaired").await;
    assert_eq!(last_start(&next).profile, Some(p1()));
    next.stop().await.unwrap();
}

/// "an unreadable profile in launch.json fails the start too"
#[rt::test]
async fn an_unreadable_profile_fails_the_start_too() {
    let host = create_test_host(TestHostOptions::default());
    let thread_id = host.create_thread(TestThreadInput { profile: Some(p1()), ..Default::default() }).await.unwrap();
    let unreadable = ThreadLaunchConfig { profile_unreadable: true, ..Default::default() };
    host.launch_configs.entries.borrow_mut().insert(thread_id.clone(), unreadable);
    let next = next_host(&host);
    turn(&next, &thread_id, "work").await;
    assert_eq!(starts(&next, &thread_id).len(), 0);
    let last_error = next.store.heads.borrow()[&thread_id].session.last_error.clone().unwrap_or_default();
    assert!(last_error.contains("could not be read"), "{last_error}");
    host.stop().await.unwrap();
    next.stop().await.unwrap();
}

// switching the profile mid-chat (spec §5.3)

/// "profile-only: rewrites launch.json, records it, restarts with reason profile and KEEPS the cursor"
#[rt::test]
async fn a_profile_only_switch_keeps_the_cursor() {
    let (host, thread_id) = idle_profile_thread().await;
    let cursor = cursor_of(&host, &thread_id);
    assert!(cursor.is_some(), "the first turn learned a cursor");
    let starts_before = starts(&host, &thread_id).len();

    let switch = SetThreadIdentityRequest {
        home_path: Some("/homes/acc1".to_owned()),
        launch_env: Some(env("CLAUDE_CONFIG_DIR", "/homes/acc1")),
        profile_id: Some(Some("p2".to_owned())),
        profile: Some(Some(p2())),
        ..identity("acc1", AccountHomeKind::Account)
    };
    let receipt = host.orchestrator.set_identity(&thread_id, switch).await.unwrap();
    host.settle().await.unwrap();
    assert!(receipt.seq > 0);
    assert_eq!(starts(&host, &thread_id).len(), starts_before, "the switch itself starts nothing");
    assert_eq!(launch_of(&host, &thread_id).profile, Some(p2()));
    assert_eq!(head_profile(&host, &thread_id).as_deref(), Some("p2"));
    assert_eq!(head_account(&host, &thread_id).as_deref(), Some("acc1"));
    assert_eq!(last_meta(&host, &thread_id), json!({ "profileId": "p2", "profileRevision": "1" }), "no account fields");
    assert!(has_kind(&host, &thread_id, PROFILE_CHANGED_ACTIVITY_KIND));
    assert!(!has_kind(&host, &thread_id, "session.identity-changed"), "not an account switch");
    assert_eq!(profile_row(&host, &thread_id), json!({ "profileId": "p2", "previousProfileId": "p1" }));

    turn(&host, &thread_id, "again").await;
    assert_eq!(starts(&host, &thread_id).len(), starts_before + 1);
    let restart = last_start(&host);
    assert_eq!(restart.profile, Some(p2()));
    assert_eq!(restart.resume_cursor, cursor, "the conversation is kept");
    assert_eq!(restart.carry_goal, None, "a goal is not re-created: the account did not move");
    assert_eq!(instance_of(&host, &thread_id).as_deref(), Some("account:acc1"));
    assert!(cursor_of(&host, &thread_id).is_some());
    let restarted_for_the_profile = host.logger.entries.borrow().iter().any(|entry| {
        let detail = json::stringify(&entry.detail);
        entry.message == "agent-host: restarting provider session" && detail.contains("\"profile\"") && !detail.contains("\"account\"")
    });
    assert!(restarted_for_the_profile, "the restart's reason is the profile alone");
    host.stop().await.unwrap();
}

/// "to Global (profile: null): the launch config, the head and the next start drop it"
#[rt::test]
async fn a_switch_to_global_drops_it() {
    let (host, thread_id) = idle_profile_thread().await;
    let cursor = cursor_of(&host, &thread_id);
    let switch = SetThreadIdentityRequest {
        home_path: Some("/homes/acc1".to_owned()),
        profile: Some(None),
        profile_id: Some(None),
        ..identity("acc1", AccountHomeKind::Account)
    };
    host.orchestrator.set_identity(&thread_id, switch).await.unwrap();
    assert_eq!(launch_of(&host, &thread_id).profile, None);
    assert_eq!(head_profile(&host, &thread_id), None);
    assert_eq!(last_meta(&host, &thread_id), json!({ "profileId": "" }), "the log's Global is the empty string");
    assert_eq!(profile_row(&host, &thread_id), json!({ "profileId": null, "previousProfileId": "p1" }));

    turn(&host, &thread_id, "again").await;
    assert_eq!(last_start(&host).profile, None);
    assert_eq!(last_start(&host).resume_cursor, cursor);
    host.stop().await.unwrap();
}

/// "account-only (profile absent): the thread keeps its profile across the account switch"
#[rt::test]
async fn an_account_only_switch_keeps_the_profile() {
    let (host, thread_id) = idle_profile_thread().await;
    let switch = SetThreadIdentityRequest { home_path: Some("/homes/acc2".to_owned()), ..identity("acc2", AccountHomeKind::Account) };
    host.orchestrator.set_identity(&thread_id, switch).await.unwrap();
    assert_eq!(launch_of(&host, &thread_id).profile, Some(p1()));
    assert_eq!(head_profile(&host, &thread_id).as_deref(), Some("p1"));
    assert!(has_kind(&host, &thread_id, "session.identity-changed"));
    assert!(!has_kind(&host, &thread_id, PROFILE_CHANGED_ACTIVITY_KIND));
    assert_eq!(last_meta(&host, &thread_id), json!({ "accountId": "acc2", "home": "account" }));

    turn(&host, &thread_id, "again").await;
    assert_eq!(last_start(&host).profile, Some(p1()));
    assert_eq!(last_start(&host).home.path, "/homes/acc2");
    assert_eq!(instance_of(&host, &thread_id).as_deref(), Some("account:acc2"));
    host.stop().await.unwrap();
}

/// "both: an account switch and a profile switch in one, each recorded"
#[rt::test]
async fn an_account_and_a_profile_switch_in_one() {
    let (host, thread_id) = idle_profile_thread().await;
    let cursor = cursor_of(&host, &thread_id);
    let switch = SetThreadIdentityRequest {
        home_path: Some("/homes/acc2".to_owned()),
        profile: Some(Some(p2())),
        ..identity("acc2", AccountHomeKind::Account)
    };
    host.orchestrator.set_identity(&thread_id, switch).await.unwrap();
    assert_eq!(
        last_meta(&host, &thread_id),
        json!({ "accountId": "acc2", "home": "account", "profileId": "p2", "profileRevision": "1" })
    );
    assert!(has_kind(&host, &thread_id, "session.identity-changed"));
    assert!(has_kind(&host, &thread_id, PROFILE_CHANGED_ACTIVITY_KIND));
    assert_eq!(head_account(&host, &thread_id).as_deref(), Some("acc2"));
    assert_eq!(head_profile(&host, &thread_id).as_deref(), Some("p2"));

    turn(&host, &thread_id, "again").await;
    let restart = last_start(&host);
    assert_eq!(restart.profile, Some(p2()));
    assert_eq!(restart.home.path, "/homes/acc2");
    assert_eq!(restart.resume_cursor, cursor, "as today's account switch: the cursor travels");
    assert_eq!(restart.carry_goal, Some(true), "as today's account switch: the goal is carried");
    host.stop().await.unwrap();
}

/// "a switch with nothing new is a no-op receipt; a mismatched profileId is refused"
#[rt::test]
async fn a_switch_with_nothing_new_is_a_no_op_and_a_mismatch_is_refused() {
    let (host, thread_id) = idle_profile_thread().await;
    let before = log_of(&host.store, &thread_id).len();
    let same = SetThreadIdentityRequest { profile: Some(Some(p1())), ..identity("acc1", AccountHomeKind::Account) };
    host.orchestrator.set_identity(&thread_id, same).await.unwrap();
    assert_eq!(log_of(&host.store, &thread_id).len(), before);
    let mismatched = SetThreadIdentityRequest {
        profile: Some(Some(p2())),
        profile_id: Some(Some("p1".to_owned())),
        ..identity("acc1", AccountHomeKind::Account)
    };
    assert_code(host.orchestrator.set_identity(&thread_id, mismatched).await, "INVALID_COMMAND");
    assert_eq!(head_profile(&host, &thread_id).as_deref(), Some("p1"));
    host.stop().await.unwrap();
}

/// "is refused while a turn runs, in the words of a profile switch"
#[rt::test]
async fn is_refused_while_a_turn_runs() {
    let host = create_test_host(TestHostOptions::default());
    host.orchestrator.consume(host.adapter.clone()).detach();
    let thread_id = host.create_thread(TestThreadInput { profile: Some(p1()), ..Default::default() }).await.unwrap();
    turn(&host, &thread_id, "work").await;
    let switch = SetThreadIdentityRequest { profile: Some(Some(p2())), ..identity("acc1", AccountHomeKind::Account) };
    let refused = assert_code(host.orchestrator.set_identity(&thread_id, switch).await, "COMMAND_REJECTED");
    assert!(refused.message().contains("switching profiles"), "{}", refused.message());
    assert_eq!(launch_of(&host, &thread_id).profile, Some(p1()));
    host.stop().await.unwrap();
}

/// "OpenCode takes a profile switch onto the new profile's server, but still no account switch"
#[rt::test]
async fn open_code_takes_a_profile_switch_but_no_account_switch() {
    let opencode = create_scripted_adapter(ScriptedAdapterOptions { id: Some(AgentAdapterId::Opencode), ..Default::default() });
    let host = create_test_host(TestHostOptions { adapters: only(&opencode), ..Default::default() });
    host.orchestrator.consume(opencode.clone()).detach();
    let pool = |id: &str| HostThreadServerPool {
        key: format!("profile-{id}"),
        env: Some(env("OPENCODE_CONFIG_DIR", &format!("/prepared/{id}/opencode"))),
        unset_env: None,
    };
    let (old_pool, new_pool) = (pool("p1"), pool("p2"));
    let created = host.create_thread(TestThreadInput {
        ref_id: Some("opencode".to_owned()),
        home: Some(AccountHomeKind::System),
        account_id: Some(String::new()),
        server_pool: Some(old_pool.clone()),
        profile: Some(p1()),
        ..Default::default()
    });
    let thread_id = created.await.unwrap();
    turn(&host, &thread_id, "work").await;
    complete_turn(&host, &thread_id).await;
    let cursor = cursor_of(&host, &thread_id);
    assert_eq!(last_start(&host).server_pool, Some(old_pool));

    let switch = SetThreadIdentityRequest {
        server_pool: Some(new_pool.clone()),
        profile: Some(Some(p2())),
        ..identity("", AccountHomeKind::System)
    };
    host.orchestrator.set_identity(&thread_id, switch).await.unwrap();
    assert_eq!(launch_of(&host, &thread_id).server_pool, Some(new_pool.clone()), "serverPool is rewritten");
    turn(&host, &thread_id, "again").await;
    assert_eq!(last_start(&host).server_pool, Some(new_pool));
    assert_eq!(last_start(&host).profile, Some(p2()));
    assert_eq!(last_start(&host).resume_cursor, cursor, "the shared session store resumes on any server");
    complete_turn(&host, &thread_id).await;

    // Back to Global: the global server (no server_pool) and no profile.
    let global = SetThreadIdentityRequest { profile: Some(None), ..identity("", AccountHomeKind::System) };
    host.orchestrator.set_identity(&thread_id, global).await.unwrap();
    assert_eq!(launch_of(&host, &thread_id).server_pool, None);
    turn(&host, &thread_id, "global").await;
    assert_eq!(last_start(&host).server_pool, None);
    assert_eq!(last_start(&host).profile, None);
    complete_turn(&host, &thread_id).await;

    let account = SetThreadIdentityRequest { profile: Some(Some(p2())), ..identity("acc2", AccountHomeKind::Account) };
    assert_code(host.orchestrator.set_identity(&thread_id, account).await, "INVALID_COMMAND");
    host.stop().await.unwrap();
}

/// "an older daemon's account switch (no profile, no serverPool) keeps the profile"
#[rt::test]
async fn an_older_daemons_account_switch_keeps_the_profile() {
    let (host, thread_id) = idle_profile_thread().await;
    let switch = SetThreadIdentityRequest {
        home_path: Some("/homes/acc2".to_owned()),
        launch_env: Some(env("CLAUDE_CONFIG_DIR", "/homes/acc2")),
        ..identity("acc2", AccountHomeKind::Account)
    };
    host.orchestrator.set_identity(&thread_id, switch).await.unwrap();
    assert_eq!(
        launch_of(&host, &thread_id),
        ThreadLaunchConfig {
            launch_env: Some(env("CLAUDE_CONFIG_DIR", "/homes/acc2")),
            home_path: Some("/homes/acc2".to_owned()),
            profile: Some(p1()),
            ..Default::default()
        }
    );
    host.stop().await.unwrap();
}
