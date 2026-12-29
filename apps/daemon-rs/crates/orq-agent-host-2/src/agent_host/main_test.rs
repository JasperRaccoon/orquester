//! Port of apps/daemon/src/agent-host/main.test.ts
//!
//! The composition root, booted for real on a throwaway appdir.
//!
//! Only what the wiring itself owns is asserted here: everything reachable through a seam belongs in that seam's own test. The store's sweep is exactly
//! such a case: the store owns the sweep and its 6 h interval, and the only thing that can prove the HOST asks for one at boot is a real boot.
use super::*;
use crate::agent_host::orchestration::testing::{
    ScriptedAdapter, ScriptedAdapterOptions, ScriptedCallKind, count_calls, create_recording_logger, create_scripted_adapter,
};
use orq_agent_host_boxes_1::agent_host::adapter::{RuntimeEventStream, StartSessionInput};
use orq_agent_host_support_1::agent_host::host_protocol::{CreateHostThreadRequest, HostThreadCreateFields, agent_host_routes};
use orq_api_agent_chat_13::api_pkg::agent_chat::{ModelSelection, RuntimeEvent, RuntimeMode, ThreadSearchQuery};
use orq_config_3::config_pkg::agent_chat_thread_events_path;
use rt::fs::{FileTime, WatchOptions, sync};
use rt::http::RequestOptions;
use rt::testing::{TempDir, temp_dir};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;

/// No provider CLI on this host's PATH: the boot refresh must not probe the machine's real ones, whose probes outlived the test and wrote their temp
/// dirs back into the removed appdir.
fn host_env(appdir: &str, extra: &[(&str, &str)]) -> Env {
    let tmp = path::join(&[appdir, "tmp"]);
    let base = [("HOME", appdir), ("PATH", "/usr/bin:/bin"), ("ORQUESTER_APPDIR", appdir), ("TMPDIR", &tmp)];
    base.iter().chain(extra).map(|(name, value)| (name.to_string(), value.to_string())).collect()
}

async fn boot(appdir: &TempDir, extra: &[(&str, &str)]) -> Result<Rc<AgentHost>> {
    start_agent_host(StartAgentHostOptions {
        appdir: Some(appdir.to_string()),
        env: Some(host_env(appdir, extra)),
        logger: Some(create_recording_logger()),
        ..Default::default()
    })
    .await
}

#[rt::test]
async fn sweeps_once_at_boot_so_a_restart_collects_what_accumulated_while_it_was_down() {
    let appdir = temp_dir("agent-host-boot-");
    let pending_dir = path::join(&[&agent_chat_dir(&appdir), "pending-attachments"]);
    sync::mkdir(&pending_dir, MkdirOptions::RECURSIVE).unwrap();

    // An upload whose connection died with the previous process. The store's own interval is 6 h, so a host restarted more often than that would never
    // collect this at all.
    let stale = path::join(&[&pending_dir, "attachment-1-abcdef.part"]);
    sync::write_file(&stale, "half an upload").unwrap();
    let old = FileTime::from((time::now_ms() - 6 * 60 * 60_000) as f64 / 1000.0);
    sync::utimes(&stale, old, old).unwrap();

    // …and one that is still fresh, which must survive.
    let fresh = path::join(&[&pending_dir, "attachment-2-fedcba.part"]);
    sync::write_file(&fresh, "an upload in flight").unwrap();

    let swept = Deferred::new();
    let watcher = {
        let swept = swept.clone();
        fs::watch(&pending_dir, WatchOptions::default(), move |event| {
            if event.filename == "attachment-1-abcdef.part" {
                swept.resolve(());
            }
        })
        .unwrap()
    };

    let host = boot(&appdir, &[]).await.unwrap();
    host.ready.clone().await.unwrap();
    swept.promise().await;
    assert!(!sync::exists(&stale));
    assert!(sync::exists(&fresh), "an upload still in flight is not collected");
    watcher.close();
    // `store.close()` runs here; a second stop must stay safe.
    host.stop().await.unwrap();
    host.stop().await.unwrap();
}

#[rt::test]
async fn refuses_to_boot_on_a_foreign_threads_file_it_cannot_read_or_parse_or_a_malformed_generation() {
    let appdir = temp_dir("agent-host-boot-");
    let socket = path::join(&[&appdir, "h.sock"]);
    let foreign = path::join(&[&appdir, "foreign.json"]);
    let refusal = async |extra: (&str, &str)| {
        let error = boot(&appdir, &[(AGENT_HOST_ENV.socket, &socket), extra]).await.err().expect("the boot is refused");
        error.message().to_owned()
    };
    // Named but missing: the host must not guess which threads are another's.
    let missing = refusal((AGENT_HOST_ENV.foreign_threads, &foreign)).await;
    assert!(missing.starts_with("The foreign-threads file ORQUESTER_AGENT_HOST_FOREIGN_THREADS names could not be read: ENOENT"), "{missing}");
    sync::write_file(&foreign, r#"{"threadIds":["ok","../escape"]}"#).unwrap();
    assert!(refusal((AGENT_HOST_ENV.foreign_threads, &foreign)).await.contains("foreign-threads file"));
    assert_eq!(
        refusal((AGENT_HOST_ENV.generation, "-1")).await,
        "ORQUESTER_AGENT_HOST_GENERATION must be a non-negative integer, not '-1'."
    );
    assert!(!sync::exists(&socket), "nothing was bound");
}

/// Reads what has reached `client` the moment the host starts opening its thread index (its complaint about a file that is no database).
struct AnsweredBeforeIndex {
    client: RefCell<UnixStream>,
    answered: RefCell<Option<String>>,
}
impl AdapterLogger for AnsweredBeforeIndex {
    fn debug(&self, _message: &str, _detail: Option<LogDetail<'_>>) {}
    fn info(&self, _message: &str, _detail: Option<LogDetail<'_>>) {}
    fn warn(&self, message: &str, _detail: Option<LogDetail<'_>>) {
        if message == "agent-host: thread index is unusable; deleting and rebuilding it" {
            let mut bytes = [0; 512];
            let read = self.client.borrow_mut().read(&mut bytes).unwrap_or(0);
            *self.answered.borrow_mut() = Some(String::from_utf8_lossy(&bytes[..read]).into_owned());
        }
    }
    fn error(&self, _message: &str, _detail: Option<LogDetail<'_>>) {}
}

/// Not in the TS suite: opening the index is synchronous and grows with the history, so the health answer the gate released is on its way first.
#[rt::test]
async fn answers_the_health_request_the_gate_released_before_it_opens_the_thread_index() {
    let appdir = temp_dir("agent-host-boot-");
    let index_path = agent_chat_index_path(&appdir);
    sync::mkdir(&path::dirname(&index_path), MkdirOptions::RECURSIVE).unwrap();
    sync::write_file(&index_path, "not a database, however long this line may be".repeat(40)).unwrap();
    let socket_path = path::join(&[&appdir, "h.sock"]);
    // The adapters are acquired before the gate opens: this one takes until the test has its health request in.
    let asked = Deferred::<()>::new();
    let factory: AdapterFactory = {
        let asked = asked.promise();
        Rc::new(move |_| {
            let asked = asked.clone();
            Box::pin(async move {
                asked.await;
                Err(Error::new("no provider here"))
            })
        })
    };
    // The listener takes a connection only once the host is up: the client is swapped in then.
    let (idle, _) = UnixStream::pair().unwrap();
    let logger = Rc::new(AnsweredBeforeIndex { client: RefCell::new(idle), answered: RefCell::default() });
    let host = start_agent_host(StartAgentHostOptions {
        appdir: Some(appdir.to_string()),
        env: Some(host_env(&appdir, &[(AGENT_HOST_ENV.socket, &socket_path)])),
        logger: Some(logger.clone()),
        adapter_factories: [(ADAPTER_IDS[0], factory)].into_iter().collect(),
        ..Default::default()
    })
    .await
    .unwrap();
    let token = sync::read_file_to_string(&agent_host_token_path(&appdir, 0)).unwrap();
    let mut client = UnixStream::connect(&socket_path).unwrap();
    write!(client, "GET /health HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {}\r\n\r\n", token.trim()).unwrap();
    client.set_nonblocking(true).unwrap();
    *logger.client.borrow_mut() = client;
    // A stranger is refused without the gate, and taken after the first: once it is answered, the first waits on the gate.
    let stranger = rt::http::request(RequestOptions { socket_path: Some(socket_path), path: Some("/health".to_owned()), ..Default::default() }).unwrap();
    let refused = stranger.response();
    stranger.end();
    assert_eq!(refused.await.unwrap().status_code(), 401);
    assert_eq!(*logger.answered.borrow(), None);
    asked.resolve(());
    host.ready.clone().await.unwrap();
    while logger.answered.borrow().is_none() {
        promise::tick().await;
    }
    let answered = logger.answered.borrow().clone().unwrap();
    assert!(answered.starts_with("HTTP/1.1 200 "), "{answered:?}");
    host.stop().await.unwrap();
}

/// A ready host with this adapter.
async fn host_with_adapter(appdir: &TempDir, adapter: Rc<ScriptedAdapter>, extra: &[(&str, &str)]) -> Rc<AgentHost> {
    let id = adapter.id();
    let factory: AdapterFactory = Rc::new(move |_| {
        let adapter = adapter.clone();
        Box::pin(async move { Ok(adapter as Rc<dyn AgentAdapter>) })
    });
    let host = start_agent_host(StartAgentHostOptions {
        appdir: Some(appdir.to_string()),
        env: Some(host_env(appdir, extra)),
        logger: Some(create_recording_logger()),
        adapter_factories: [(id, factory)].into_iter().collect(),
        ..Default::default()
    })
    .await
    .unwrap();
    host.ready.clone().await.unwrap();
    host
}

/// Its thread "t1", loaded.
async fn create_thread(host: &AgentHost, appdir: &TempDir) {
    let fields = HostThreadCreateFields {
        thread_id: "t1".to_owned(),
        project_path: appdir.to_string(),
        cwd: appdir.to_string(),
        title: "t1".to_owned(),
        ref_id: "claude".to_owned(),
        home: Some(AccountHomeKind::System),
        model_selection: Some(json!({ "model": "test-model" })),
        runtime_mode: Some("approval-required".into()),
        ..Default::default()
    };
    host.orchestrator.create_thread(CreateHostThreadRequest { fields, ..Default::default() }).await.unwrap();
}

/// agent host boot — the provider probes — Codex is probed under its default account, also beside an account record this version cannot use
#[rt::test]
async fn codex_is_probed_under_its_default_account() {
    let appdir = temp_dir("agent-host-boot-");
    let accounts = json!({ "accounts": [{ "id": 7 }], "defaults": { "codex": "acct" } });
    rt::testing::write(&agent_accounts_file(&appdir), &json::stringify(&accounts));
    let adapter = create_scripted_adapter(ScriptedAdapterOptions { id: Some(AgentAdapterId::Codex), ..Default::default() });
    let host = host_with_adapter(&appdir, adapter.clone(), &[]).await;
    while count_calls(&adapter, ScriptedCallKind::RefreshSnapshot) == 0 {
        promise::tick().await;
    }
    let probe = adapter.calls.borrow()[0].detail.clone().unwrap();
    let home = path::join(&[&daemon_config_dir(&appdir), "agent-accounts/codex/acct/home"]);
    assert_eq!(probe["home"], json!({ "kind": "account", "accountId": "acct", "path": home }));
    host.stop().await.unwrap();
}

/// agent host stop — a repeated stop waits for the teardown under way
#[rt::test]
async fn a_repeated_stop_waits_for_the_teardown_under_way() {
    let appdir = temp_dir("agent-host-stop-");
    let adapter = create_scripted_adapter(ScriptedAdapterOptions::default());
    let (entered, release) = (Deferred::<()>::new(), Deferred::<()>::new());
    adapter.overrides.stop_all.set({
        let (adapter, entered, release) = (Rc::downgrade(&adapter), entered.clone(), release.promise());
        Rc::new(move || {
            let (adapter, release) = (adapter.clone(), release.clone());
            entered.resolve(());
            rt::spawn(async move {
                release.await;
                if let Some(adapter) = adapter.upgrade() {
                    adapter.close();
                }
                Ok(())
            })
        })
    });
    let host = host_with_adapter(&appdir, adapter, &[]).await;

    // The `/stop` teardown, then the signal's.
    let first = host.stop();
    let repeat_ended = Rc::new(Cell::new(false));
    let repeat = {
        let (stopped, ended) = (host.stop(), repeat_ended.clone());
        rt::spawn(async move {
            stopped.await.unwrap();
            ended.set(true);
        })
    };
    entered.promise().await;
    promise::tick().await;
    assert!(!repeat_ended.get(), "the process would exit with a provider child still stopping");
    release.resolve(());
    first.await.unwrap();
    repeat.await;
}

/// The adapter's own stream, each event of the teardown read 600 ms after the one before.
struct SlowTeardownStream {
    source: Rc<dyn RuntimeEventStream>,
    tearing_down: Rc<Cell<bool>>,
}
#[async_trait::async_trait(?Send)]
impl RuntimeEventStream for SlowTeardownStream {
    async fn next(&self) -> Result<Option<RuntimeEvent>> {
        let event = self.source.next().await?;
        if self.tearing_down.get() && event.is_some() {
            time::sleep(600).await;
        }
        Ok(event)
    }
}

/// agent host stop — the teardown's rows are all written, however slowly they are read
#[rt::test(paused)]
async fn the_teardowns_rows_are_all_written_however_slowly_they_are_read() {
    let appdir = temp_dir("agent-host-stop-");
    let adapter = create_scripted_adapter(ScriptedAdapterOptions::default());
    let rows = ["row 1", "row 2", "row 3", "row 4", "row 5"];
    let tearing_down = Rc::<Cell<bool>>::default();
    adapter.overrides.events.set(Rc::new(SlowTeardownStream { source: adapter.original().events(), tearing_down: tearing_down.clone() }));
    adapter.overrides.stop_all.set({
        let scripted = adapter.original();
        Rc::new(move || {
            tearing_down.set(true);
            for message in rows {
                let event = json!({
                    "eventId": message, "threadId": "t1", "createdAt": "1970-01-01T00:00:00.000Z", "type": "runtime.warning",
                    "payload": { "message": message },
                });
                scripted.emit(json::from_value(event).unwrap());
            }
            scripted.close();
            Promise::resolved(Ok(()))
        })
    });
    let host = host_with_adapter(&appdir, adapter, &[]).await;
    create_thread(&host, &appdir).await;

    host.stop().await.unwrap();

    let log = sync::read_file_to_string(&agent_chat_thread_events_path(&appdir, "t1")).unwrap();
    assert_eq!(rows.into_iter().filter(|row| log.contains(row)).collect::<Vec<_>>(), rows);
}

/// agent host updates — a retire that ends after its unretire leaves the thread index open
#[rt::test]
async fn a_retire_that_ends_after_its_unretire_leaves_the_thread_index_open() {
    let appdir = temp_dir("agent-host-retire-");
    let adapter = create_scripted_adapter(ScriptedAdapterOptions::default());
    let (closing, fail) = (Deferred::<()>::new(), Deferred::<()>::new());
    adapter.overrides.stop_session.set({
        let (closing, fail) = (closing.clone(), fail.promise());
        Rc::new(move |_, _| {
            closing.resolve(());
            let fail = fail.clone();
            rt::spawn(async move {
                fail.await;
                Err(Error::new("the session did not close"))
            })
        })
    });
    let socket_path = path::join(&[&appdir, "h.sock"]);
    let host = host_with_adapter(&appdir, adapter.clone(), &[(AGENT_HOST_ENV.socket, &socket_path)]).await;
    create_thread(&host, &appdir).await;
    let home = AccountHome { kind: AccountHomeKind::System, account_id: None, path: appdir.to_string() };
    let model = ModelSelection { model: "test-model".to_owned(), ..Default::default() };
    adapter.start_session(StartSessionInput::new("t1", &*appdir, home, model, RuntimeMode::ApprovalRequired)).await.unwrap();
    let token = sync::read_file_to_string(&agent_host_token_path(&appdir, 0)).unwrap().trim().to_owned();
    let post = |route: &str| {
        let request = rt::http::request(RequestOptions {
            method: Some("POST".to_owned()),
            socket_path: Some(socket_path.clone()),
            path: Some(route.to_owned()),
            headers: vec![("authorization".to_owned(), format!("Bearer {token}"))].into(),
            ..Default::default()
        })
        .unwrap();
        let answer = request.response();
        request.end();
        answer
    };

    let retire = post(agent_host_routes::RETIRE);
    closing.promise().await;
    let unretire = post(agent_host_routes::UNRETIRE);
    while host.orchestrator.is_retiring() {
        promise::tick().await;
    }
    fail.resolve(());
    assert_eq!(unretire.await.unwrap().status_code(), 200);
    assert_eq!(retire.await.unwrap().status_code(), 200);
    assert!(host.orchestrator.search_threads(ThreadSearchQuery { q: "anything".to_owned(), limit: Some(1), project_path: None }).indexed);
    adapter.close();
    host.stop().await.unwrap();
}
