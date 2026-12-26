//! Port of apps/daemon/src/agent-host/two-hosts.test.ts
//!
//! Two real agent host processes on one appdir: the retiring generation 0 and its replacement, generation 1, each the real host
//! (`start_agent_host`) with a scripted provider. A thread keeps running on the old host while a new thread runs on the new
//! one; at the end of its turn the old host releases it (session closed), the new host adopts it, and its log shows one writer
//! throughout. Every wait is on a process's own line, a stream's end or an exit, never a timer.
//!
//! The host process is the port of `two-hosts.fixture.ts` (`two_hosts_fixture.rs` in orq-agent-host-2, which depends on this
//! crate): a binary of that name, built into the same target directory. One lane gives both commands the same one:
//! `ORQ_RS_LANES=1 scripts/x build -p orq-agent-host-2 --bin two_hosts_fixture`, then
//! `ORQ_RS_LANES=1 scripts/x test -p orq-agent-host-support-1`.
use super::host_protocol::{AGENT_HOST_ENV, AgentHostHealthResponse, agent_host_routes as routes, agent_host_socket_path, agent_host_token_path};
use orq_config_3::config_pkg::{agent_chat_index_path, agent_chat_thread_attachments_dir, agent_chat_thread_dir, agent_host_foreign_threads_path};
use rt::Promise;
use rt::fs::{FileTime, MkdirOptions, WatchOptions, sync as fs};
use rt::http::{IncomingMessage, RequestOptions, request};
use rt::process::{ChildProcess, SIGKILL, SpawnOptions, spawn};
use rt::promise::Deferred;
use rt::testing::temp_dir;
use rt::{Env, json, path, readline};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

fn fixture() -> String {
    let deps = path::dirname(&rt::process::exec_path());
    let file = path::join(&[&path::dirname(&deps), "two_hosts_fixture"]);
    assert!(fs::exists(&file), "no {file}: build the binary two_hosts_fixture of orq-agent-host-2 first");
    file
}

type Match = Box<dyn Fn(&Value) -> bool>;

/// What a host printed, and who waits for a line of it.
#[derive(Default)]
struct Output {
    lines: RefCell<Vec<Value>>,
    waiters: RefCell<Vec<(Match, Deferred<rt::Result<Value>>)>>,
}

struct HostProcess {
    generation: i64,
    child: ChildProcess,
    socket_path: String,
    token: String,
    output: Rc<Output>,
}
impl Drop for HostProcess {
    fn drop(&mut self) {
        self.child.kill(SIGKILL);
    }
}

async fn start_host(appdir: &str, generation: i64, foreign_thread_ids: Option<&[&str]>) -> HostProcess {
    let socket_path = agent_host_socket_path(appdir, "linux", generation);
    let token_path = agent_host_token_path(appdir, generation);
    let mut env = Env::from_iter(
        [
            ("HOME", appdir),
            ("PATH", &rt::env::get("PATH").unwrap_or_else(|| "/usr/bin:/bin".to_owned())),
            ("ORQUESTER_APPDIR", appdir),
            ("TMPDIR", &path::join(&[appdir, "tmp"])),
            ("TSX_DISABLE_CACHE", "1"),
            (AGENT_HOST_ENV.socket, &socket_path),
            (AGENT_HOST_ENV.token_path, &token_path),
            (AGENT_HOST_ENV.generation, &generation.to_string()),
        ]
        .map(|(name, value)| (name.to_owned(), value.to_owned())),
    );
    if let Some(ids) = foreign_thread_ids {
        let foreign_path = agent_host_foreign_threads_path(appdir, generation);
        fs::write_file(&foreign_path, json::stringify(&json!({ "threadIds": ids }))).unwrap();
        env.insert(AGENT_HOST_ENV.foreign_threads.to_owned(), foreign_path);
    }
    let child = spawn(&fixture(), &[appdir], SpawnOptions { env: Some(env), ..Default::default() }).unwrap();
    child.stderr().resume();
    let output = Rc::new(Output::default());
    let seen = output.clone();
    readline::create_interface(&child.stdout()).on_line(move |text| {
        let line = json::parse(text).unwrap();
        seen.lines.borrow_mut().push(line.clone());
        let (answered, waiting) = seen.waiters.take().into_iter().partition(|(matches, _)| matches(&line));
        *seen.waiters.borrow_mut() = waiting;
        for (_, waiter) in answered {
            waiter.resolve(Ok(line.clone()));
        }
    });
    let mut host = HostProcess { generation, child, socket_path, token: String::new(), output };
    host.line(|entry| entry["ready"] == true).await;
    host.token = fs::read_file_to_string(&token_path).unwrap().trim().to_owned();
    host
}

impl HostProcess {
    /// The first stdout line `matches` accepts (lines already seen included).
    async fn line(&self, matches: impl Fn(&Value) -> bool + 'static) -> Value {
        if let Some(seen) = self.output.lines.borrow().iter().find(|line| matches(line)) {
            return seen.clone();
        }
        let found = Deferred::new();
        self.output.waiters.borrow_mut().push((Box::new(matches), found.clone()));
        let (waiter, generation) = (found.clone(), self.generation);
        self.child.once_exit(move |code, _| {
            waiter.reject(rt::Error::new(format!("host {generation} exited ({code:?}) before the line came")));
        });
        found.promise().await.unwrap()
    }
    async fn provider_call(&self, call: &'static str, thread_id: &'static str) {
        self.line(move |line| line["call"] == call && line["threadId"] == thread_id).await;
    }
    fn calls(&self, thread_id: &str, call: &str) -> usize {
        self.output.lines.borrow().iter().filter(|line| line["threadId"] == thread_id && line["call"] == call).count()
    }

    fn emit(&self, event: Value) {
        self.child.stdin().write(format!("{}\n", json::stringify(&json!({ "emit": event }))));
    }

    fn options(&self, method: &str, path: &str) -> RequestOptions {
        RequestOptions {
            socket_path: Some(self.socket_path.clone()),
            method: Some(method.to_owned()),
            path: Some(path.to_owned()),
            headers: vec![("authorization".to_owned(), format!("Bearer {}", self.token))].into(),
            ..Default::default()
        }
    }
    async fn call(&self, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
        let req = request(self.options(method, path)).unwrap();
        let response = req.response();
        match body.as_ref().map(json::stringify) {
            Some(payload) => {
                req.set_header("content-type", "application/json").unwrap();
                req.set_header("content-length", payload.len().to_string()).unwrap();
                req.end_with(payload);
            }
            None => req.end(),
        }
        let response = response.await.unwrap();
        let text = read_text(&response).await;
        (response.status_code(), if text.is_empty() { Value::Null } else { json::parse(&text).unwrap() })
    }
    /// An open `GET …/events`; settles when the host closes it.
    async fn stream(&self, path: &str) -> Promise<()> {
        let req = request(self.options("GET", path)).unwrap();
        let response = req.response();
        req.end();
        let response = response.await.unwrap();
        let ended = Deferred::new();
        let closed = ended.clone();
        response.once_close(move || {
            closed.resolve(());
        });
        response.resume();
        ended.promise()
    }

    async fn create(&self, thread_id: &str, work: &str) -> (u16, Value) {
        let body = json!({
            "threadId": thread_id,
            "projectPath": work,
            "cwd": work,
            "title": thread_id,
            "refId": "claude",
            "accountId": "acc1",
            "home": "account",
            "modelSelection": { "model": "test-model" },
            "runtimeMode": "approval-required"
        });
        self.call("POST", routes::CREATE_THREAD, Some(body)).await
    }
    async fn turn(&self, thread_id: &str) -> (u16, Value) {
        thread_local!(static COMMAND_SEQ: Cell<u32> = const { Cell::new(0) });
        COMMAND_SEQ.set(COMMAND_SEQ.get() + 1);
        let body = json!({ "commandId": format!("two-hosts-cmd-{}", COMMAND_SEQ.get()), "input": "work" });
        self.call("POST", &routes::turn(thread_id), Some(body)).await
    }
    async fn get(&self, path: &str) -> (u16, Value) {
        self.call("GET", path, None).await
    }
    async fn health(&self) -> AgentHostHealthResponse {
        json::from_value(self.get(routes::HEALTH).await.1).unwrap()
    }
    async fn stop(self) {
        let exited = self.child.exited();
        assert_eq!(self.call("POST", routes::STOP, None).await.0, 200);
        exited.await.unwrap();
    }
}

async fn read_text(response: &IncomingMessage) -> String {
    let (chunks, ended) = (Rc::new(RefCell::new(Vec::new())), Deferred::new());
    let (sink, end) = (chunks.clone(), ended.clone());
    response.on_data(move |chunk| sink.borrow_mut().extend_from_slice(chunk));
    response.once_end(move || {
        end.resolve(());
    });
    ended.promise().await;
    rt::buffer::to_utf8(&chunks.borrow())
}

fn runtime_event(event_type: &str, payload: Value) -> Value {
    json!({
        "eventId": format!("two-hosts-{event_type}"),
        "threadId": "busy",
        "createdAt": rt::date::now_iso(),
        "type": event_type,
        "payload": payload,
        "turnId": "turn-1"
    })
}

fn error_code(answer: &(u16, Value)) -> Option<&str> {
    json::get_str(&answer.1, &["error", "code"])
}

/// The sequence numbers of a thread's log, in file order.
fn log_seqs(appdir: &str, thread_id: &str) -> Vec<i64> {
    let text = fs::read_file_to_string(&path::join(&[&agent_chat_thread_dir(appdir, thread_id), "events.ndjson"])).unwrap();
    text.split('\n').filter(|line| !line.is_empty()).map(|line| json::parse(line).unwrap()["seq"].as_i64().unwrap()).collect()
}

/// What the shared index holds of the thread `busy`.
fn indexed_seq(appdir: &str) -> i64 {
    let index = sqlite::Database::open(&agent_chat_index_path(appdir), sqlite::Options { readonly: true, ..Default::default() }).unwrap();
    let row = index.prepare("SELECT last_seq FROM threads WHERE thread_id = ?").unwrap().get("busy").unwrap();
    index.close().unwrap();
    row.and_then(|row| row.int("last_seq")).unwrap_or(0)
}

/// "a running thread stays on the retiring host, new work runs on the new one, then it moves with one writer"
#[rt::test]
async fn a_running_thread_stays_on_the_retiring_host_then_moves_with_one_writer() {
    let appdir = temp_dir("agent-host-two-");
    let work = appdir.join("work");
    fs::mkdir(&work, MkdirOptions::RECURSIVE).unwrap();

    // Generation 0: a running thread, and one with nothing running.
    let old = start_host(&appdir, 0, None).await;
    assert_eq!(old.create("busy", &work).await.0, 200);
    assert_eq!(old.create("zz-idle", &work).await.0, 200);
    assert_eq!(old.turn("busy").await.0, 200);
    old.provider_call("sendTurn", "busy").await;
    old.emit(runtime_event("turn.started", json!({})));

    let retired = old.call("POST", routes::RETIRE, None).await.1;
    assert_eq!(retired, json!({ "ownedThreadIds": ["busy"] }), "only the thread with a turn running stays");
    let health = old.health().await;
    assert_eq!(health.retiring, Some(true));
    assert_eq!(health.owned_thread_ids, Some(vec!["busy".to_owned()]));
    assert_eq!(error_code(&old.create("late", &work).await), Some("HOST_RETIRING"));
    let at_retire = indexed_seq(&appdir);
    assert!(at_retire > 0, "the old host indexed it until it retired, and flushed that at the retire");

    // A partial upload left behind in each thread: the new host's boot sweep takes only its own.
    let part_of = |thread_id: &str| path::join(&[&agent_chat_thread_attachments_dir(&appdir, thread_id), "attachment-stale.part"]);
    for thread_id in ["busy", "zz-idle"] {
        let part = part_of(thread_id);
        fs::mkdir(&path::dirname(&part), MkdirOptions::RECURSIVE).unwrap();
        fs::write_file(&part, "half an upload").unwrap();
        let long = FileTime::date(rt::time::now_ms() - 6 * 60 * 60_000);
        fs::utimes(&part, long, long).unwrap();
    }
    let own_swept = Deferred::new();
    let (swept, idle_part) = (own_swept.clone(), part_of("zz-idle"));
    let watcher = rt::fs::watch(&path::dirname(&part_of("zz-idle")), WatchOptions::default(), move |event| {
        if event.filename == "attachment-stale.part" && !fs::exists(&idle_part) {
            swept.resolve(());
        }
    })
    .unwrap();

    // Generation 1, booted beside it with the running thread foreign.
    let next = start_host(&appdir, 1, Some(&["busy"])).await;
    own_swept.promise().await;
    watcher.close();
    assert!(fs::exists(&part_of("busy")), "a foreign thread is never swept");
    assert_eq!(error_code(&next.get(&routes::read("busy")).await), Some("THREAD_NOT_OWNED"));
    assert_eq!(next.get(&routes::read("zz-idle")).await.0, 200, "the released idle thread is the new host's");
    assert_eq!(next.create("fresh", &work).await.0, 200);
    assert_eq!(next.turn("fresh").await.0, 200);
    next.provider_call("sendTurn", "fresh").await;
    assert!(old.output.lines.borrow().iter().all(|line| line["threadId"] != "fresh"), "the new thread never reached the old host");

    // The old host's turn ends: it releases the thread.
    let watching = old.stream(&routes::events("busy")).await;
    old.emit(runtime_event("turn.completed", json!({ "state": "completed" })));
    watching.await;
    old.provider_call("stopSession", "busy").await;
    assert_eq!(old.health().await.owned_thread_ids, Some(vec![]));
    assert_eq!(error_code(&old.get(&routes::read("busy")).await), Some("THREAD_NOT_OWNED"));
    let released_seqs = log_seqs(&appdir, "busy");
    let before_adopt = indexed_seq(&appdir);
    assert_eq!(before_adopt, at_retire, "neither the retiring host (index closed) nor the new one (foreign) indexed it meanwhile");
    assert!(Some(&before_adopt) < released_seqs.last(), "the turn's end and the release were written after the retire");

    // The new host adopts it, and serves it from its own session.
    assert_eq!(next.call("POST", &routes::adopt("busy"), None).await.1, json!({ "adopted": true }));
    assert_eq!(next.get(&routes::read("busy")).await.0, 200);
    assert_eq!(next.turn("busy").await.0, 200);
    next.provider_call("sendTurn", "busy").await;
    assert_eq!(old.calls("busy", "sendTurn"), 1, "one turn there, none since");

    // One writer: the log's sequence never repeats or skips across the hand-over.
    let seqs = log_seqs(&appdir, "busy");
    assert_eq!(seqs, (1..=seqs.len() as i64).collect::<Vec<_>>());
    assert!(seqs.len() > released_seqs.len(), "the new host continued the same log");

    old.stop().await;
    next.stop().await;
}
