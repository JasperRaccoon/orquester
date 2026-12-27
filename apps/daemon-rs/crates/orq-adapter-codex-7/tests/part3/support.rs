//! What the workflow files share: the booted daemon's routes as JSON, the clock driven until something is done, and the fake chats' set-up.
pub use fastify::Inject;
pub use orq_adapter_codex_7::workflows::testing::daemon_harness::{BootOptions, Booted, TempAppdir, boot, run_finished, temp_appdir, wait_for_file_state};
use orq_api_5::api_pkg::{AgentAccountAgent, UsageResponse};
pub use orq_config_3::config_pkg::workflow_runs_dir;
use orq_mcp_catalog_1::mcp::catalog::contract::ThreadCaller;
use orq_workflows_1::workflows::contracts::Clock;
use orq_workflows_3::workflows::factory::{RealClockGuard, mock_real_clock};
pub use orq_workflows_agent_1::workflows::agent::testing::fake_chat_host::{FakeBehaviour, FakeChatHost, FakeChatHostOptions, ProviderStep};
pub use orq_workflows_agent_1::workflows::agent::testing::fake_clock::{FakeClock, flush_async};
use orq_workflows_agent_3::workflows::agent::testing::fake_context::{account, static_accounts, static_usage};
pub use rt::path::join;
pub use serde_json::{Value, json};
pub use std::cell::{Cell, RefCell};
pub use std::rc::Rc;

/// An answer: its status, and its body read as JSON (`null` when empty).
#[derive(Clone, Debug, PartialEq)]
pub struct Reply {
    pub status: i64,
    pub body: Value,
}

/// `json(h, method, url, payload)`.
pub async fn request(h: &Booted, method: &str, url: &str, payload: Option<Value>) -> Reply {
    let mut inject = Inject::new(method, url);
    if let Some(payload) = payload {
        inject = inject.payload(payload);
    }
    let res = h.inject(inject).await.unwrap();
    let body = if res.body().is_empty() { Value::Null } else { res.json().unwrap() };
    Reply { status: res.status_code, body }
}
pub async fn get(h: &Booted, url: &str) -> Reply {
    request(h, "GET", url, None).await
}
pub async fn post(h: &Booted, url: &str, payload: Value) -> Reply {
    request(h, "POST", url, Some(payload)).await
}

/// Creates a workflow: the answer's body.
pub async fn create(h: &Booted, body: Value) -> Value {
    let res = post(h, "/api/workflows", body).await;
    assert_eq!(res.status, 201, "{}", res.body);
    res.body
}
/// Starts it with that body: the run's id.
pub async fn start_run(h: &Booted, workflow_id: &str, body: Value) -> String {
    let res = post(h, &format!("/api/workflows/{workflow_id}/run"), body).await;
    assert_eq!(res.status, 200, "{}", res.body);
    string(&res.body["runId"])
}
/// The run as its route shows it.
pub async fn get_run(h: &Booted, run_id: &str) -> Value {
    let mut res = get(h, &format!("/api/workflow-runs/{run_id}")).await;
    assert_eq!(res.status, 200, "{}", res.body);
    res.body["run"].take()
}
/// The run's first gate (`Object.values(run.gates)[0]`).
pub fn first_gate(run: &Value) -> Option<&Value> {
    run["gates"].as_object()?.values().next()
}

/// A string of a JSON body. Panics on anything else.
#[track_caller]
pub fn string(value: &Value) -> String {
    value.as_str().unwrap_or_else(|| panic!("no string: {value}")).to_owned()
}
/// What [`assert_match!`] reads: a string, or a JSON one.
pub trait Text {
    fn text(&self) -> &str;
}
impl Text for str {
    fn text(&self) -> &str {
        self
    }
}
impl Text for String {
    fn text(&self) -> &str {
        self
    }
}
impl Text for Value {
    #[track_caller]
    fn text(&self) -> &str {
        self.as_str().unwrap_or_else(|| panic!("no string: {self}"))
    }
}
/// `assert.match(text, pattern)`.
#[macro_export]
macro_rules! assert_match {
    ($text:expr, $($pattern:tt)+) => {
        match $crate::support::Text::text(&$text) {
            text => assert!(rt::re!($($pattern)+).test(text), "{text}"),
        }
    };
}

/// The persisted run, read until it is `ready`.
pub async fn persisted_run(h: &Rc<Booted>, run_id: &str, ready: impl Fn(&Value) -> bool) -> Value {
    let file = join(&[&workflow_runs_dir(&h.root), run_id, "run.json"]);
    let read = || {
        let (h, run_id) = (h.clone(), run_id.to_owned());
        async move { Ok(rt::json::to_value(&h.run_store.load(&run_id).await?)) }
    };
    wait_for_file_state(&file, read, ready).await.unwrap()
}

/// Whether the run's end was on the bus.
pub fn finished_in(h: &Booted, run_id: &str) -> bool {
    h.events.borrow().iter().any(run_finished(run_id))
}

/// Runs the fake clock until `done()`: lets real I/O (run.json writes, the routes) settle, then jumps to the next fake timer: the agent block's
/// waits, the fake provider's steps, the engine's throttles.
pub async fn drive_until(h: &Booted, clock: &FakeClock, done: impl AsyncFn() -> bool, label: &str) {
    for _ in 0..20_000 {
        flush_async().await;
        futures_all(h).await;
        if done().await {
            return;
        }
        let now = clock.now().get_time() as i64;
        clock.advance(clock.next_timer_at().map_or(0, |at| (at - now).clamp(0, 1_000))).await;
    }
    panic!("drive_until gave up: {label}");
}
async fn futures_all(h: &Booted) {
    let (runs, state) = (h.run_store.clone(), h.state.clone());
    let (runs, state) = (rt::spawn(async move { runs.flush().await }), rt::spawn(async move { state.flush().await }));
    runs.await;
    state.await;
}

/// A daemon over the fake chats of one account, `alpha` (`a1`) of Claude, everything it times on the fake clock.
pub struct Chats {
    pub clock: Rc<FakeClock>,
    pub host: Rc<FakeChatHost>,
    pub dir: TempAppdir,
    _clock: RealClockGuard,
}
impl Chats {
    pub async fn new(start: &str, behaviour: FakeBehaviour) -> Self {
        let clock = FakeClock::starting_at(start);
        let host = FakeChatHost::new(FakeChatHostOptions {
            accounts: Some(vec![account(AgentAccountAgent::Claude, "a1", "alpha")]),
            behaviour: Some(behaviour),
            ..FakeChatHostOptions::new(clock.clone())
        });
        let dir = temp_appdir(&["acme/app"]).await.unwrap();
        let _clock = mock_real_clock(clock.clone());
        Self { clock, host, dir, _clock }
    }
    /// The daemon, or its restart.
    pub async fn boot(&self) -> Rc<Booted> {
        let host = self.host.clone();
        let options = BootOptions {
            engine_api: Some(Box::new(move |_| host)),
            accounts: Some(static_accounts(self.host.clone())),
            usage: Some(static_usage(UsageResponse::default())),
            ..Default::default()
        };
        boot(&self.dir.root, options).await.unwrap()
    }
    pub fn project_path(&self) -> String {
        join(&[&self.dir.workspaces_dir, "acme", "app"])
    }
    /// What each turn was sent, in order.
    pub fn inputs(&self) -> Vec<String> {
        self.host.turn_log.borrow().iter().map(|turn| turn.input.clone()).collect()
    }
    /// The ids of the chats that block owns.
    pub fn sessions_of(&self, node_id: &str) -> Vec<String> {
        self.host.sessions_owned_by(node_id).iter().map(|session| session.borrow().id.clone()).collect()
    }
    /// Whether one turn was sent, and the first chat of that block is running it.
    pub fn turn_runs(&self, node_id: &str) -> bool {
        self.host.turn_log.borrow().len() == 1 && self.host.sessions_owned_by(node_id)[0].borrow().active_turn_id.is_some()
    }
}

/// The agents' chain of every agent block here: Claude's opus on account `a1`.
pub fn chain() -> Value {
    json!([{ "agent": "claude", "model": "opus", "accounts": {
        "strategy": "fixed", "includeSystem": false, "soonestResetWindow": "weekly", "leastUsedMetric": "max", "unknownUsage": "last",
        "accounts": ["a1"],
    } }])
}

/// A `ThreadCaller` by its JSON-ish parts.
pub fn thread_caller(thread_id: &str, title: &str, runtime_mode: &str) -> ThreadCaller {
    ThreadCaller {
        thread_id: thread_id.into(),
        title: title.into(),
        project_path: String::new(),
        workspace: String::new(),
        cwd: "/".into(),
        box_paths: None,
        project_box_id: None,
        agent_id: rt::json::from_value(json!("claude")).unwrap(),
        call_id: format!("call-{thread_id}"),
        runtime_mode: rt::json::from_value(json!(runtime_mode)).unwrap(),
        planning: false,
        workflow_owned: false,
        exchange: None,
        delivered: None,
    }
}
