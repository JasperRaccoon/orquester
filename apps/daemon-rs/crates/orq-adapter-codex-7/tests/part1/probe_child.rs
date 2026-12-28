//! Port of apps/daemon/src/agent-host/adapters/codex/probe-child.test.ts
//!
//! A probe whose child dies before it answers fails at once.
//!
//! A probe (`run_probe`, `mod.rs`) handshakes a short-lived `codex app-server`. One that exited before answering used to leave the probe waiting on
//! `initialize` until the 30 s handshake deadline, and every session start forks a probe for its cwd.
use crate::support::{Cleanups, account_home, resolve_bin, start_input, system_home};
use orq_adapter_codex_7::agent_host::adapters::codex::testing::{MockConfig, create_fake_context};
use orq_agent_host_boxes_1::agent_host::adapter::RefreshSnapshotInput;
use orq_agent_host_support_2::agent_host::support::deadline::{DeadlineOptions, with_deadline};
use rt::json;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// a probe whose child exits before answering fails at once, not at the handshake deadline
#[rt::test]
async fn a_probe_whose_child_exits_before_answering_fails_at_once() {
    let mut cleanups = Cleanups::default();
    let server = cleanups.server(MockConfig { hang_on_initialize: Some(true), exit_after_ms: Some(0), exit_code: Some(1), ..Default::default() });
    let adapter = cleanups.adapter(&create_fake_context(|context| context.resolve_bin = resolve_bin(&server.bin))).await;

    // A third of the handshake window: the probe must end with its child.
    let probe = adapter.refresh_snapshot(RefreshSnapshotInput::default());
    let snapshot = with_deadline(probe, DeadlineOptions::new("the probe of a dead child", 10_000)).await.unwrap();
    let snapshot = json::to_value(&snapshot);
    assert_eq!(snapshot["status"], "error");
    assert!(snapshot["message"].as_str().unwrap().contains("exited"), "{}", snapshot["message"]);
    cleanups.run().await;
}

/// a probe for an account runs under that account's home
#[rt::test]
async fn a_probe_for_an_account_runs_under_that_accounts_home() {
    let mut cleanups = Cleanups::default();
    let server = cleanups.server(MockConfig::default());
    let homes: Rc<RefCell<Vec<String>>> = Rc::default();
    let fake = create_fake_context(|context| {
        context.resolve_bin = resolve_bin(&server.bin);
        let (homes, base) = (homes.clone(), context.build_env.clone());
        context.build_env = Rc::new(move |input| {
            homes.borrow_mut().push(input.home.path.clone());
            base(input)
        });
    });
    let adapter = cleanups.adapter(&fake).await;

    let home = Some(account_home("acct", "/accounts/acct/home"));
    adapter.refresh_snapshot(RefreshSnapshotInput { home, ..Default::default() }).await.unwrap();
    assert_eq!(*homes.borrow(), ["/accounts/acct/home"]);
    cleanups.run().await;
}

/// a codex installed after the host started is found by the next probe
#[rt::test]
async fn a_codex_installed_after_the_host_started_is_found() {
    let mut cleanups = Cleanups::default();
    let server = cleanups.server(MockConfig::default());
    let installed = Rc::new(Cell::new(false));
    let fake = create_fake_context(|context| {
        let (installed, bin) = (installed.clone(), server.bin.clone());
        context.resolve_bin = Rc::new(move |_| {
            let bin = installed.get().then(|| bin.clone());
            Box::pin(async move { Ok(bin) })
        });
    });
    let adapter = cleanups.adapter(&fake).await;

    assert!(!adapter.refresh_snapshot(RefreshSnapshotInput::default()).await.unwrap().installed);

    installed.set(true);
    let snapshot = adapter.refresh_snapshot(RefreshSnapshotInput::default()).await.unwrap();
    assert!(snapshot.installed);
    assert!(!snapshot.models.is_empty(), "the probe reads the installed CLI's catalogue");
    cleanups.run().await;
}

/// a failed probe is not an outdated codex: a start names the failure, and the next one probes again
#[rt::test]
async fn a_failed_probe_is_not_an_outdated_codex() {
    let mut cleanups = Cleanups::default();
    let dying = cleanups.server(MockConfig { hang_on_initialize: Some(true), exit_after_ms: Some(0), exit_code: Some(1), ..Default::default() });
    let outdated = cleanups.server(MockConfig { version: Some("0.100.0".into()), ..Default::default() });
    let server = cleanups.server(MockConfig::default());
    let bin = Rc::new(RefCell::new(dying.bin.clone()));
    let fake = create_fake_context(|context| {
        let bin = bin.clone();
        context.resolve_bin = Rc::new(move |_| {
            let bin = bin.borrow().clone();
            Box::pin(async move { Ok(Some(bin)) })
        });
    });
    let adapter = cleanups.adapter(&fake).await;
    let start = || adapter.start_session(start_input("t1", system_home(&server.dir)));

    let refusal = start().await.unwrap_err().message().to_string();
    assert!(refusal.contains("could not be checked on this host: ") && refusal.contains("exited"), "{refusal}");

    // An outdated CLI that was replaced since: its old version says nothing about the one that failed.
    bin.replace(outdated.bin.clone());
    let refusal = start().await.unwrap_err().message().to_string();
    assert!(refusal.contains("codex 0.100.0 is below the required"), "{refusal}");
    bin.replace(dying.bin.clone());
    adapter.refresh_snapshot(RefreshSnapshotInput::default()).await.unwrap();
    let refusal = start().await.unwrap_err().message().to_string();
    assert!(refusal.contains("could not be checked on this host: ") && refusal.contains("exited"), "{refusal}");

    bin.replace(server.bin.clone());
    start().await.unwrap();
    assert!(adapter.has_session("t1"));

    // The version the good probe read outlives a later failure.
    bin.replace(dying.bin.clone());
    let failed = json::to_value(&adapter.refresh_snapshot(RefreshSnapshotInput::default()).await.unwrap());
    assert_eq!((&failed["status"], &failed["version"]), (&"error".into(), &"0.154.0".into()));
    cleanups.run().await;
}
