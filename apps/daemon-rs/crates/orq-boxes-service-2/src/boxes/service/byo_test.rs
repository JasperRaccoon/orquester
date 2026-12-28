//! Port of apps/daemon/src/boxes/service/byo.test.ts
use super::*;
use crate::boxes::service::testing::{FakeHub, TestService, TestServiceOptions, isolated_box_connection, test_box_service, test_clock};
use crate::boxes::service::{BoxService, CreateTemporaryBoxRequest};
use orq_api_5::api_pkg::{BoxDestroyedReason, BoxKind};
use orq_boxes_1::boxes::contracts::{BoxExecOptions, BoxRegistry};
use orq_boxes_client_1::boxes::testing::{BoxSysInfoOverrides, LocalBoxConnection, LocalBoxConnectionOptions, local_box_connection};
use orq_boxes_providers_2::boxes::providers::byo::byo_adapter;
use orq_boxes_service_1::boxes::service::projects::CreateBoxProjectInput;
use orq_config_3::config_pkg::boxes_store_path;
use rt::fs::MkdirOptions;
use rt::testing::{TempDir, temp_dir};
use serde_json::json;
use std::cell::Cell;

const START: &str = "2026-10-27T10:00:00.000Z";

fn start_ms() -> i64 {
    rt::date::parse_ms(START).unwrap()
}

/// A service with only the `byo` provider and a clock the test moves.
struct Setup {
    test: TestService,
    base: TempDir,
    now: Rc<Cell<i64>>,
}
impl Setup {
    async fn new() -> Self {
        let base = temp_dir("orq-byo-");
        let now = Rc::new(Cell::new(start_ms()));
        let clock = now.clone();
        let test = test_box_service(TestServiceOptions {
            adapters: vec![byo_adapter()],
            overrides: Some(Box::new(move |deps| deps.clock = Some(test_clock(Some(Rc::new(move || clock.get())))))),
            ..TestServiceOptions::new(base.path())
        });
        test.service.start().await;
        Self { test, base, now }
    }
    fn service(&self) -> &Rc<BoxService> {
        &self.test.service
    }
    fn hub(&self) -> &FakeHub {
        &self.test.hub
    }
    fn advance(&self, ms: i64) {
        self.now.set(self.now.get() + ms);
    }
    async fn add(&self, kind: &str, name: &str) -> ByoPairingResponse {
        self.service().byo.add(&json!({ "kind": kind, "name": name })).await.unwrap()
    }
    fn record(&self, id: &str) -> Rc<StoredBox> {
        self.service().registry.get(id).unwrap()
    }
    /// Resolves once the machine's record is `state` (checked on every change).
    async fn until(&self, id: &str, state: &'static str) {
        let done = rt::Deferred::new();
        let (registry, wanted, reached) = (self.service().registry.clone(), id.to_owned(), done.clone());
        let check = move || {
            if registry.get(&wanted).is_some_and(|record| record.state == state) {
                reached.resolve(());
            }
        };
        check();
        let changes = self.service().registry.on_change(Rc::new(move |_| check()));
        done.promise().await;
        changes.off();
    }
    /// A Linux machine, paired, connected over `connection`.
    async fn paired(&self, connection: impl FnOnce(&str) -> Rc<LocalBoxConnection>) -> String {
        let id = self.add("linux", "Box").await.r#box.id;
        self.hub().connect(&id, connection(&id));
        self.until(&id, "ready").await;
        id
    }
    async fn stored(&self, id: &str) -> Value {
        let text = rt::fs::read_file_to_string(&boxes_store_path(&self.base)).await.unwrap();
        rt::json::parse(&text).unwrap()["boxes"][id].clone()
    }
    async fn stop(&self) {
        self.service().stop().await;
    }
}

fn local(id: &str) -> Rc<LocalBoxConnection> {
    local_box_connection(LocalBoxConnectionOptions { box_id: Some(id.into()), ..Default::default() })
}

fn code_of(command: &str) -> String {
    re!(r"/api/boxes/pair/([A-Za-z0-9_-]+) \| sh$").exec(command).unwrap().str(1).to_owned()
}

#[track_caller]
fn script_of(outcome: PairingScriptOutcome) -> (String, String) {
    match outcome {
        PairingScriptOutcome::Script { script, content_type } => (script, content_type),
        PairingScriptOutcome::Refused(refusal) => panic!("refused: {refusal:?}"),
    }
}

#[track_caller]
fn refusal_of(outcome: PairingScriptOutcome) -> PairingRefusal {
    match outcome {
        PairingScriptOutcome::Refused(refusal) => refusal,
        PairingScriptOutcome::Script { .. } => panic!("not refused"),
    }
}

#[track_caller]
fn assert_refused<T>(result: Result<T>, status: i64, code: BoxErrorCode) {
    let error = result.err().expect("a refusal");
    let refusal = error.downcast_ref::<BoxError>().expect("a BoxError");
    assert_eq!((refusal.status, refusal.code), (status, code.into()));
}

fn chat(thread_id: &str, lifetime_minutes: i64, purpose_note: &str) -> CreateTemporaryBoxRequest {
    CreateTemporaryBoxRequest {
        thread_id: Some(thread_id.into()),
        kind: BoxKind::Linux,
        provider: Some(BoxProviderId::Byo),
        size: None,
        region: None,
        image: None,
        lifetime_minutes,
        purpose_note: purpose_note.into(),
    }
}

/// Add your machine: a pairing record and a one-time command; only the code's hash is stored
#[rt::test]
async fn add_your_machine() {
    let setup = Setup::new().await;
    let pairing = setup.add("macos", "  Mac   mini ").await;
    assert!(re!(r"^curl -fsSL https://orq\.example\.test/api/boxes/pair/[A-Za-z0-9_-]{24} \| sh$").test(&pairing.command), "{}", pairing.command);
    let shown = rt::json::to_value(&pairing.r#box);
    assert_eq!(shown["state"], "pairing");
    assert_eq!(shown["purpose"], "machine");
    assert_eq!(shown["provider"], "byo");
    assert_eq!(shown["hourlyUsd"].as_f64(), Some(0.0));
    assert_eq!(shown["deadlineAt"], Value::Null);
    assert_eq!(shown["setup"], json!([]));
    assert_eq!(shown["deviceHost"], false);
    assert_eq!(shown["byo"], json!({ "name": "Mac mini", "pairingExpiresAt": pairing.expires_at }));
    assert_eq!(rt::date::parse_ms(&pairing.expires_at).unwrap() - start_ms(), 30 * 60_000);

    let code = code_of(&pairing.command);
    let on_disk = rt::fs::read_file_to_string(&boxes_store_path(&setup.base)).await.unwrap();
    assert!(!on_disk.contains(&code), "the code itself is never stored");
    let stored = setup.stored(&pairing.r#box.id).await;
    assert!(re!("^[0-9a-f]{64}$").test(stored["pairingCodeHash"].as_str().unwrap()));
    // An idle machine is not a running box.
    assert_eq!(setup.service().boxes_response().totals.active_count, 0);

    assert_refused(setup.service().byo.add(&json!({ "kind": "freebsd", "name": "x" })).await, 400, BoxErrorCode::BoxInvalidRequest);
    assert_refused(setup.service().byo.add(&json!({ "kind": "linux", "name": " " })).await, 400, BoxErrorCode::BoxInvalidRequest);
    setup.stop().await;
}

/// the pairing code is spent by the first fetch and its script carries the box's bootstrap token
#[rt::test]
async fn the_pairing_code_is_spent_by_the_first_fetch() {
    let setup = Setup::new().await;
    let id = setup.add("linux", "Build server").await.r#box.id;
    let code = "AAAAAAAAAAAAAAAAAAAAAAAA";
    let known = |record: &mut StoredBox| {
        // SHA-256 of the literal code above, independent of the production hash helper.
        record.pairing_code_hash = Some("1bda9f0aed80857d43c9329457f28b1ca29f736a0c539901e1ba16a909eb07b4".into());
        Ok(())
    };
    setup.service().records.update(&id, Box::new(known)).await.unwrap();

    let (script, _) = script_of(setup.service().byo.pairing_script(code, "203.0.113.5").await);
    let token = setup.hub().tokens.borrow()[&id].clone();
    assert!(script.contains(&token), "the delivered script carries its newly minted bootstrap token");
    assert!(script.contains(&format!("ORQ_BOX_ID='{id}'")));
    assert_eq!(setup.record(&id).pairing_code_hash, None);
    let shown = rt::json::to_value(&setup.service().registry.summary(&id).unwrap());
    assert_eq!(shown["byo"]["pairingExpiresAt"], Value::Null);

    let again = refusal_of(setup.service().byo.pairing_script(code, "203.0.113.5").await);
    assert_eq!(again.status, 404, "single use");
    setup.stop().await;
}

/// a Windows machine pairs with a PowerShell one-liner whose code fetches a PowerShell script carrying its token
#[rt::test]
async fn a_windows_machine_pairs_with_powershell() {
    let setup = Setup::new().await;
    let pairing = setup.add("windows", "Mini PC").await;
    let id = &pairing.r#box.id;
    let one_liner = re!(
        r#"^powershell -NoProfile -ExecutionPolicy Bypass -Command "\[Net\.ServicePointManager\]::SecurityProtocol = 'Tls12'; irm 'https:\/\/orq\.example\.test\/api\/boxes\/pair\/([A-Za-z0-9_-]{24})' \| iex"$"#
    );
    let matched = one_liner.exec(&pairing.command).unwrap_or_else(|| panic!("{}", pairing.command));
    let (script, content_type) = script_of(setup.service().byo.pairing_script(matched.str(1), "203.0.113.5").await);
    assert_eq!(content_type, "text/plain; charset=utf-8", "irm hands a text answer to iex as a string");
    assert!(script.starts_with("& {\n"), "one PowerShell statement");
    assert!(script.contains(&format!("'{}'", setup.hub().tokens.borrow()[id])));
    assert!(script.contains(&format!("$BoxId = '{id}'")));
    assert!(script.contains("$Unattended = $false"), "the copy-paste variant prints no probe lines");

    let request = ByoSshPairingRequest {
        kind: ByoMachineKind::Windows,
        name: "Mini PC".into(),
        daemon_url: "https://orq-host.tail1234.ts.net:10000".into(),
        connect_route: BoxConnectionMode::Tailscale,
    };
    let ssh = setup.service().byo.add_for_ssh(request).await.unwrap();
    assert!(ssh.script.contains("$Unattended = $true"));
    assert!(ssh.script.contains(&setup.hub().tokens.borrow()[&ssh.box_id]));
    setup.stop().await;
}

/// pairing over SSH: a pairing record with no code, and an unattended script carrying a fresh bootstrap token for the given URL
#[rt::test]
async fn pairing_over_ssh() {
    let setup = Setup::new().await;
    let request = ByoSshPairingRequest {
        kind: ByoMachineKind::Linux,
        name: "jasper".into(),
        daemon_url: "https://orq-host.tail1234.ts.net:10000".into(),
        connect_route: BoxConnectionMode::Tailscale,
    };
    let ByoSshPairing { box_id, script } = setup.service().byo.add_for_ssh(request).await.unwrap();
    let record = setup.record(&box_id);
    assert_eq!(record.state, "pairing");
    assert_eq!(record.machine_name.as_deref(), Some("jasper"));
    assert_eq!(record.connect_route.as_deref(), Some("tailscale"));
    assert_eq!(record.pairing_code_hash, None, "nothing can be fetched with a code");
    assert!(script.contains(&setup.hub().tokens.borrow()[&box_id]));
    assert!(script.contains("ORQ_DAEMON_URL='https://orq-host.tail1234.ts.net:10000'"));
    assert!(script.contains("orq-probe:"), "the unattended variant reports its probes");
    setup.stop().await;
}

/// an expired, unknown or malformed code answers the same 404; failures are throttled per client
#[rt::test]
async fn bad_codes_answer_the_same_404_and_are_throttled() {
    let setup = Setup::new().await;
    let byo = &setup.service().byo;
    let pairing = setup.add("linux", "Box").await;
    let id = &pairing.r#box.id;
    setup.advance(30 * 60_000 + 1);
    let expired = refusal_of(byo.pairing_script(&code_of(&pairing.command), "198.51.100.1").await);
    assert_eq!(expired.status, 404);
    assert_eq!(setup.record(id).pairing_code_hash, None, "an expired code is dropped");

    let fresh = byo.new_pairing(id).await.unwrap();
    for i in 0..PairingThrottle::MAX_FAILURES {
        let code = if i % 2 == 0 { "A".repeat(24) } else { "../../etc".into() };
        assert_eq!(refusal_of(byo.pairing_script(&code, "192.0.2.9").await).status, 404);
    }
    let throttled = refusal_of(byo.pairing_script(&code_of(&fresh.command), "192.0.2.9").await);
    assert_eq!(throttled.status, 429);
    assert!(throttled.retry_after_seconds.unwrap_or(0) > 0);
    // Another client is not affected, and the code was not spent by the refused attempt.
    script_of(byo.pairing_script(&code_of(&fresh.command), "192.0.2.10").await);
    setup.stop().await;
}

/// pairing throttle: IPv6 by /64, IPv4-mapped as IPv4; bounded and pruned in window order
#[rt::test]
async fn pairing_throttle_keys_bounds_and_pruning() {
    let now = Rc::new(Cell::new(0));
    let clock = now.clone();
    let throttle = PairingThrottle::new(Rc::new(move || clock.get()));
    for [client, same, other] in [
        ["2001:db8:1:2:aaaa::1", "2001:0db8:0001:0002:ffff:ffff:ffff:ffff", "2001:db8:1:3::1"],
        ["fe80::1%eth0", "fe80::2%eth1", "fe80:0:0:1::1"],
        ["::ffff:192.0.2.1", "192.0.2.1", "192.0.2.2"],
    ] {
        (0..PairingThrottle::MAX_FAILURES).for_each(|_| throttle.record_failure(client));
        assert!(throttle.retry_after_ms(same) > 0, "{same}");
        assert_eq!(throttle.retry_after_ms(other), 0, "{other}");
    }

    // Bounded: a flood of new clients evicts the oldest windows, never grows past the cap.
    for i in 0..5000 {
        throttle.record_failure(&format!("10.{}.{}.{}", (i >> 16) & 255, (i >> 8) & 255, i & 255));
    }
    assert_eq!(throttle.retry_after_ms("2001:db8:1:2::1"), 0, "the oldest window was evicted");
    (0..PairingThrottle::MAX_FAILURES).for_each(|_| throttle.record_failure("198.51.100.7"));
    assert!(throttle.retry_after_ms("198.51.100.7") > 0, "recent clients remain throttled after eviction");
    // An expired refusal is lifted without requiring the client to change address.
    now.set(now.get() + PairingThrottle::WINDOW_MS + 1);
    assert_eq!(throttle.retry_after_ms("198.51.100.7"), 0);
    throttle.record_failure("198.51.100.7");
    assert_eq!(throttle.retry_after_ms("198.51.100.7"), 0, "the old failures were pruned");
}

/// with the plugin off a valid code is refused (404) and stays unspent
#[rt::test]
async fn with_the_plugin_off_a_code_stays_unspent() {
    let setup = Setup::new().await;
    let code = code_of(&setup.add("linux", "Box").await.command);
    setup.test.set_enabled(false);
    assert_eq!(refusal_of(setup.service().byo.pairing_script(&code, "192.0.2.1").await).status, 404);
    setup.test.set_enabled(true);
    // The original code works once the plugin is back on.
    script_of(setup.service().byo.pairing_script(&code, "192.0.2.1").await);
    setup.stop().await;
}

/// first connect pairs the machine; it is offline while away and ready when back, never destroyed
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "this machine plays a Linux box")]
async fn first_connect_pairs_the_machine() {
    let setup = Setup::new().await;
    let with_kvm = |id: &str| {
        let sys = BoxSysInfoOverrides { kvm: Some(true), ..Default::default() };
        local_box_connection(LocalBoxConnectionOptions { box_id: Some(id.into()), sys, ..Default::default() })
    };
    let id = setup.paired(with_kvm).await;
    let ready = rt::json::to_value(&setup.service().registry.summary(&id).unwrap());
    assert_eq!(ready["purpose"], "machine");
    assert_eq!(ready["os"], "linux");
    assert_eq!(ready["kvm"], true);
    assert!(ready["readyAt"].is_string());

    setup.hub().disconnect(&id);
    setup.until(&id, "offline").await;
    setup.service().reconcile_now().await.unwrap();
    assert_eq!(setup.record(&id).state, "offline", "the reconciler leaves an away machine alone");
    assert!(setup.hub().revoked.borrow().is_empty());

    setup.hub().connect(&id, local(&id));
    setup.until(&id, "ready").await;
    // An idle machine is removed, not destroyed.
    let destroyed = setup.service().destroy_box(&id, BoxDestroyedReason::Deleted, None).await;
    assert_refused(destroyed, 409, BoxErrorCode::BoxInvalidRequest);
    setup.stop().await;
}

/// a project on the owner's own machine: setup's Node.js install leaves system packages alone
#[rt::test]
async fn a_project_on_an_own_machine_leaves_system_packages_alone() {
    let setup = Setup::new().await;
    let home = setup.base.join("home");
    rt::fs::mkdir(&home, MkdirOptions::default()).await.unwrap();
    let node_scripts: Rc<RefCell<Vec<String>>> = Rc::default();
    let scripts = node_scripts.clone();
    let id = setup
        .paired(|id| {
            let connection = isolated_box_connection(id, &home);
            let exec = connection.exec.borrow().clone();
            connection.exec.replace(Rc::new(move |options: BoxExecOptions| {
                if !options.command.contains("command -v npm") {
                    return exec(options);
                }
                scripts.borrow_mut().push(options.command.clone());
                exec(BoxExecOptions { command: "exit 0".into(), ..options })
            }));
            connection
        })
        .await;
    let workspace_dir = setup.base.join("workspaces/acme");
    rt::fs::mkdir(&workspace_dir, MkdirOptions::RECURSIVE).await.unwrap();
    let location = json!({ "kind": "box", "boxKind": "linux", "provider": "byo", "size": id, "region": "own" });
    let request = CreateBoxProjectInput {
        workspace: "acme".into(),
        workspace_dir,
        git_account_id: None,
        body: json!({ "source": "empty", "name": "own", "location": location }),
    };
    setup.service().projects.create(request).await.unwrap();
    setup.service().settled().await;
    let log = setup.service().setup_log(&id).await.unwrap();
    assert_eq!(node_scripts.borrow().len(), 1, "{log}");
    assert!(!node_scripts.borrow()[0].contains("libatomic"));
    setup.stop().await;
}

/// a chat borrows an idle machine (provider byo) and destroying it gives it back
#[rt::test]
async fn a_chat_borrows_an_idle_machine() {
    let setup = Setup::new().await;
    let service = setup.service();
    let id = setup.paired(local).await;

    let lent = service.create_temporary_box(chat("chat-1", 30, "run the tests"), None).await.unwrap();
    assert_eq!(lent.id, id, "the machine itself, not a new box");
    assert_eq!(lent.purpose, BoxPurpose::Temporary);
    assert_eq!(lent.thread_id.as_deref(), Some("chat-1"));
    assert!(lent.deadline_at.is_some());
    // A lent machine is not free.
    assert_refused(service.start_temporary_box(chat("chat-2", 30, "x")).await, 409, BoxErrorCode::BoxNotReady);
    assert_refused(service.byo.remove(&id).await, 409, BoxErrorCode::BoxInUse);

    let back = rt::json::to_value(&service.destroy_box(&id, BoxDestroyedReason::Agent, None).await.unwrap());
    assert_eq!(back["state"], "ready");
    assert_eq!(back["purpose"], "machine");
    assert_eq!(back["threadId"], Value::Null);
    assert_eq!(back["deadlineAt"], Value::Null);
    assert_eq!(setup.record(&id).destroyed_at.clone().flatten(), None);
    setup.stop().await;
}

/// a machine used for device simulators is never lent to a chat or a project
#[rt::test]
async fn a_device_host_machine_is_never_lent() {
    let setup = Setup::new().await;
    let service = setup.service();
    let id = setup.paired(local).await;
    service.byo.update(&id, &json!({ "deviceHost": true })).await.unwrap();
    assert_refused(service.create_temporary_box(chat("chat-1", 10, "x"), None).await, 409, BoxErrorCode::BoxNotReady);
    let project = StoredBoxProject { workspace: "w".into(), name: "p".into(), path: "/ws/w/p".into(), ..Default::default() };
    assert_refused(service.byo.lease_project(&id, project).await, 409, BoxErrorCode::BoxInUse);
    let lease = TemporaryLease { thread_id: Some("chat-1".into()), purpose_note: "x".into(), lifetime_minutes: Some(10) };
    assert_refused(service.byo.lease_temporary(&id, lease).await, 409, BoxErrorCode::BoxInUse);
    assert_eq!(setup.record(&id).purpose, "machine");
    setup.stop().await;
}

/// a chat's lease past its time limit is released by the reconciler
#[rt::test]
async fn an_expired_lease_is_released() {
    let setup = Setup::new().await;
    let id = setup.paired(local).await;
    setup.service().create_temporary_box(chat("chat-1", 10, "x"), None).await.unwrap();
    setup.advance(11 * 60_000);
    setup.service().reconcile_now().await.unwrap();
    setup.service().settled().await;
    assert_eq!(setup.record(&id).purpose, "machine");
    assert_eq!(setup.record(&id).state, "ready");
    setup.stop().await;
}

/// device-simulator flag and rename persist on the record and show on the summary
#[rt::test]
async fn the_device_flag_and_the_name_persist() {
    let setup = Setup::new().await;
    let id = setup.add("macos", "Mac").await.r#box.id;
    let updated = setup.service().byo.update(&id, &json!({ "deviceHost": true, "name": "Studio" })).await.unwrap();
    let updated = rt::json::to_value(&updated);
    assert_eq!(updated["deviceHost"], true);
    assert_eq!(updated["byo"]["name"], "Studio");
    let saved = setup.stored(&id).await;
    assert_eq!(saved["deviceHost"], true);
    assert_eq!(saved["machineName"], "Studio");
    let refused = setup.service().byo.update(&id, &json!({ "deviceHost": "yes" })).await;
    assert_refused(refused, 400, BoxErrorCode::BoxInvalidRequest);
    setup.stop().await;
}

/// Remove machine: a connected one uninstalls its service first; its credential is revoked and the record deleted
#[rt::test]
async fn remove_machine_uninstalls_its_service_first() {
    const LEFTOVER: &str = "/etc/systemd/system/tailscaled.service.d/orquester-oom.conf";
    let setup = Setup::new().await;
    let service = setup.service();
    let id = setup.add("linux", "Box").await.r#box.id;
    let connection = local(&id);
    // What pairing added is removed through orq-agent first (bootstrap_test runs the script itself);
    // here the machine answers that one file needed a sudo it doesn't have.
    let execs: Rc<RefCell<Vec<(String, Vec<String>)>>> = Rc::default();
    let (seen, exec) = (execs.clone(), connection.exec.borrow().clone());
    connection.exec.replace(Rc::new(move |options: BoxExecOptions| {
        seen.borrow_mut().push((options.command, options.args));
        let script = format!("echo 'orq-leftover: {LEFTOVER}'; exit 3");
        exec(BoxExecOptions { command: "sh".into(), args: vec!["-c".into(), script], ..Default::default() })
    }));
    setup.hub().connect(&id, connection.clone());
    setup.until(&id, "ready").await;

    let removed = service.byo.remove(&id).await.unwrap();
    assert_eq!(removed, RemoveByoMachineResponse { uninstalled: true, leftovers: Some(vec![LEFTOVER.into()]) });
    assert_eq!(*execs.borrow(), [("sh".to_owned(), vec!["-c".to_owned(), byo_unpair_cleanup_script()])]);
    let shutdown = connection.calls.borrow().iter().find(|call| call.method == "agent.shutdown").map(|call| call.params.clone());
    assert_eq!(shutdown, Some(json!({ "reason": "removed", "uninstall": true })));
    assert_eq!(*setup.hub().revoked.borrow(), [id.clone()]);
    assert!(service.registry.get(&id).is_none());

    // A machine still pairing is just cancelled.
    let other = setup.add("linux", "Other").await.r#box.id;
    assert_eq!(service.byo.remove(&other).await.unwrap(), RemoveByoMachineResponse { uninstalled: false, leftovers: None });
    assert!(service.registry.get(&other).is_none());
    setup.stop().await;
}
