//! Port of apps/daemon/src/agent-host/orchestration/identity.test.ts
//!
//! Switching a thread's managed account.
//!
//! The switch writes `launch.json` and the head, and starts NOTHING. The provider child is replaced by the ordinary ensure-session step on the next
//! `/turn`, carrying the resume cursor, which is also the only reason the conversation survives the change.
use crate::common::*;
use orq_agent_host_orchestration_3::agent_host::orchestration::session_policy::{IdentitySwitchState, IdentitySwitchSubject, identity_switch_refusal};
use orq_agent_host_support_1::agent_host::host_protocol::AppendThreadNoticeRequest;

fn start_calls(host: &TestHost) -> usize {
    calls_of(&host.adapter, ScriptedCallKind::StartSession).len()
}
fn activity_kinds(host: &TestHost) -> Vec<String> {
    activities(host, THREAD).iter().map(|row| row.activity_kind.clone()).collect()
}
fn on_acc1(launch_env: Option<IndexMap<String, String>>) -> TestThreadInput {
    TestThreadInput { account_id: Some("acc1".into()), home: Some(AccountHomeKind::Account), home_path: Some("/homes/acc1".into()), launch_env, ..Default::default() }
}
fn switch_to_acc2() -> Value {
    let mut request = to_acc2();
    request["launchEnv"] = json!({ "CLAUDE_CONFIG_DIR": "/homes/acc2" });
    request
}
fn home_path(host: &TestHost) -> Option<String> {
    host.launch_configs.entries.borrow()[THREAD].home_path.clone()
}
/// A thread that ran and finished one turn, so it has a cursor and is idle.
async fn idle_thread_with_a_cursor() -> TestHost {
    let host = create_test_host(TestHostOptions::default());
    host.orchestrator.consume(host.adapter.clone()).detach();
    host.create_thread(on_acc1(Some([("CLAUDE_CONFIG_DIR".to_owned(), "/homes/acc1".to_owned())].into()))).await.unwrap();
    say(&host, THREAD, "work").await;
    complete_turn(&host, THREAD).await;
    host
}

/// "records the new identity, rewrites launch.json and starts NOTHING"
#[rt::test]
async fn records_the_new_identity_rewrites_launch_json_and_starts_nothing() {
    let host = idle_thread_with_a_cursor().await;
    let before = start_calls(&host);
    let receipt = set_identity(&host, THREAD, switch_to_acc2()).await.unwrap();
    host.settle().await.unwrap();

    assert!(receipt.seq > 0, "the switch answers a receipt sequence");
    assert_eq!(start_calls(&host), before, "no provider child was started by the switch");
    assert_eq!(home_path(&host).as_deref(), Some("/homes/acc2"), "launch.json carries the new home");
    let launch = host.orchestrator.launch_config(THREAD).unwrap();
    assert_eq!(launch.launch_env.as_ref().unwrap()["CLAUDE_CONFIG_DIR"], "/homes/acc2", "the in-memory launch config main reads was refreshed too");
    let head = host.store.head(THREAD);
    assert_eq!((head.account_id.as_str(), head.home), ("acc2", AccountHomeKind::Account));
    assert!(activity_kinds(&host).iter().any(|kind| kind == "session.identity-changed"), "the timeline records where the identity changed");
    host.stop().await.unwrap();
}

/// "the NEXT turn restarts the provider under the new home, carrying the cursor"
#[rt::test]
async fn the_next_turn_restarts_the_provider_under_the_new_home_carrying_the_cursor() {
    let host = idle_thread_with_a_cursor().await;
    let cursor = host.store.bindings.borrow()[THREAD].resume_cursor.clone();
    let cursor_before = to_value(&cursor);
    assert!(cursor_before.is_object(), "the first turn learned a cursor");

    set_identity(&host, THREAD, switch_to_acc2()).await.unwrap();
    host.settle().await.unwrap();
    let stops_before = calls_of(&host.adapter, ScriptedCallKind::StopSession).len();
    say(&host, THREAD, "again").await;

    assert_eq!(calls_of(&host.adapter, ScriptedCallKind::StopSession).len(), stops_before + 1, "the old session was stopped before the restart");
    let start = host.adapter.last_start().unwrap();
    assert_eq!(start.home.path, "/homes/acc2");
    assert_eq!(start.home.account_id.as_deref(), Some("acc2"), "resolve_home was asked for the NEW account");
    assert_eq!(to_value(&start.resume_cursor), cursor_before, "the conversation is kept: the restart carries the resume cursor");
    assert_eq!(binding_instance(&host).as_str(), Some("account:acc2"), "the binding names the identity the live session actually runs under");
    host.stop().await.unwrap();
}
fn binding_instance(host: &TestHost) -> Value {
    to_value(&host.store.bindings.borrow()[THREAD])["providerInstanceId"].clone()
}

/// "a thread with no live session simply starts under the new identity"
#[rt::test]
async fn a_thread_with_no_live_session_simply_starts_under_the_new_identity() {
    let host = create_test_host(TestHostOptions::default());
    host.orchestrator.consume(host.adapter.clone()).detach();
    host.create_thread(on_acc1(None)).await.unwrap();
    set_identity(&host, THREAD, switch_to_acc2()).await.unwrap();
    host.settle().await.unwrap();
    assert_eq!(start_calls(&host), 0, "a switch is not a reason to boot a provider child");

    say(&host, THREAD, "hello").await;
    assert_eq!(start_calls(&host), 1);
    assert_eq!(host.adapter.last_start().unwrap().home.path, "/homes/acc2");
    assert_eq!(binding_instance(&host).as_str(), Some("account:acc2"));
    host.stop().await.unwrap();
}

/// "an unchanged identity is a no-op receipt: no event, no activity"
#[rt::test]
async fn an_unchanged_identity_is_a_no_op_receipt() {
    let host = idle_thread_with_a_cursor().await;
    let events_before = host.store.log(THREAD).len();
    let receipt = set_identity(&host, THREAD, json!({ "accountId": "acc1", "home": "account", "homePath": "/homes/acc1" })).await.unwrap();
    host.settle().await.unwrap();
    assert_eq!(host.store.log(THREAD).len(), events_before);
    assert_eq!(receipt.seq, events_before as i64, "it answers the sequence the thread is already at");
    assert!(!activity_kinds(&host).iter().any(|kind| kind == "session.identity-changed"));
    host.stop().await.unwrap();
}

/// "replays the same receipt for a retried commandId rather than switching twice"
#[rt::test]
async fn replays_the_same_receipt_for_a_retried_command_id() {
    let host = idle_thread_with_a_cursor().await;
    let mut request = switch_to_acc2();
    request["commandId"] = json!("switch-once");
    let first = set_identity(&host, THREAD, request).await.unwrap();
    host.settle().await.unwrap();
    let retry = json!({ "commandId": "switch-once", "accountId": "acc3", "home": "account", "homePath": "/homes/acc3" });
    let second = set_identity(&host, THREAD, retry).await.unwrap();
    assert_eq!(second.seq, first.seq);
    assert_eq!(host.store.head(THREAD).account_id, "acc2", "the retry changed nothing");
    assert_eq!(home_path(&host).as_deref(), Some("/homes/acc2"));
    host.stop().await.unwrap();
}

/// "a switch the log refuses leaves no launch.json on a thread that had none"
#[rt::test]
async fn a_switch_the_log_refuses_leaves_no_launch_json_on_a_thread_that_had_none() {
    let first = idle_thread_with_a_cursor().await;
    first.stop().await.unwrap();
    first.launch_configs.entries.borrow_mut().shift_remove(THREAD);
    let options =
        TestHostOptions { store: Some(first.store.clone()), launch_configs: Some(first.launch_configs.clone()), ..Default::default() };
    let host = create_test_host(options);
    snapshot(&host, THREAD).await;
    host.store.overrides.append.set(Rc::new(|_| Promise::resolved(Err(Error::new("disk is full")))));
    let error = set_identity(&host, THREAD, switch_to_acc2()).await.unwrap_err();
    assert!(error.to_string().contains("disk is full"), "{error}");
    host.store.overrides.append.clear();

    assert!(!host.launch_configs.entries.borrow().contains_key(THREAD), "the next host would launch under it");
    assert!(host.orchestrator.launch_config(THREAD).is_none());
    assert_eq!(host.store.head(THREAD).account_id, "acc1");
    host.stop().await.unwrap();
}

/// "refuses while a turn is running, and the thread keeps its account"
#[rt::test]
async fn refuses_while_a_turn_is_running() {
    let host = create_test_host(TestHostOptions::default());
    host.orchestrator.consume(host.adapter.clone()).detach();
    host.create_thread(on_acc1(None)).await.unwrap();
    say(&host, THREAD, "work").await;
    assert_eq!(refused(set_identity(&host, THREAD, switch_to_acc2()).await), "COMMAND_REJECTED");
    assert_eq!(host.store.head(THREAD).account_id, "acc1");
    assert_eq!(home_path(&host).as_deref(), Some("/homes/acc1"));
    host.stop().await.unwrap();
}

/// "refuses while a request is parked"
#[rt::test]
async fn refuses_while_a_request_is_parked() {
    let host = idle_thread_with_a_cursor().await;
    open_approval(&host, "a1", THREAD).await;
    host.settle().await.unwrap();
    assert_eq!(refused(set_identity(&host, THREAD, switch_to_acc2()).await), "COMMAND_REJECTED");
    host.stop().await.unwrap();
}

/// "a thread whose session is in ERROR may still switch — that is the escape hatch"
///
/// A stale login is exactly when the user wants another account, and the switch starts nothing, so carve-out
/// covers it the way `/session/stop` and `/revert` are covered.
#[rt::test]
async fn a_thread_whose_session_is_in_error_may_still_switch() {
    let host = idle_thread_with_a_cursor().await;
    session_set(&host, THREAD, json!({ "status": "error", "activeTurnId": null, "lastError": "session expired" })).await;
    host.settle().await.unwrap();
    set_identity(&host, THREAD, switch_to_acc2()).await.unwrap();
    host.settle().await.unwrap();
    assert_eq!(host.store.head(THREAD).account_id, "acc2");
    host.stop().await.unwrap();
}

/// "refuses an OpenCode thread outright — its server owns the identity"
#[rt::test]
async fn refuses_an_opencode_thread_outright() {
    let opencode = goal_adapter(AgentAdapterId::Opencode, None, Default::default());
    let host = create_test_host(TestHostOptions { adapters: adapters(&[&opencode]), ..Default::default() });
    host.create_thread(TestThreadInput { home: Some(AccountHomeKind::System), account_id: Some(String::new()), ..on("opencode") }).await.unwrap();
    assert_eq!(refused(set_identity(&host, THREAD, json!({ "accountId": "acc2", "home": "account" })).await), "INVALID_COMMAND");
    host.stop().await.unwrap();
}

/// "refuses a home kind it does not know — an older build's `cliproxy` included"
#[rt::test]
async fn refuses_a_home_kind_it_does_not_know() {
    let host = idle_thread_with_a_cursor().await;
    assert_eq!(refused(set_identity(&host, THREAD, json!({ "accountId": "acc2", "home": "cliproxy" })).await), "INVALID_COMMAND");
    host.stop().await.unwrap();
}

/// "the daemon's timeline notice ": "appends one runtime.warning row, once per commandId"
#[rt::test]
async fn appends_one_runtime_warning_row_once_per_command_id() {
    let host = idle_thread_with_a_cursor().await;
    let notice = AppendThreadNoticeRequest {
        command_id: cmd(),
        summary: "Account switch failed after stopping the work".into(),
        detail: Some("The host refused it.".into()),
    };
    let first = host.orchestrator.append_notice(THREAD, notice.clone()).await.unwrap();
    let again = host.orchestrator.append_notice(THREAD, notice.clone()).await.unwrap();
    assert_eq!(again.seq, first.seq);
    let rows: Vec<_> = activities(&host, THREAD).into_iter().filter(|row| row.activity_kind == "runtime.warning").collect();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].summary, notice.summary);
    assert_eq!(rows[0].payload["detail"], json!(notice.detail));
    host.stop().await.unwrap();
}

// The identity gate (mirrored by the composer chip)

fn idle() -> IdentitySwitchState {
    IdentitySwitchState {
        status: ThreadSessionStatus::Idle,
        active_turn_id: None,
        has_unsettled_turn: false,
        pending_request_count: 0,
        queued_turn_count: 0,
        compacting: false,
        background_live: false,
        goal_continuing: false,
        goal_held_for_update: false,
        busy_switch: false,
        goal_running: false,
    }
}
fn accounts(state: &IdentitySwitchState) -> Option<String> {
    identity_switch_refusal(state, IdentitySwitchSubject::Accounts)
}

/// "refuses unsettled, starting, queued, compacting and background work"
#[test]
fn refuses_unsettled_starting_queued_compacting_and_background_work() {
    for state in [
        IdentitySwitchState { has_unsettled_turn: true, ..idle() },
        IdentitySwitchState { status: ThreadSessionStatus::Starting, ..idle() },
        IdentitySwitchState { queued_turn_count: 1, ..idle() },
        IdentitySwitchState { compacting: true, ..idle() },
        IdentitySwitchState { background_live: true, ..idle() },
    ] {
        assert!(accounts(&state).is_some(), "refused: {state:?}");
    }
}

/// "a busy switch's own step skips only the goal refusals"
#[test]
fn a_busy_switchs_own_step_skips_only_the_goal_refusals() {
    let busy = || IdentitySwitchState { busy_switch: true, ..idle() };
    assert_eq!(accounts(&IdentitySwitchState { goal_continuing: true, ..busy() }), None);
    assert_eq!(accounts(&IdentitySwitchState { goal_held_for_update: true, goal_continuing: true, ..busy() }), None);
    // Held: skipped even while the pause's own update trails (the goal still reads active).
    assert_eq!(accounts(&IdentitySwitchState { goal_held_for_update: true, goal_continuing: true, goal_running: true, ..busy() }), None);
    for state in [
        // A goal still going on (active, or just set going again) was not paused by a stop.
        IdentitySwitchState { goal_continuing: true, goal_running: true, ..busy() },
        IdentitySwitchState { goal_held_for_update: true, compacting: true, ..busy() },
        IdentitySwitchState { goal_continuing: true, active_turn_id: Some("turn-1".into()), ..busy() },
        IdentitySwitchState { has_unsettled_turn: true, ..busy() },
        IdentitySwitchState { pending_request_count: 1, ..busy() },
        IdentitySwitchState { queued_turn_count: 1, ..busy() },
        IdentitySwitchState { background_live: true, ..busy() },
    ] {
        assert!(accounts(&state).is_some(), "refused: {state:?}");
    }
}

/// "a profile switch's refusal speaks of profiles throughout"
#[test]
fn a_profile_switchs_refusal_speaks_of_profiles_throughout() {
    for state in [
        IdentitySwitchState { goal_held_for_update: true, ..idle() },
        IdentitySwitchState { goal_continuing: true, ..idle() },
        IdentitySwitchState { compacting: true, ..idle() },
        IdentitySwitchState { queued_turn_count: 1, ..idle() },
    ] {
        let words = identity_switch_refusal(&state, IdentitySwitchSubject::Profiles).unwrap();
        assert!(words.contains("profiles") && !words.contains("accounts"), "{words}");
    }
}
