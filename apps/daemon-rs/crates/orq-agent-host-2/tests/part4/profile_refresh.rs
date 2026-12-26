//! Port of apps/daemon/src/agent-host/orchestration/profile-refresh.test.ts
//!
//! Agent Profiles: the refresh of a profile thread's launch before every session start (spec 2026-10-18 §5.6, §6.5): a new version is picked up, a
//! removed one never fails the start, a daemon that cannot be asked leaves the persisted version only while its manifest validates, a deleted profile
//! falls back to Global with the notice; and the prepared-dir leases.
use crate::support::*;
use indexmap::IndexMap;
use orq_agent_host_orchestration_1::agent_host::orchestration::launch_profile::{
    DaemonLaunchProfileClientOptions, FetchLaunchProfile, FetchLaunchProfileContext, LaunchProfileAnswer, create_daemon_launch_profile_client,
    parse_launch_profile_response,
};
use orq_agent_host_support_1::agent_host::host_protocol::{
    HostThreadProfile, ThreadLaunchProfileResponse, agent_host_auth_value, daemon_routes_for_host,
};
use orq_session_profiles_3::session_profiles::manifest::{parse_prepared_manifest, write_prepared_manifest};
use rt::http::create_server;
use rt::re;
use rt::testing::{TempDir, temp_dir};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

fn profile(revision: &str, prepared_dir: &str) -> HostThreadProfile {
    HostThreadProfile { profile_id: "p1".to_owned(), revision: revision.to_owned(), prepared_dir: prepared_dir.to_owned() }
}
fn v3() -> HostThreadProfile {
    profile("3", "/prepared/p1/claude/shared/v3")
}
fn v4() -> HostThreadProfile {
    profile("4", "/prepared/p1/claude/shared/v4")
}
fn as_json(profile: &HostThreadProfile) -> Value {
    rt::json::to_value(profile)
}

/// The thread's `startSession` inputs.
fn starts(host: &TestHost, thread_id: &str) -> Vec<Value> {
    details(&host.adapter, ScriptedCallKind::StartSession).into_iter().filter(|input| input["threadId"] == thread_id).collect()
}

async fn complete_turn(host: &TestHost, thread_id: &str) {
    end_turn(host, thread_id).await;
    settle(host).await;
}

/// A daemon whose answers a test scripts, recording what it was asked.
#[derive(Default)]
struct ScriptedDaemon {
    asked: RefCell<Vec<(String, String)>>,
    accounts: RefCell<Vec<Option<String>>>,
}
fn scripted_daemon(answer: LaunchProfileAnswer) -> (Rc<ScriptedDaemon>, TestHostOptions) {
    let daemon = Rc::new(ScriptedDaemon::default());
    let asked = daemon.clone();
    let launch_profile: FetchLaunchProfile = Rc::new(move |thread_id, profile_id, context: Option<FetchLaunchProfileContext>| {
        asked.asked.borrow_mut().push((thread_id.to_owned(), profile_id.to_owned()));
        asked.accounts.borrow_mut().push(context.map(|context| context.account_id));
        let answer = answer.clone();
        Box::pin(async move { answer })
    });
    (daemon, TestHostOptions { launch_profile: Some(launch_profile), ..Default::default() })
}

fn launch(body: Value) -> LaunchProfileAnswer {
    LaunchProfileAnswer::Launch { launch: rt::json::from_value::<ThreadLaunchProfileResponse>(body).unwrap() }
}
fn unavailable(reason: &str) -> LaunchProfileAnswer {
    LaunchProfileAnswer::Unavailable { reason: reason.to_owned() }
}

async fn real_prepared_dir(revision: &str) -> TempDir {
    let dir = temp_dir("orq-refresh-");
    let manifest = json!({
        "schema": 1, "profileId": "p1", "revision": revision, "agent": "claude", "accountKey": "shared", "preparedAt": "2026-10-18T00:00:00.000Z",
        "agentSection": { "plugins": [], "mcpServerNames": [], "hooks": {}, "disableWorkflows": false },
    });
    write_prepared_manifest(dir.path(), &parse_prepared_manifest(&manifest).unwrap()).await.unwrap();
    dir
}

async fn profile_thread(host: &TestHost, profile: HostThreadProfile) -> String {
    host.create_thread(TestThreadInput { profile: Some(profile), ..Default::default() }).await.unwrap()
}

fn env(home: &str) -> Option<IndexMap<String, String>> {
    Some([("CODEX_HOME".to_owned(), home.to_owned())].into_iter().collect())
}

fn last_error(host: &TestHost, thread_id: &str) -> String {
    head(&host.store, thread_id)["session"]["lastError"].as_str().unwrap_or_default().to_owned()
}

// the refresh before a profile thread's session start

/// "picks up the profile's new version and launch fields, rewrites launch.json, and does not restart for it again"
#[rt::test]
async fn picks_up_the_new_version_and_does_not_restart_for_it_again() {
    let (daemon, options) = scripted_daemon(launch(json!({
        "profile": as_json(&v4()), "launchEnv": { "CODEX_HOME": "/prepared/v4/home" }, "homePath": "/prepared/v4/home",
        "serverPool": { "key": "profile:p1" },
    })));
    let host = create_test_host(options);
    host.orchestrator.consume(host.adapter.clone()).detach();
    // Created with v3, whose directory the GC has since removed: the start never reads it.
    let input = TestThreadInput {
        profile: Some(v3()),
        launch_env: env("/homes/acc1"),
        home_path: Some("/homes/acc1".to_owned()),
        ..Default::default()
    };
    let thread_id = host.create_thread(input).await.unwrap();
    turn(&host, &thread_id, "work").await;
    assert_eq!(*daemon.asked.borrow(), [(thread_id.clone(), "p1".to_owned())]);
    assert_eq!(*daemon.accounts.borrow(), [Some("acc1".to_owned())], "the host's own account: the daemon's tab may lag it");
    let first = &starts(&host, &thread_id)[0];
    assert_eq!(first["profile"], as_json(&v4()));
    assert_eq!(first["serverPool"], json!({ "key": "profile:p1" }));
    assert_eq!(first["home"]["path"], "/prepared/v4/home", "the refreshed homePath is the one resolveHome reads");
    let saved = host.launch_configs.entries.borrow()[&thread_id].clone();
    assert_eq!(saved.profile, Some(v4()));
    assert_eq!(saved.launch_env, env("/prepared/v4/home"));
    assert!(events(&host, &thread_id, "thread.meta-updated").is_empty(), "the same profile: nothing to record on the log");
    complete_turn(&host, &thread_id).await;
    turn(&host, &thread_id, "again").await;
    assert_eq!(starts(&host, &thread_id).len(), 1, "the live session is bound to v4: no profile restart");
    stop(&host).await;
}

/// "asks nothing for a Global thread"
#[rt::test]
async fn asks_nothing_for_a_global_thread() {
    let (daemon, options) = scripted_daemon(LaunchProfileAnswer::Refused { code: "X".to_owned(), message: "never".to_owned() });
    let host = create_test_host(options);
    let thread_id = thread(&host).await;
    turn(&host, &thread_id, "work").await;
    assert!(daemon.asked.borrow().is_empty());
    assert_eq!(starts(&host, &thread_id).len(), 1);
    stop(&host).await;
}

/// "fails the start with the daemon's reason when it refuses (never Global)"
#[rt::test]
async fn fails_the_start_with_the_daemons_reason() {
    let refusal = LaunchProfileAnswer::Refused { code: "PROFILE_NOT_READY".to_owned(), message: "Preparing Claude failed: disk full.".to_owned() };
    let (_, options) = scripted_daemon(refusal);
    let host = create_test_host(options);
    let thread_id = profile_thread(&host, v3()).await;
    turn(&host, &thread_id, "work").await;
    assert!(starts(&host, &thread_id).is_empty());
    assert!(re!(r"disk full").test(&last_error(&host, &thread_id)));
    assert_eq!(head(&host.store, &thread_id)["profileId"], "p1", "still the profile's thread");
    stop(&host).await;
}

/// "with the daemon down, launches the persisted version while its manifest validates"
#[rt::test]
async fn with_the_daemon_down_launches_the_persisted_version() {
    let dir = real_prepared_dir("3").await;
    let persisted = profile("3", dir.path());
    let (_, options) = scripted_daemon(unavailable("ECONNREFUSED"));
    let host = create_test_host(options);
    let thread_id = profile_thread(&host, persisted.clone()).await;
    turn(&host, &thread_id, "work").await;
    assert_eq!(starts(&host, &thread_id)[0]["profile"], as_json(&persisted));
    assert!(host.logger.entries.borrow().iter().any(|entry| entry.message.contains("could not refresh")), "said so in the log");
    // …and in the chat: a recent profile edit may not apply to this start.
    let warning = &rows(&host, &thread_id, "runtime.warning")[0];
    assert!(re!(r"could not be reached.*last launched with").test(text(&warning["summary"])));
    assert_eq!(warning["payload"], json!({ "profileId": "p1", "reason": "profile-refresh-unavailable" }));
    assert_eq!(head(&host.store, &thread_id)["profileId"], "p1", "still the profile, never Global");
    stop(&host).await;
}

/// "with the daemon down and the persisted version gone (or another one), fails the start"
#[rt::test]
async fn with_the_daemon_down_and_the_version_gone_fails_the_start() {
    let dir = real_prepared_dir("2").await;
    for profile in [v3(), profile("3", dir.path())] {
        let (_, options) = scripted_daemon(unavailable("the daemon answered 503"));
        let host = create_test_host(options);
        let thread_id = profile_thread(&host, profile.clone()).await;
        turn(&host, &thread_id, "work").await;
        assert!(starts(&host, &thread_id).is_empty(), "{}", profile.prepared_dir);
        assert!(re!(r"could not be reached").test(&last_error(&host, &thread_id)));
        stop(&host).await;
    }
}

/// "a deleted profile's fallback: Global on the log and in launch.json, the notice, and no refresh after"
#[rt::test]
async fn a_deleted_profiles_fallback_is_global_with_the_notice() {
    let notice = "Agent Profile \"Video\" was deleted; this chat now uses Global.";
    let (daemon, options) = scripted_daemon(launch(json!({
        "profile": null, "launchEnv": { "CODEX_HOME": "/homes/acc1" }, "homePath": "/homes/acc1",
        "fallback": { "previousProfileId": "p1", "notice": notice },
    })));
    let host = create_test_host(options);
    host.orchestrator.consume(host.adapter.clone()).detach();
    let input = TestThreadInput { profile: Some(v3()), home_path: Some("/homes/acc1".to_owned()), ..Default::default() };
    let thread_id = host.create_thread(input).await.unwrap();
    turn(&host, &thread_id, "work").await;
    assert!(starts(&host, &thread_id)[0].get("profile").is_none(), "started Global");
    assert!(head(&host.store, &thread_id).get("profileId").is_none());
    assert!(host.launch_configs.entries.borrow()[&thread_id].profile.is_none());
    let meta = events(&host, &thread_id, "thread.meta-updated");
    assert_eq!(pluck(&meta, "/payload/profileId"), [json!("")]);
    let row = &rows(&host, &thread_id, "runtime.warning")[0];
    assert_eq!(row["summary"], notice);
    let payload = row["payload"].as_object().unwrap();
    assert_eq!((&payload["profileId"], &payload["previousProfileId"]), (&Value::Null, &json!("p1")));

    complete_turn(&host, &thread_id).await;
    send(&host, &thread_id, "session/stop", json!({})).await;
    settle(&host).await;
    turn(&host, &thread_id, "later").await;
    assert_eq!(daemon.asked.borrow().len(), 1, "a Global thread asks nothing");
    assert_eq!(starts(&host, &thread_id).len(), 2);
    stop(&host).await;
}

/// "repairs a launch config that lost the profile the log names, from the daemon's answer"
#[rt::test]
async fn repairs_a_launch_config_that_lost_its_profile() {
    let first = test_host();
    let thread_id = profile_thread(&first, v3()).await;
    stop(&first).await;
    first.launch_configs.entries.borrow_mut().insert(thread_id.clone(), Default::default());
    let (daemon, options) = scripted_daemon(launch(json!({ "profile": as_json(&v4()) })));
    let next = create_test_host(TestHostOptions {
        store: Some(first.store.clone()),
        launch_configs: Some(first.launch_configs.clone()),
        ..options
    });
    turn(&next, &thread_id, "work").await;
    assert_eq!(daemon.asked.borrow()[0].1, "p1", "asked for the profile the head names");
    assert_eq!(starts(&next, &thread_id)[0]["profile"], as_json(&v4()));
    stop(&next).await;
}

// the prepared-dir leases

fn leases(host: &TestHost) -> Vec<String> {
    let mut leases = host.orchestrator.profile_leases();
    leases.sort();
    leases
}

/// "name every live profile session's prepared dir, and drop it once the session stops"
#[rt::test]
async fn leases_name_every_live_profile_sessions_dir() {
    let host = test_host();
    host.orchestrator.consume(host.adapter.clone()).detach();
    for (id, profile) in [("a", Some(v3())), ("b", Some(v4())), ("g", None)] {
        host.create_thread(TestThreadInput { thread_id: Some(id.to_owned()), profile, ..Default::default() }).await.unwrap();
    }
    assert!(leases(&host).is_empty(), "nothing runs yet");
    for id in ["a", "b", "g"] {
        turn(&host, id, "work").await;
    }
    assert_eq!(leases(&host), [v3().prepared_dir, v4().prepared_dir]);
    complete_turn(&host, "a").await;
    send(&host, "a", "session/stop", json!({})).await;
    settle(&host).await;
    assert_eq!(leases(&host), [v4().prepared_dir]);
    stop(&host).await;
}

async fn set_identity(host: &TestHost, thread_id: &str, command_id: &str, profile: Option<HostThreadProfile>) -> Value {
    let id = profile.as_ref().map(|profile| profile.profile_id.clone());
    let request = json!({
        "commandId": command_id, "accountId": "acc1", "home": "account", "profile": profile.map(|profile| as_json(&profile)), "profileId": id,
    });
    rt::json::to_value(&host.orchestrator.set_identity(thread_id, rt::json::from_value(request).unwrap()).await.unwrap())
}

/// "keep the dir a live session STARTED on after a switch rewrote launch.json, until it restarts"
#[rt::test]
async fn leases_keep_the_dir_a_live_session_started_on() {
    let host = test_host();
    host.orchestrator.consume(host.adapter.clone()).detach();
    let input = TestThreadInput { thread_id: Some("a".to_owned()), profile: Some(v3()), ..Default::default() };
    let a = host.create_thread(input).await.unwrap();
    turn(&host, &a, "work").await;
    complete_turn(&host, &a).await;
    assert_eq!(leases(&host), [v3().prepared_dir]);

    // A profile switch to v4: launch.json moves now, the provider process on v3 keeps running.
    set_identity(&host, &a, &cmd(), Some(v4())).await;
    assert_eq!(starts(&host, &a).len(), 1, "no restart yet");
    assert_eq!(leases(&host), [v3().prepared_dir, v4().prepared_dir], "the running v3 and the pending v4");

    // A switch to Global: the running session still uses v3.
    set_identity(&host, &a, &cmd(), None).await;
    assert_eq!(leases(&host), [v3().prepared_dir]);

    // The next message restarts it Global: nothing is leased any more.
    turn(&host, &a, "again").await;
    assert_eq!(starts(&host, &a).len(), 2);
    assert!(leases(&host).is_empty());
    stop(&host).await;
}

// the identity switch's answer

/// "names the profile the thread has after the command — for a replayed receipt too"
#[rt::test]
async fn the_switchs_answer_names_the_profile_the_thread_has() {
    let host = test_host();
    let thread_id = profile_thread(&host, v3()).await;
    let first = set_identity(&host, &thread_id, "switch-1", Some(v4())).await;
    let again = set_identity(&host, &thread_id, "switch-1", Some(v4())).await;
    assert_eq!(first, json!({ "seq": again["seq"], "profileId": "p1" }));
    let global = set_identity(&host, &thread_id, "switch-2", None).await;
    assert_eq!(global.get("profileId"), Some(&Value::Null));
    // The first command's receipt, replayed with another profile (a daemon that forgot it): the answer says what the thread names, so the daemon
    // never records a profile the host did not apply.
    let other = HostThreadProfile { profile_id: "p9".to_owned(), ..v4() };
    let replay = set_identity(&host, &thread_id, "switch-1", Some(other)).await;
    assert_eq!(replay.get("profileId"), Some(&Value::Null));
    stop(&host).await;
}

// parse_launch_profile_response

/// "reads the daemon's answer field-wise and refuses one that does not read"
#[test]
fn reads_the_daemons_answer_field_wise() {
    let parsed = |value: Value| parse_launch_profile_response(&value).map(|response| rt::json::to_value(&response));
    let v3 = as_json(&v3());
    assert_eq!(
        parsed(json!({
            "profile": v3, "launchEnv": { "A": "1", "B": 2 }, "unsetEnv": ["X", 3], "homePath": "/h", "serverPool": { "key": "k" }, "extra": true,
        })),
        Some(json!({ "profile": v3, "launchEnv": { "A": "1" }, "unsetEnv": ["X"], "homePath": "/h", "serverPool": { "key": "k" } }))
    );
    let fallback = json!({ "profile": null, "fallback": { "previousProfileId": "p1", "notice": "gone" } });
    assert_eq!(parsed(fallback.clone()), Some(fallback));
    let mut relative = v3.clone();
    relative["preparedDir"] = json!("relative");
    assert_eq!(parsed(json!({ "profile": relative })), None);
    assert_eq!(parsed(json!({})), None);
    assert_eq!(parsed(json!("nope")), None);
}

// create_daemon_launch_profile_client

/// "asks the daemon's socket with the host's bearer and reads each kind of answer"
#[rt::test]
async fn asks_the_daemons_socket_and_reads_each_kind_of_answer() {
    let dir = temp_dir("orq-refresh-sock-");
    let socket_path = dir.join("daemon.sock");
    let seen: Rc<RefCell<Vec<Value>>> = Rc::default();
    let answer = Rc::new(RefCell::new(json!({ "profile": as_json(&v3()) })));
    let status = Rc::new(Cell::new(200));
    let server = create_server({
        let (seen, answer, status) = (seen.clone(), answer.clone(), status.clone());
        move |request, response| {
            let chunks: Rc<RefCell<Vec<u8>>> = Rc::default();
            let into = chunks.clone();
            request.on_data(move |chunk| into.borrow_mut().extend_from_slice(chunk));
            let (seen, answer, status) = (seen.clone(), answer.clone(), status.clone());
            let (url, auth, response) = (request.url(), request.header("authorization"), response.clone());
            request.on_end(move || {
                let body = rt::json::parse(&String::from_utf8(chunks.take()).unwrap()).unwrap();
                seen.borrow_mut().push(json!({ "url": url, "auth": auth, "body": body }));
                let reply = rt::json::stringify(&*answer.borrow());
                response.write_head(status.get(), [("content-type", "application/json")]).unwrap().end_with(reply);
            });
        }
    });
    server.listen(socket_path.as_str()).await.unwrap();
    let client = |path: String| {
        create_daemon_launch_profile_client(DaemonLaunchProfileClientOptions {
            socket_path: Rc::new(move || path.clone()),
            token: "tok".to_owned(),
            timeout_ms: None,
        })
    };
    let reply = |code: i64, body: Value| {
        status.set(code);
        *answer.borrow_mut() = body;
    };
    let fetch = client(socket_path);
    let v3 = as_json(&v3());
    assert_eq!(fetch("t1", "p1", None).await, launch(json!({ "profile": v3 })));
    assert_eq!(
        seen.borrow()[0],
        json!({
            "url": daemon_routes_for_host::THREAD_LAUNCH_PROFILE, "auth": agent_host_auth_value("tok"),
            "body": { "threadId": "t1", "profileId": "p1" },
        })
    );
    fetch("t1", "p1", Some(FetchLaunchProfileContext { account_id: String::new() })).await;
    let asked = seen.borrow()[1]["body"].clone();
    assert_eq!(asked, json!({ "threadId": "t1", "profileId": "p1", "accountId": "" }), "the thread's account (\"\" = System)");
    reply(409, json!({ "code": "PROFILE_NOT_READY", "message": "Preparing failed." }));
    let refused = LaunchProfileAnswer::Refused { code: "PROFILE_NOT_READY".to_owned(), message: "Preparing failed.".to_owned() };
    assert_eq!(fetch("t1", "p1", None).await, refused);
    let is_refused = |answer: LaunchProfileAnswer| matches!(answer, LaunchProfileAnswer::Refused { .. });
    let is_unavailable = |answer: LaunchProfileAnswer| matches!(answer, LaunchProfileAnswer::Unavailable { .. });
    reply(404, json!({ "code": "THREAD_NOT_FOUND", "message": "No chat." }));
    assert!(is_refused(fetch("t1", "p1", None).await));
    reply(404, json!({ "message": "Route POST:/api/agent-host/threads/launch-profile not found" }));
    assert!(is_unavailable(fetch("t1", "p1", None).await), "a daemon that predates the route");
    reply(503, json!({ "code": "UNAVAILABLE", "message": "starting" }));
    assert!(is_unavailable(fetch("t1", "p1", None).await));
    reply(200, json!({ "profile": "garbled" }));
    assert!(is_unavailable(fetch("t1", "p1", None).await));
    server.close().await.unwrap();
    let gone = client(dir.join("no-daemon.sock"));
    assert!(is_unavailable(gone("t1", "p1", None).await));
}
