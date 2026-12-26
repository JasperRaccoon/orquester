//! Port of apps/daemon/src/agent-host/adapters/claude/lifecycle.test.ts
//!
//! Runtime-level tests: the real adapter, the real normaliser and the real supervision, driven against a **scripted peer** that speaks the Agent
//! SDK's `Query` surface (§9). Nothing here waits on a timer: every deadline is advanced on a paused clock, and every I/O wait follows file
//! completion.
//!
//! Covered: spawn failure, a missing binary, a CLI below the version gate, a handshake timeout, an exit mid-turn, interrupt ordering with a
//! pending approval, settle-as-cancel, lazy recovery after death, steering, resume, rollback and compaction.
use crate::support::{DebugLines, connect_in_process};
use claude_sdk::{
    CanUseTool, CanUseToolOptions, DialogOptions, InterruptReceipt, McpServerConfig, Options, PermissionMode, Prompt, Query, QueryParams, SDKMessage,
    SDKUserMessage, Skills, UserDialogRequest, UserDialogResult,
};
use futures::{FutureExt, StreamExt};
use orq_adapter_claude_3::agent_host::adapters::claude::fixtures::{FixtureLineKind, counting_ids, read_claude_fixture};
use orq_adapter_claude_4::agent_host::adapters::claude::deps::ClaudeAdapterDeps;
use orq_adapter_claude_5::agent_host::adapters::claude::async_queue::AsyncEventQueue;
use orq_adapter_claude_6::agent_host::adapters::claude::create_claude_adapter_with;
use orq_agent_host_2::agent_host::session_tools::testing::recording_session_tools;
use orq_agent_host_boxes_1::agent_host::adapter::{
    APPROVAL_REDIRECT_MESSAGE, AdapterContext, AgentAdapter, ApprovalResponseOptions, Clock, ForkConversationInput, ForkCut, RefreshSnapshotInput,
    RollbackTarget, SendTurnInput, SendTurnResult, StartSessionInput, StopSessionOptions,
};
use orq_agent_host_session_tools_1::agent_host::support::spawn::{ChildExitReason, ProviderChild};
use orq_agent_host_session_tools_2::agent_host::session_tools::SessionToolsHost;
use orq_agent_host_store_1::agent_host::orchestration::resume::resume_cursor_for;
use orq_agent_host_support_1::agent_host::host_protocol::{HostThreadProfile, SessionToolsManifest};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AccountHome, AccountHomeKind, AgentAdapterId, ApprovalDecision, AttachmentRef, HISTORICAL_RAW_SOURCE, InteractionMode, ModelSelection,
    ProviderSessionStatus, RuntimeMode,
};
use orq_config_3::config_pkg::IdleCompactionMode;
use orq_mcp_7::session_profiles::preparers::claude_testing::{FIXTURE_SECRETS, FIXTURE_SETTINGS, make_claude_profile_fixture};
use orq_session_profiles_3::session_profiles::manifest::{PreparedManifest, write_prepared_manifest};
use orq_session_profiles_3::session_profiles::preparer::SessionProfilePreparer;
use orq_session_profiles_3::session_profiles::preparers::claude::ClaudePreparer;
use rt::abort::{AbortController, AbortSignal};
use rt::date::{self, Date};
use rt::fs::{MkdirOptions, sync};
use rt::promise::{after_microtasks, tick};
use rt::stream::{Readable, Writable};
use rt::testing::{TempDir, temp_dir};
use rt::time::{monotonic_ms, timeout};
use rt::{Deferred, Error, Promise, Result, json, path, re};
use serde_json::{Map, Value, json};
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::Rc;

/// What must come without anybody moving the clock. A missing one fails the test rather than hanging it.
async fn soon<T>(what: &str, seen: impl Fn() -> String, wait: impl Future<Output = T>) -> T {
    let at = monotonic_ms();
    let Some(done) = timeout(5_000, wait).await else { panic!("timed out waiting for {what}; saw {}", seen()) };
    assert_eq!(monotonic_ms(), at, "{what} came of a timer that no test advanced");
    done
}

// The scripted peer

/// How the scripted peer answers `getContextUsage` (§7.6).
#[derive(Clone, Copy, Default, PartialEq)]
enum ContextUsage {
    /// With [`context_usage_response`].
    #[default]
    Ok,
    /// The older CLI that does not implement the control request.
    Reject,
    /// Never answers, so only the deadline ends the wait.
    Hang,
    /// The shape an SDK that predates the method has.
    Absent,
}

fn context_usage_response() -> Value {
    json!({
        "categories": [{ "name": "Messages", "tokens": 8, "kind": "used" }, { "name": "Free space", "tokens": 984_132, "kind": "free" }],
        "totalTokens": 15_868,
        "maxTokens": 1_000_000,
        "rawMaxTokens": 1_000_000,
        "percentage": 2,
        "autoCompactThreshold": 967_000,
        "isAutoCompactEnabled": true,
        "model": "claude-sonnet-5",
        "apiUsage": null
    })
}

struct ScriptedQuery {
    messages: Rc<AsyncEventQueue<SDKMessage>>,
    received: RefCell<Vec<SDKUserMessage>>,
    /// Every call, with its argument (`null` for none).
    calls: RefCell<Vec<(&'static str, Value)>>,
    can_use_tool: Option<CanUseTool>,
    initialized: Deferred<()>,
    init_resolves: bool,
    context_usage: ContextUsage,
    context_usage_calls: Cell<i64>,
    interrupt_receipt: RefCell<InterruptReceipt>,
    closed: Cell<bool>,
    /// What the handshake's `commands` carries.
    init_commands: Value,
    /// How many turns [`Self::next_turn`] has waited for.
    awaited: Cell<usize>,
    turn_waiters: RefCell<Vec<Deferred<()>>>,
}
impl ScriptedQuery {
    fn new(params: QueryParams, options: &HarnessOptions) -> Rc<Self> {
        let peer = Rc::new(Self {
            messages: Rc::new(AsyncEventQueue::new()),
            received: RefCell::default(),
            calls: RefCell::default(),
            can_use_tool: params.options.can_use_tool,
            initialized: Deferred::new(),
            init_resolves: !options.init_hangs,
            context_usage: options.context_usage,
            context_usage_calls: Cell::new(0),
            interrupt_receipt: RefCell::default(),
            closed: Cell::new(false),
            init_commands: options.init_commands.clone(),
            awaited: Cell::new(0),
            turn_waiters: RefCell::default(),
        });
        if let Prompt::Stream(mut prompt) = params.prompt {
            let reader = peer.clone();
            rt::spawn(async move {
                while let Some(message) = prompt.next().await {
                    reader.received.borrow_mut().push(message.unwrap());
                    for waiter in reader.turn_waiters.take() {
                        waiter.resolve(());
                    }
                }
            })
            .detach();
        }
        peer
    }

    /// Resolves once the peer has been handed one more message than the earlier calls waited for.
    async fn next_turn(&self) {
        self.awaited.set(self.awaited.get() + 1);
        let handed = async {
            while self.received.borrow().len() < self.awaited.get() {
                let waiter = Deferred::new();
                let come = waiter.promise();
                self.turn_waiters.borrow_mut().push(waiter);
                come.await;
            }
        };
        soon("a turn", || format!("{} message(s)", self.received.borrow().len()), handed).await;
    }

    fn emit(&self, message: Value) {
        self.messages.push(SDKMessage::new(message));
    }
    fn end_stream(&self) {
        self.messages.close();
    }
    /// `received[index]`, whole.
    fn message(&self, index: usize) -> Value {
        json::to_value(&self.received.borrow()[index])
    }
    /// `received[index].message.content`.
    fn content(&self, index: usize) -> Vec<Value> {
        self.message(index)["message"]["content"].as_array().unwrap().clone()
    }
    /// The text of the last content block of `received[index]`.
    fn last_text(&self, index: usize) -> String {
        self.content(index).last().unwrap()["text"].as_str().unwrap().to_owned()
    }
    /// The arguments of every call of `op`, in order.
    fn calls_of(&self, op: &str) -> Vec<Value> {
        self.calls.borrow().iter().filter(|call| call.0 == op).map(|call| call.1.clone()).collect()
    }
    fn called(&self, op: &'static str, arg: Value) -> Promise<Result<()>> {
        self.calls.borrow_mut().push((op, arg));
        Promise::resolved(Ok(()))
    }
    /// The CLI asks for a permission.
    fn ask(&self, tool: &str, input: Value, options: CanUseToolOptions) -> Decision {
        Decision(rt::spawn(self.can_use_tool.as_ref().unwrap()(tool.to_owned(), input, options)))
    }
}
/// What `canUseTool` promised.
struct Decision(Promise<Result<Option<claude_sdk::PermissionResult>>>);
impl Decision {
    async fn json(self) -> Value {
        json::to_value(&soon("a decision", String::new, self.0).await.unwrap().expect("a decision, not null"))
    }
    async fn behavior(self) -> String {
        self.json().await["behavior"].as_str().unwrap().to_owned()
    }
}
/// `canUseTool`'s last argument with only what every request has.
fn asked(tool_use_id: &str, request_id: &str) -> CanUseToolOptions {
    CanUseToolOptions {
        signal: AbortSignal::never(),
        suggestions: None,
        blocked_path: None,
        mcp_server: None,
        decision_reason: None,
        title: None,
        display_name: None,
        description: None,
        default_to_no: None,
        suppress_always_allow_rule: None,
        tool_use_id: tool_use_id.to_owned(),
        agent_id: None,
        request_id: request_id.to_owned(),
        matched_ask_rule: None,
    }
}

/// An SDK object with none of the methods.
struct Bare;
impl Query for Bare {}

/// The peer as the adapter holds it.
struct PeerQuery(Rc<ScriptedQuery>);
impl Query for PeerQuery {
    fn next(&self) -> Promise<Result<Option<SDKMessage>>> {
        let messages = self.0.messages.clone();
        rt::spawn(async move { Ok(messages.next().await) })
    }
    fn initialization_result(&self) -> Promise<Result<Value>> {
        let _ = self.0.called("initializationResult", Value::Null);
        self.0.initialized.resolve(());
        if !self.0.init_resolves {
            // Never resolves: the handshake deadline is the only thing that ends this wait.
            return rt::spawn(std::future::pending());
        }
        Promise::resolved(Ok(json!({ "commands": self.0.init_commands, "models": [], "account": {} })))
    }
    fn interrupt(&self) -> Promise<Result<Option<InterruptReceipt>>> {
        let _ = self.0.called("interrupt", Value::Null);
        Promise::resolved(Ok(Some(self.0.interrupt_receipt.borrow().clone())))
    }
    fn stop_task(&self, task_id: &str) -> Promise<Result<()>> {
        self.0.called("stopTask", json!(task_id))
    }
    fn set_model(&self, model: Option<&str>) -> Promise<Result<()>> {
        self.0.called("setModel", json!(model))
    }
    fn set_permission_mode(&self, mode: PermissionMode) -> Promise<Result<()>> {
        self.0.called("setPermissionMode", json!(mode))
    }
    fn apply_flag_settings(&self, settings: Value) -> Promise<Result<()>> {
        self.0.called("applyFlagSettings", settings)
    }
    fn get_context_usage(&self, detail: Option<&str>) -> Promise<Result<Value>> {
        if self.0.context_usage == ContextUsage::Absent {
            return Bare.get_context_usage(detail);
        }
        let _ = self.0.called("getContextUsage", json!({ "detail": detail }));
        let calls = self.0.context_usage_calls.get();
        self.0.context_usage_calls.set(calls + 1);
        match self.0.context_usage {
            ContextUsage::Reject => Promise::resolved(Err(Error::new("unknown control request subtype: get_context_usage"))),
            ContextUsage::Hang => rt::spawn(std::future::pending()),
            // The context grows between calls, as a real one does, so a later refresh is a genuinely new reading and not swallowed by the
            // normaliser's dedupe.
            _ => {
                let mut usage = context_usage_response();
                usage["totalTokens"] = json!(15_868 + calls * 1_000);
                Promise::resolved(Ok(usage))
            }
        }
    }
    fn close(&self) {
        let _ = self.0.called("close", Value::Null);
        self.0.closed.set(true);
        self.0.messages.close();
    }
}

/// The query of a probe.
struct ProbeQuery;
impl Query for ProbeQuery {
    fn next(&self) -> Promise<Result<Option<SDKMessage>>> {
        Promise::resolved(Ok(None))
    }
    fn initialization_result(&self) -> Promise<Result<Value>> {
        Promise::resolved(Ok(json!({
            "commands": [{ "name": "review", "description": "Review", "argumentHint": "" }],
            "models": [{
                "value": "sonnet",
                "resolvedModel": "claude-sonnet-5",
                "displayName": "Sonnet",
                "supportsEffort": true,
                "supportedEffortLevels": ["low", "medium", "high", "xhigh", "max"]
            }],
            "account": { "email": "user@example.invalid", "subscriptionType": "Claude Max", "apiProvider": "firstParty" }
        })))
    }
    fn supported_models(&self) -> Promise<Result<Value>> {
        Promise::resolved(Ok(json!([])))
    }
    fn usage_experimental(&self, _skip_behaviors: bool) -> Promise<Result<Value>> {
        Promise::resolved(Ok(json!({ "rate_limits_available": false, "rate_limits": null })))
    }
}

// Fake child processes

/// A child that prints `output` and exits 0.
fn fake_child(output: String) -> Rc<ProviderChild> {
    let (stdout, stderr) = (Readable::manual(), Readable::manual());
    let (out, err) = (stdout.clone(), stderr.clone());
    let exited = rt::spawn(async move {
        tick().await;
        out.push(output);
        out.push_eof();
        err.push_eof();
        ChildExitReason::Exit { code: 0 }
    });
    let gone = exited.clone();
    Rc::new(ProviderChild {
        pid: Some(4242),
        stdin: Writable::null(),
        stdout,
        stderr,
        process: None,
        box_: None,
        exited,
        has_exited: Rc::new(|| false),
        exit_reason: Rc::new(|| None),
        kill: Rc::new(move |_| gone.clone()),
    })
}

// Harness

/// The first event of a type from `from` on.
fn find_event(events: &[Value], kind: &str, from: usize) -> Option<Value> {
    events.iter().skip(from).find(|event| event["type"] == kind).cloned()
}
fn types(events: &[Value]) -> Vec<&str> {
    events.iter().map(|event| event["type"].as_str().unwrap()).collect()
}

/// The history worker's stdout. `args` is its argv (`…, method, sessionId, JSON options`), so a test can see which session a call names and where
/// a `forkSession` cuts.
type HistoryStdout = Rc<dyn Fn(&str, &[String]) -> String>;

#[derive(Clone, Default)]
struct HarnessOptions {
    /// The registry finds no binary.
    no_binary: bool,
    /// `AdapterContext::idle_compaction_mode`, the setting the resume question reads.
    idle_compaction_mode: Option<Rc<dyn Fn(&AccountHome) -> IdleCompactionMode>>,
    version: Option<&'static str>,
    query_throws: bool,
    init_hangs: bool,
    history_stdout: Option<HistoryStdout>,
    context_usage: ContextUsage,
    /// The session handshake's `commands`; `null` is none.
    init_commands: Value,
    signal: Option<AbortSignal>,
    /// The directory an attachment id is a file of, for a test that needs the bytes read for real.
    attachments: Option<String>,
    /// The host's session-tool service (design 2026-10-14 §1); absent = none registered.
    session_tools: Option<Rc<dyn SessionToolsHost>>,
    /// `<appdir>/tmp` (a profile chat writes its launch files there); default `/tmp`.
    tmp_dir: Option<String>,
    /// The NODE_OPTIONS `build_env` adds (the plugins' preload); default none.
    node_options: Option<&'static str>,
}

/// The injected clock: 2026-09-21, moving with the timers' own.
struct TestClock(f64);
impl TestClock {
    fn ms(&self) -> i64 {
        date::utc(2026, 8, 21, 0, 0, 0, 0) + (monotonic_ms() - self.0) as i64
    }
}
impl Clock for TestClock {
    fn now(&self) -> Date {
        Date::from_ms(self.ms())
    }
    fn now_iso(&self) -> String {
        date::iso(self.ms())
    }
}

struct Harness {
    adapter: Rc<dyn AgentAdapter>,
    events: Rc<RefCell<Vec<Value>>>,
    listeners: Rc<RefCell<Vec<Deferred<()>>>>,
    peers: Rc<RefCell<Vec<Rc<ScriptedQuery>>>>,
    query_options: Rc<RefCell<Vec<Options>>>,
    first_peer: Promise<Rc<ScriptedQuery>>,
    /// Every `logger.debug` message, in order.
    debug: Rc<DebugLines>,
}

async fn make_harness(options: HarnessOptions) -> Harness {
    let events: Rc<RefCell<Vec<Value>>> = Rc::default();
    let listeners: Rc<RefCell<Vec<Deferred<()>>>> = Rc::default();
    let peers: Rc<RefCell<Vec<Rc<ScriptedQuery>>>> = Rc::default();
    let query_options: Rc<RefCell<Vec<Options>>> = Rc::default();
    let debug = Rc::new(DebugLines::default());
    let first_peer = Deferred::new();
    let first = first_peer.promise();

    let binary = (!options.no_binary).then(|| "/usr/local/bin/claude".to_owned());
    let attachments = options.attachments.clone().unwrap_or_else(|| "/attachments".to_owned());
    let node_options = options.node_options;
    let tmp_dir = options.tmp_dir.clone().unwrap_or_else(|| "/tmp".to_owned());
    let context = AdapterContext {
        logger: debug.clone(),
        clock: Rc::new(TestClock(monotonic_ms())),
        ids: counting_ids(),
        resolve_attachment_path: Rc::new(move |_, id| {
            let found = path::join(&[&attachments, id]);
            Box::pin(async move { Ok(found) })
        }),
        attachments_dir: Rc::new(|thread_id| format!("/appdir/threads/{thread_id}/attachments")),
        store_attachment: None,
        log_raw_frame: Rc::new(|_, _| {}),
        // As production builds it: only a managed (non-system) home is bound through CLAUDE_CONFIG_DIR; a system home's path is the user's own
        // HOME.
        build_env: Rc::new(move |input| {
            let mut env = vec![("PATH", "/usr/bin"), ("HOME", "/home/orq"), ("TMPDIR", "/tmp")];
            if input.home.kind != AccountHomeKind::System && !input.home.path.is_empty() {
                env.push(("CLAUDE_CONFIG_DIR", &input.home.path));
            }
            env.extend(node_options.map(|value| ("NODE_OPTIONS", value)));
            Ok(env.into_iter().map(|(name, value)| (name.to_owned(), value.to_owned())).collect())
        }),
        resolve_bin: Rc::new(move |_| {
            let binary = binary.clone();
            Box::pin(async move { Ok(binary) })
        }),
        session_path: Rc::new(|| "/usr/bin".to_owned()),
        tmp_dir: Rc::new(move || tmp_dir.clone()),
        leftover_work_path: None,
        signal: options.signal.clone().unwrap_or_else(AbortSignal::never),
        session_tools: options.session_tools.clone(),
        boxes: None,
        idle_compaction_mode: options.idle_compaction_mode.clone().map(|mode| -> Rc<dyn Fn(&AccountHome) -> _> {
            Rc::new(move |home: &AccountHome| {
                let mode = mode(home);
                async move { Ok(mode) }.boxed_local()
            })
        }),
        auto_compact_limits: None,
    };

    let (made, asked, spawning) = (peers.clone(), query_options.clone(), options.clone());
    let deps = ClaudeAdapterDeps {
        query: Rc::new(move |params| {
            asked.borrow_mut().push(params.options.clone());
            if params.options.persist_session == Some(false) {
                return Ok(Rc::new(ProbeQuery));
            }
            if options.query_throws {
                return Err(Error::new("spawn EACCES: the claude binary is not executable"));
            }
            let peer = ScriptedQuery::new(params, &options);
            made.borrow_mut().push(peer.clone());
            first_peer.resolve(peer.clone());
            Ok(Rc::new(PeerQuery(peer)))
        }),
        spawn: Rc::new(move |spawned| {
            if spawned.args.iter().any(|arg| arg == "--version") {
                return Ok(fake_child(format!("{} (Claude Code)", spawning.version.unwrap_or("2.1.210"))));
            }
            let method = spawned.args.iter().find(|arg| ["getSessionMessages", "forkSession"].contains(&arg.as_str()));
            let method = method.map_or("", String::as_str);
            Ok(fake_child(spawning.history_stdout.as_ref().map_or_else(|| "[]".to_owned(), |history| history(method, &spawned.args))))
        }),
        host_config_dir: Some("/host/.claude".to_owned()),
        node_path: rt::process::exec_path(),
    };

    let adapter = create_claude_adapter_with(context, deps).await.unwrap();
    let (stream, seen, heard) = (adapter.events(), events.clone(), listeners.clone());
    rt::spawn(async move {
        while let Some(event) = stream.next().await.unwrap() {
            seen.borrow_mut().push(json::to_value(&event));
            for listener in heard.take() {
                listener.resolve(());
            }
        }
    })
    .detach();
    Harness { adapter, events, listeners, peers, query_options, first_peer: first, debug }
}
async fn harness() -> Harness {
    make_harness(HarnessOptions::default()).await
}

impl Harness {
    /// `adapter.startSession(START)`; the peer it made.
    async fn start(&self) -> Rc<ScriptedQuery> {
        self.start_with(start()).await
    }
    async fn start_with(&self, input: StartSessionInput) -> Rc<ScriptedQuery> {
        self.adapter.start_session(input).await.unwrap();
        self.peers.borrow().last().unwrap().clone()
    }
    async fn initialized(&self) {
        let peer = self.first_peer.clone().await;
        peer.initialized.promise().await;
    }
    async fn send(&self, text: &str) -> SendTurnResult {
        self.adapter.send_turn(turn(text)).await.unwrap()
    }
    /// [`Self::send`], once the newest peer has the message.
    async fn turn(&self, text: &str) -> SendTurnResult {
        self.turn_with(turn(text)).await
    }
    async fn turn_with(&self, input: SendTurnInput) -> SendTurnResult {
        let peer = self.peers.borrow().last().unwrap().clone();
        let sent = self.adapter.send_turn(input).await.unwrap();
        peer.next_turn().await;
        sent
    }
    /// The first event of a type at or after index `after`, waited for.
    async fn wait_for_after(&self, kind: &str, after: usize) -> Value {
        let found = async {
            loop {
                if let Some(event) = find_event(&self.events.borrow(), kind, after) {
                    return event;
                }
                let listener = Deferred::new();
                let heard = listener.promise();
                self.listeners.borrow_mut().push(listener);
                heard.await;
            }
        };
        soon(kind, || types(&self.events.borrow()).join(", "), found).await
    }
    async fn wait_for(&self, kind: &str) -> Value {
        self.wait_for_after(kind, 0).await
    }
    fn event(&self, kind: &str) -> Option<Value> {
        find_event(&self.events.borrow(), kind, 0)
    }
    fn event_after(&self, kind: &str, after: usize) -> Option<Value> {
        find_event(&self.events.borrow(), kind, after)
    }
    /// Every event of a type.
    fn events_of(&self, kind: &str) -> Vec<Value> {
        self.events.borrow().iter().filter(|event| event["type"] == kind).cloned().collect()
    }
    fn count(&self, kind: &str) -> usize {
        self.events_of(kind).len()
    }
    /// `events.length`.
    fn seen(&self) -> usize {
        self.events.borrow().len()
    }
    fn has_session(&self) -> bool {
        self.adapter.has_session(THREAD)
    }
    /// The options of the last query that was not a probe.
    fn session_options(&self) -> Options {
        self.query_options.borrow().iter().rfind(|options| options.persist_session != Some(false)).unwrap().clone()
    }
    async fn approve(&self, request_id: &str, decision: ApprovalDecision, options: ApprovalResponseOptions) {
        self.adapter.respond_to_approval(THREAD, request_id, decision, options).await.unwrap();
    }
    async fn stop_session(&self) {
        self.adapter.stop_session(THREAD, StopSessionOptions::default()).await.unwrap();
    }
    /// Why a start is refused.
    async fn start_error(&self, input: StartSessionInput) -> String {
        self.adapter.start_session(input).await.unwrap_err().message().to_owned()
    }
    /// `afterEach`.
    async fn close(self) {
        self.adapter.stop_all().await.unwrap();
    }
}

/// Lets what is under way settle.
async fn drain() {
    after_microtasks(100).await;
}
/// Moves the clock, so a window expires without a real wait (§9).
async fn advance(ms: u64) {
    rt::time::advance(ms).await;
}

const THREAD: &str = "thread-1";

/// The `START` of every test.
fn start() -> StartSessionInput {
    StartSessionInput::new(THREAD, "/work/project", account_home("/homes/acc-1/home"), model("sonnet"), RuntimeMode::ApprovalRequired)
}
fn account_home(path: &str) -> AccountHome {
    AccountHome { kind: AccountHomeKind::Account, account_id: Some("acc-1".to_owned()), path: path.to_owned() }
}
fn model(model: &str) -> ModelSelection {
    ModelSelection { model: model.to_owned(), ..Default::default() }
}
fn turn(text: &str) -> SendTurnInput {
    SendTurnInput {
        thread_id: THREAD.to_owned(),
        input: text.to_owned(),
        attachments: vec![],
        model_selection: None,
        interaction_mode: InteractionMode::Default,
        continuation: None,
    }
}

fn system_init_of(session_id: &str) -> Value {
    json!({
        "type": "system",
        "subtype": "init",
        "model": "claude-sonnet-5",
        "permissionMode": "default",
        "cwd": "/work/project",
        "session_id": session_id,
        "tools": [],
        "mcp_servers": [],
        "slash_commands": [],
        "skills": [],
        "plugins": [],
        "apiKeySource": "none",
        "claude_code_version": "2.1.210",
        "output_style": "default",
        "uuid": "u-init"
    })
}
fn system_init() -> Value {
    system_init_of("sess-1")
}
fn success_result_of(session_id: &str) -> Value {
    json!({
        "type": "result",
        "subtype": "success",
        "is_error": false,
        "api_error_status": null,
        "duration_ms": 10,
        "duration_api_ms": 10,
        "num_turns": 1,
        "result": "done",
        "stop_reason": "end_turn",
        "session_id": session_id,
        "total_cost_usd": 0.01,
        "usage": { "input_tokens": 10, "output_tokens": 5 },
        "modelUsage": { "claude-sonnet-5": { "contextWindow": 200_000 } },
        "permission_denials": [],
        "terminal_reason": "completed",
        "uuid": "u-result"
    })
}
fn success_result() -> Value {
    success_result_of("sess-1")
}
fn user_row(uuid: &str, text: &str) -> Value {
    json!({ "type": "user", "uuid": uuid, "parent_tool_use_id": null, "message": { "role": "user", "content": [{ "type": "text", "text": text }] } })
}
fn assistant_row(uuid: &str) -> Value {
    json!({
        "type": "assistant",
        "uuid": uuid,
        "parent_tool_use_id": null,
        "message": { "role": "assistant", "content": [{ "type": "text", "text": "ok" }] }
    })
}
/// `{ ...base, ...fields }`.
fn with(mut base: Value, fields: Value) -> Value {
    json::spread(base.as_object_mut().unwrap(), &fields);
    base
}
fn str_of(value: &Value) -> &str {
    value.as_str().unwrap()
}

/// A project dir holding one real `review` skill, so a `$review` turn takes the dispatch branch (§4.6.8). The harness's own cwd does not exist, so
/// without it every turn here takes the plain branch.
fn project_with_review_skill() -> TempDir {
    let dir = temp_dir("orq-skill-");
    dir.write(".claude/skills/review/SKILL.md", REVIEW_SKILL);
    dir
}
const REVIEW_SKILL: &str = "---\ndescription: Review the change\n---\nReview it.\n";

// claude adapter — start failures

/// "refuses when the binary cannot be resolved"
#[rt::test(paused)]
async fn start_refuses_when_the_binary_cannot_be_resolved() {
    let h = make_harness(HarnessOptions { no_binary: true, ..Default::default() }).await;
    assert!(h.start_error(start()).await.contains("not installed"));
    assert!(!h.has_session());
    h.close().await;
}

/// "refuses a CLI below the minimum version, naming the version needed"
#[rt::test(paused)]
async fn start_refuses_a_cli_below_the_minimum_version() {
    let h = make_harness(HarnessOptions { version: Some("2.0.9"), ..Default::default() }).await;
    assert!(h.start_error(start()).await.contains("2.1.121 or newer"));
    assert_eq!(h.adapter.list_sessions(), []);
    h.close().await;
}

/// "a spawn failure settles as an errored exit, not a hang"
#[rt::test(paused)]
async fn a_spawn_failure_settles_as_an_errored_exit() {
    let h = make_harness(HarnessOptions { query_throws: true, ..Default::default() }).await;
    assert!(h.start_error(start()).await.contains("EACCES"));
    let exited = h.wait_for("session.exited").await;
    assert_eq!(exited["payload"]["exitKind"], "error");
    assert_eq!(exited["payload"]["recoverable"], false);
    assert!(h.event("runtime.error").is_some());
    assert!(!h.has_session());
    h.close().await;
}

/// "an expired handshake deadline kills the child instead of staying 'starting'"
#[rt::test(paused)]
async fn an_expired_handshake_deadline_kills_the_child() {
    let h = make_harness(HarnessOptions { init_hangs: true, ..Default::default() }).await;
    let starting = h.adapter.start_session(start());
    h.initialized().await;
    advance(30_000).await;
    let refused = starting.await.unwrap_err();
    assert!(refused.message().contains("timed out"), "{refused}");
    let exited = h.wait_for("session.exited").await;
    assert_eq!(exited["payload"]["exitKind"], "error");
    assert!(h.peers.borrow()[0].closed.get(), "the query must be closed on an expired deadline");
    assert!(!h.has_session());
    h.close().await;
}

// claude adapter — Agent Profile threads (spec 2026-10-18 §6.1)

struct PreparedProfile {
    root: TempDir,
    profile: HostThreadProfile,
}
impl PreparedProfile {
    fn harness_options(&self) -> HarnessOptions {
        HarnessOptions { tmp_dir: Some(self.root.join("appdir-tmp")), ..Default::default() }
    }
    fn start(&self) -> StartSessionInput {
        StartSessionInput { profile: Some(self.profile.clone()), ..start() }
    }
}
async fn prepared_profile() -> PreparedProfile {
    let root = temp_dir("orq-claude-profile-start-");
    let fixture = make_claude_profile_fixture(root.path(), FIXTURE_SETTINGS).await.unwrap();
    let prepared_dir = root.join("prepared/v-1");
    sync::mkdir(&prepared_dir, MkdirOptions { recursive: true, mode: 0o700 }).unwrap();
    let agent_section = ClaudePreparer.prepare(&fixture.context(&prepared_dir, &prepared_dir)).await.unwrap();
    let manifest = PreparedManifest {
        profile_id: "p1".to_owned(),
        revision: "3".to_owned(),
        account_key: "shared".to_owned(),
        prepared_at: "2026-10-18T00:00:00.000Z".to_owned(),
        fingerprint: None,
        agent_section,
        extra: Map::new(),
    };
    write_prepared_manifest(&prepared_dir, &manifest).await.unwrap();
    PreparedProfile { root, profile: HostThreadProfile { profile_id: "p1".to_owned(), revision: "3".to_owned(), prepared_dir } }
}

/// "a profile whose prepared dir cannot be read fails the start: no CLI, no session, never Global"
#[rt::test(paused)]
async fn an_unreadable_profile_fails_the_start() {
    let h = harness().await;
    let prepared_dir = "/nonexistent/prepared/v-1".to_owned();
    let profile = Some(HostThreadProfile { profile_id: "p1".to_owned(), revision: "3".to_owned(), prepared_dir });
    let refused = h.start_error(StartSessionInput { profile, ..start() }).await;
    assert!(re!("Agent Profile could not be loaded.*manifest is missing").test(&refused), "{refused}");
    assert!(!h.has_session());
    assert!(h.query_options.borrow().iter().all(|options| options.persist_session == Some(false)));
    h.close().await;
}

/// "launches from the prepared dir with its 0600 launch files, removed when the session ends"
#[rt::test(paused)]
async fn a_profile_launches_from_its_prepared_dir_with_private_launch_files() {
    let prepared = prepared_profile().await;
    let h = make_harness(prepared.harness_options()).await;
    h.start_with(prepared.start()).await;
    let options = h.session_options();
    assert_eq!(json::to_value(&options.setting_sources), json!(["project", "local"]));
    assert_eq!(options.strict_mcp_config, Some(true));
    assert_eq!(options.plugins.as_ref().unwrap().len(), 2);
    let Some(Skills::List(skills)) = &options.skills else { panic!("no list of skills") };
    assert!(skills.iter().any(|skill| skill == "workflow-authoring"));
    let settings_path = str_of(options.settings.as_ref().unwrap());
    assert_eq!(sync::stat(settings_path).unwrap().mode & 0o777, 0o600);
    let settings: Value = json::parse(&sync::read_file_to_string(settings_path).unwrap()).unwrap();
    assert_eq!(settings["autoMemoryEnabled"], false);
    assert_eq!(json::keys(settings["hooks"].as_object().unwrap()), ["PreToolUse", "Stop"]);
    let mcp_path = options.extra_args.as_ref().unwrap()["mcp-config"].as_ref().unwrap();
    assert_eq!(sync::stat(mcp_path).unwrap().mode & 0o777, 0o600);
    assert!(!json::stringify(&options.extra_args).contains(FIXTURE_SECRETS.env));

    h.stop_session().await;
    assert!(sync::stat(settings_path).is_err(), "the launch files go with the session");
    h.close().await;
}

/// "never dispatches one of the user's skills, which a profile chat does not load"
#[rt::test(paused)]
async fn a_profile_chat_never_dispatches_the_users_own_skills() {
    let prepared = prepared_profile().await;
    prepared.root.write("account-home/skills/review/SKILL.md", "---\ndescription: Review\n---\nReview it.\n");
    let h = make_harness(prepared.harness_options()).await;
    let peer = h.start_with(StartSessionInput { home: account_home(&prepared.root.join("account-home")), ..prepared.start() }).await;
    h.turn("please $review").await;
    assert_eq!(peer.last_text(0), "please $review");
    h.close().await;
}

/// "lists and dispatches its own plugins' skills as plugin:skill, never the account's installed plugins"
#[rt::test(paused)]
async fn a_profile_chat_lists_and_dispatches_its_own_plugins_skills() {
    let prepared = prepared_profile().await;
    let root = &prepared.root;
    root.write("account-cache/gplug/skills/gskill/SKILL.md", "---\ndescription: Global\n---\nx\n");
    let installed = json!({ "version": 2, "plugins": { "gplug@m": [{ "scope": "user", "installPath": root.join("account-cache/gplug") }] } });
    root.write("account-home/plugins/installed_plugins.json", json::stringify(&installed));
    root.write("account-home/settings.json", json::stringify(&json!({ "enabledPlugins": { "gplug@m": true } })));
    let h = make_harness(prepared.harness_options()).await;
    let peer = h.start_with(StartSessionInput { home: account_home(&root.join("account-home")), ..prepared.start() }).await;

    let catalog = json::to_value(&h.adapter.session_catalog(THREAD).await.unwrap().unwrap());
    let skills: Vec<_> = catalog["skills"].as_array().unwrap().iter().map(|skill| (str_of(&skill["name"]), str_of(&skill["scope"]))).collect();
    assert_eq!(skills, [("dev-kit:review", "plugin"), ("toolbox:lint", "plugin")]);

    h.turn("$toolbox:lint src").await;
    assert_eq!(peer.last_text(0), "/toolbox:lint src");
    h.close().await;
}

// claude adapter — turns

/// "starts, runs a turn and settles it"
#[rt::test(paused)]
async fn a_turn_starts_runs_and_settles() {
    let h = harness().await;
    let record = h.adapter.start_session(start()).await.unwrap();
    assert_eq!(record.status, ProviderSessionStatus::Ready);
    let peer = h.peers.borrow()[0].clone();

    let turn = h.turn("hello").await;
    // The turn id is stamped on the SDKUserMessage, so the native transcript id equals our turn id (§4.5): the whole basis of rollback.
    assert_eq!(peer.message(0)["uuid"], turn.turn_id);
    // The final content block is text, so a typed `/command` still expands.
    assert_eq!(peer.content(0).last().unwrap()["type"], "text");

    peer.emit(system_init());
    peer.emit(success_result());
    let completed = h.wait_for("turn.completed").await;
    assert_eq!(completed["payload"]["state"], "completed");
    assert_eq!(completed["turnId"], turn.turn_id);
    assert!(turn.resume_cursor.is_some());
    h.close().await;
}

/// "the host's NODE_OPTIONS reaches the CLI through the flag-tier env, after the settings files' own"
///
/// The SDK deletes NODE_OPTIONS from the child env, so `options.env` alone would lose the plugins' tsc preload; the flag-tier `env` replaces a
/// settings file's value, so that goes first.
#[rt::test(paused)]
async fn the_hosts_node_options_reach_the_cli_after_the_settings_files_own() {
    let root = temp_dir("orq-node-options-");
    root.write("home/settings.json", r#"{"env":{"NODE_OPTIONS":"--from-user"}}"#);
    root.write("project/.claude/settings.local.json", r#"{"env":{"NODE_OPTIONS":"--max-old-space-size=4096"}}"#);
    let h = make_harness(HarnessOptions { node_options: Some(r#"--require "/appdir/preload.cjs""#), ..Default::default() }).await;
    h.start_with(StartSessionInput { cwd: root.join("project"), home: account_home(&root.join("home")), ..start() }).await;
    assert_eq!(
        h.session_options().settings.unwrap()["env"],
        json!({ "NODE_OPTIONS": r#"--max-old-space-size=4096 --require "/appdir/preload.cjs""# })
    );
    h.close().await;
}

/// "a system-home thread finds its user-scope skills under the host user's ~/.claude"
///
/// A system home names no CLAUDE_CONFIG_DIR, and in production its `home.path` is the daemon user's home dir itself: the user-scope skills are
/// where the CLI looks, `~/.claude` of the host user, never `<home>/skills`. `os::homedir()` honours HOME (this thread's own), so a temp HOME
/// stands in for it.
#[rt::test(paused)]
async fn a_system_home_thread_finds_its_user_scope_skills() {
    let home = temp_dir("orq-system-home-");
    home.write(".claude/skills/review/SKILL.md", REVIEW_SKILL);
    rt::env::set("HOME", home.path());
    let h = harness().await;
    let system = AccountHome { kind: AccountHomeKind::System, account_id: None, path: home.path().to_owned() };
    let peer = h.start_with(StartSessionInput { home: system, ..start() }).await;
    h.turn("please $review").await;
    assert_eq!(peer.last_text(0), "/review", "the user-scope skill was found and dispatched");
    h.close().await;
}

fn spreadsheet() -> Vec<AttachmentRef> {
    vec![AttachmentRef::file("att-2", "q3.xlsx", None, 10)]
}

/// "under a skill dispatch, a path typed after the `$skill` mention is not repeated (§4.6.8)"
#[rt::test(paused)]
async fn a_path_typed_after_the_skill_mention_is_not_repeated() {
    let project = project_with_review_skill();
    let h = harness().await;
    let peer = h.start_with(StartSessionInput { cwd: project.path().to_owned(), ..start() }).await;
    h.turn_with(SendTurnInput { attachments: spreadsheet(), ..turn("please $review /attachments/att-2") }).await;
    // Dispatched: `$review` became the last block, untouched.
    assert_eq!(peer.last_text(0), "/review /attachments/att-2");
    let content = peer.content(0);
    assert!(
        content.iter().all(|block| !block["text"].as_str().unwrap_or("").contains("Attached files:")),
        "the path after the mention already names the file: {content:?}"
    );
    h.close().await;
}

/// "under a skill dispatch, the block rides the LEADING text and the command block stays last and untouched (§4.5)"
#[rt::test(paused)]
async fn the_attachment_block_rides_the_leading_text_of_a_skill_dispatch() {
    let project = project_with_review_skill();
    let h = harness().await;
    let peer = h.start_with(StartSessionInput { cwd: project.path().to_owned(), ..start() }).await;
    h.turn_with(SendTurnInput { attachments: spreadsheet(), ..turn("please $review") }).await;
    assert_eq!(
        peer.content(0),
        [
            json!({ "type": "text", "text": "please\n\nAttached files:\n- q3.xlsx: /attachments/att-2" }),
            json!({ "type": "text", "text": "/review" })
        ]
    );
    peer.emit(system_init());
    peer.emit(success_result());
    h.wait_for("turn.completed").await;

    // No prose before the mention: the leading block is created for the lines.
    h.turn_with(SendTurnInput { attachments: spreadsheet(), ..turn("$review") }).await;
    assert_eq!(
        peer.content(1),
        [json!({ "type": "text", "text": "Attached files:\n- q3.xlsx: /attachments/att-2" }), json!({ "type": "text", "text": "/review" })]
    );
    h.close().await;
}

/// "steering reuses the active turn rather than opening a second one"
#[rt::test(paused)]
async fn steering_reuses_the_active_turn() {
    let h = harness().await;
    let peer = h.start().await;
    let first = h.turn("do the thing").await;
    let second = h.turn("actually, wait").await;
    assert_eq!(second.turn_id, first.turn_id, "a steer is not a second turn");
    drain().await;
    assert_eq!(h.count("turn.started"), 1);
    // The steer rides the same prompt queue, with no uuid of its own.
    assert_eq!(peer.received.borrow().len(), 2);
    assert_eq!(peer.message(1).get("uuid"), None);
    h.close().await;
}

/// "plan mode is per turn and restores the session's base mode"
#[rt::test(paused)]
async fn plan_mode_is_per_turn_and_restores_the_base_mode() {
    let h = harness().await;
    let peer = h.start().await;
    h.turn_with(SendTurnInput { interaction_mode: InteractionMode::Plan, ..turn("plan it") }).await;
    peer.emit(success_result());
    h.wait_for("turn.completed").await;
    h.turn("now do it").await;
    assert_eq!(peer.calls_of("setPermissionMode"), ["plan", "default"]);
    h.close().await;
}

/// "refuses a promptless continuation — Claude does not declare the capability"
#[rt::test(paused)]
async fn a_promptless_continuation_is_refused() {
    let h = harness().await;
    h.start().await;
    let refused = h.adapter.send_turn(SendTurnInput { continuation: Some(true), ..turn("   ") }).await.unwrap_err();
    assert!(refused.message().contains("without a prompt"), "{refused}");
    assert_eq!(h.adapter.capabilities().promptless_turn_continuation, None);
    h.close().await;
}

/// "compaction is the /compact turn and resolves when it settles"
#[rt::test(paused)]
async fn compaction_is_the_compact_turn_and_resolves_when_it_settles() {
    let h = harness().await;
    let peer = h.start().await;
    let compaction = h.adapter.compact(THREAD);
    peer.next_turn().await;
    assert_eq!(peer.last_text(0), "/compact");
    peer.emit(json!({
        "type": "system",
        "subtype": "compact_boundary",
        "compact_metadata": { "trigger": "manual", "pre_tokens": 34995, "post_tokens": 873 },
        "session_id": "sess-1",
        "uuid": "u-compact"
    }));
    drain().await;
    assert!(!compaction.is_settled());
    peer.emit(success_result());
    soon("the compaction", String::new, compaction).await.unwrap();
    h.wait_for("thread.state.changed").await;
    assert_eq!(json::to_value(&h.adapter.capabilities().compaction)["type"], "slash-command");
    h.close().await;
}

// claude adapter — attachment delivery (§4.1)

fn png() -> AttachmentRef {
    AttachmentRef::image("img-1", "shot.png", "image/png", 4)
}
fn block_types(content: &[Value]) -> Vec<&str> {
    content.iter().map(|block| str_of(&block["type"])).collect()
}

/// "sends large image batches by path once the inline byte budget is full"
#[rt::test(paused)]
async fn large_image_batches_go_by_path_once_the_inline_budget_is_full() {
    let dir = temp_dir("claude-attach-");
    dir.write("img-1", "test");
    let h = make_harness(HarnessOptions { attachments: Some(dir.path().to_owned()), ..Default::default() }).await;
    let peer = h.start().await;
    let large = |id| AttachmentRef::image(id, "shot.png", "image/png", 6 * 1024 * 1024);
    let small = AttachmentRef::image("small", "shot.png", "image/png", 4);
    h.turn_with(SendTurnInput { attachments: vec![large("img-1"), large("img-1"), large("img-1"), large("last"), small], ..turn("compare") }).await;
    assert_eq!(block_types(&peer.content(0)), ["image", "image", "image", "text"]);
    let text = peer.last_text(0);
    assert!(text.contains(&format!("[Image #4] shot.png: {}", dir.join("last"))), "{text}");
    assert!(text.contains(&format!("[Image #5] shot.png: {}", dir.join("small"))), "{text}");
    h.close().await;
}

/// "uses the path when one image would exceed Claude's encoded size limit"
#[rt::test(paused)]
async fn an_image_over_the_encoded_size_limit_goes_by_path() {
    let h = make_harness(HarnessOptions { attachments: Some("/work".to_owned()), ..Default::default() }).await;
    let peer = h.start().await;
    let large = AttachmentRef::image("large.png", "shot.png", "image/png", 8 * 1024 * 1024);
    h.turn_with(SendTurnInput { attachments: vec![large], ..turn("review") }).await;
    assert!(peer.last_text(0).contains("[Image #1] shot.png: /work/large.png"));
    h.close().await;
}

/// "puts the image blocks first and the path block inside the LAST text block"
#[rt::test(paused)]
async fn image_blocks_come_first_and_the_paths_in_the_last_text_block() {
    let dir = temp_dir("claude-attach-");
    dir.write("img-1", [0x89, 0x50, 0x4e, 0x47]);
    let h = make_harness(HarnessOptions { attachments: Some(dir.path().to_owned()), ..Default::default() }).await;
    let peer = h.start().await;
    let pdf = AttachmentRef::file("doc-1", "report.pdf", Some("application/pdf".into()), 4);
    let bmp = AttachmentRef::image("img-2", "diagram.bmp", "image/bmp", 4);
    h.turn_with(SendTurnInput { attachments: vec![png(), pdf, bmp], ..turn("/review src") }).await;
    assert_eq!(block_types(&peer.content(0)), ["image", "text"], "the text block stays LAST, so the typed /command still expands");
    assert_eq!(
        peer.last_text(0),
        format!("/review src\n\nAttached files:\n- report.pdf: {}\n- [Image #2] diagram.bmp: {}", dir.join("doc-1"), dir.join("img-2"))
    );
    h.close().await;
}

// claude adapter — approvals

fn full_access() -> StartSessionInput {
    StartSessionInput { runtime_mode: RuntimeMode::FullAccess, ..start() }
}

/// "09: ExitPlanMode preserves the captured plan and denies the SDK gate, even in full access"
#[rt::test(paused)]
async fn exit_plan_mode_preserves_the_plan_and_denies_the_gate() {
    let captured = read_claude_fixture("09-plan-mode-exitplanmode-denied.ndjson")
        .into_iter()
        .find(|line| line.kind == FixtureLineKind::CanUseTool && line.data["toolName"] == "ExitPlanMode")
        .unwrap()
        .data;
    let h = harness().await;
    let peer = h.start_with(full_access()).await;
    h.turn_with(SendTurnInput { interaction_mode: InteractionMode::Plan, ..turn("plan the change") }).await;
    let options = asked(str_of(&captured["options"]["toolUseID"]), str_of(&captured["options"]["requestId"]));

    let decision = peer.ask("ExitPlanMode", captured["input"].clone(), options.clone());
    let decision = decision.behavior().await;
    peer.ask("ExitPlanMode", captured["input"].clone(), options).json().await;
    drain().await;

    assert_eq!(decision, "deny");
    let plans = h.events_of("turn.proposed.completed");
    assert_eq!(plans.len(), 1);
    assert_eq!(str_of(&plans[0]["payload"]["planMarkdown"]).trim(), str_of(&captured["input"]["plan"]).trim());
    assert_eq!(plans[0]["payload"]["planFilePath"], captured["input"]["planFilePath"]);
    assert!(h.event("request.opened").is_none());
    h.close().await;
}

/// "full access allows a tool callback without opening an approval card"
#[rt::test(paused)]
async fn full_access_allows_a_tool_without_a_card() {
    let h = harness().await;
    let peer = h.start_with(full_access()).await;
    drain().await;
    let before = h.seen();
    let input = json!({ "command": "rm -f x" });
    let decision = peer.ask("Bash", input.clone(), asked("toolu_1", "req-full-access"));
    drain().await;
    assert_eq!(h.events.borrow()[before..], [] as [Value; 0]);
    assert_eq!(decision.json().await, json!({ "behavior": "allow", "updatedInput": input }));
    h.close().await;
}

struct OpenApproval {
    h: Harness,
    peer: Rc<ScriptedQuery>,
    decision: Decision,
    request_id: String,
}
async fn open_approval() -> OpenApproval {
    let h = harness().await;
    let peer = h.start().await;
    h.turn("remove the file").await;
    let suggestion = json!({
        "type": "addRules",
        "rules": [{ "toolName": "Bash", "ruleContent": "rm -f x" }],
        "behavior": "allow",
        "destination": "localSettings"
    });
    let options = CanUseToolOptions {
        description: Some("Remove x".to_owned()),
        suggestions: Some(vec![json::from_value(suggestion).unwrap()]),
        ..asked("toolu_1", "req-abc")
    };
    let decision = peer.ask("Bash", json!({ "command": "rm -f x" }), options);
    let request_id = str_of(&h.wait_for("request.opened").await["requestId"]).to_owned();
    OpenApproval { h, peer, decision, request_id }
}

/// "keys the card on the SDK's own request id and uses its description"
#[rt::test(paused)]
async fn the_card_is_keyed_on_the_sdks_request_id_and_uses_its_description() {
    let OpenApproval { h, decision, request_id, .. } = open_approval().await;
    assert_eq!(request_id, "req-abc");
    let opened = h.event("request.opened").unwrap();
    assert_eq!(opened.get("agentId"), None, "a parent approval stays on the parent's thread");
    assert_eq!(opened["payload"].get("requestingAgentId"), None);
    assert_eq!(opened["payload"]["detail"], "Remove x");
    assert_eq!(opened["payload"]["dismissible"], false);
    h.approve(&request_id, ApprovalDecision::Accept, Default::default()).await;
    assert_eq!(decision.json().await, json!({ "behavior": "allow", "updatedInput": { "command": "rm -f x" } }));
    h.close().await;
}

/// "says why Claude asked, and offers no standing grant where the CLI forbids one"
#[rt::test(paused)]
async fn the_card_says_why_claude_asked_and_offers_no_forbidden_grant() {
    let h = harness().await;
    let peer = h.start().await;
    h.turn("remove the file").await;
    let options = CanUseToolOptions {
        description: Some("Remove the build directory".to_owned()),
        decision_reason: Some("\u{1b}[1mPermission rule Bash(rm:*) requires approval\u{1b}[22m ".to_owned()),
        suppress_always_allow_rule: Some(true),
        ..asked("toolu_reason", "req-reason")
    };
    let decision = peer.ask("Bash", json!({ "command": "rm -rf build" }), options);
    let opened = h.wait_for("request.opened").await;
    assert_eq!(opened["payload"]["reason"], "Permission rule Bash(rm:*) requires approval");
    assert_eq!(
        opened["payload"]["options"],
        json!([{ "decision": "decline", "label": "Decline" }, { "decision": "accept", "label": "Approve" }])
    );
    h.approve(str_of(&opened["requestId"]), ApprovalDecision::Accept, Default::default()).await;
    assert_eq!(decision.behavior().await, "allow");
    h.close().await;
}

/// "omits a reason Claude did not give, or one that only repeats the detail"
#[rt::test(paused)]
async fn the_card_omits_a_missing_reason_or_one_that_repeats_the_detail() {
    for reason in [None, Some("  "), Some("Remove x")] {
        let h = harness().await;
        let peer = h.start().await;
        h.turn("remove the file").await;
        let options = CanUseToolOptions {
            description: Some("Remove x".to_owned()),
            decision_reason: reason.map(str::to_owned),
            ..asked("toolu_1", "req-1")
        };
        let _asking = peer.ask("Bash", json!({ "command": "rm -f x" }), options);
        let opened = h.wait_for("request.opened").await;
        assert_eq!(opened["payload"].get("reason"), None, "reason {reason:?}");
        assert_eq!(opened["payload"].get("options"), None);
        h.stop_session().await;
        h.close().await;
    }
}

/// "a subagent's request says whose it is, and its decline carries the user's own words"
#[rt::test(paused)]
async fn a_subagents_request_says_whose_it_is_and_its_decline_carries_the_users_words() {
    let h = harness().await;
    let peer = h.start().await;
    h.turn("review the repo").await;
    let options = CanUseToolOptions { agent_id: Some("agent-explore-1".to_owned()), ..asked("toolu_sub", "req-sub") };
    let decision = peer.ask("Bash", json!({ "command": "rm -rf fixtures" }), options);
    let opened = h.wait_for("request.opened").await;
    assert_eq!(opened["payload"]["requestingAgentId"], "agent-explore-1");
    assert_eq!(opened.get("agentId"), None, "the card stays the parent's");
    let words = ApprovalResponseOptions { redirect: Some(true), feedback: Some("  keep the fixtures, delete only build/  ".to_owned()) };
    h.approve(str_of(&opened["requestId"]), ApprovalDecision::Decline, words).await;
    assert_eq!(decision.json().await, json!({ "behavior": "deny", "message": "keep the fixtures, delete only build/" }));
    h.close().await;
}

/// "a redirecting decline denies with the redirect message, a plain one with the decline"
#[rt::test(paused)]
async fn a_redirecting_decline_denies_with_the_redirect_message() {
    let OpenApproval { h, decision, request_id, .. } = open_approval().await;
    h.approve(&request_id, ApprovalDecision::Decline, ApprovalResponseOptions { redirect: Some(true), feedback: None }).await;
    assert_eq!(decision.json().await, json!({ "behavior": "deny", "message": APPROVAL_REDIRECT_MESSAGE }));
    let resolved = h.wait_for("request.resolved").await;
    assert_eq!(resolved["payload"]["decision"], "decline");
    assert_eq!(resolved["payload"].get("withdrawn"), None, "the user answered it");
    h.close().await;

    let OpenApproval { h, decision, request_id, .. } = open_approval().await;
    h.approve(&request_id, ApprovalDecision::Decline, Default::default()).await;
    assert_eq!(decision.json().await, json!({ "behavior": "deny", "message": "User declined tool execution." }));
    h.close().await;
}

/// "a redelivered request does not open a second card"
#[rt::test(paused)]
async fn a_redelivered_request_does_not_open_a_second_card() {
    let OpenApproval { h, peer, decision, request_id } = open_approval().await;
    let second = peer.ask("Bash", json!({ "command": "rm -f x" }), asked("toolu_1", "req-abc"));
    drain().await;
    assert_eq!(h.count("request.opened"), 1);
    h.approve(&request_id, ApprovalDecision::Decline, Default::default()).await;
    assert_eq!(decision.behavior().await, "deny");
    assert_eq!(second.behavior().await, "deny");
    h.close().await;
}

/// "a stop settles the open request as cancel BEFORE it closes the query"
#[rt::test(paused)]
async fn a_stop_settles_the_open_request_before_it_closes_the_query() {
    let OpenApproval { h, peer, decision, .. } = open_approval().await;
    let before = h.seen();
    h.stop_session().await;
    drain().await;
    let events = h.events.borrow()[before..].to_vec();
    let tail = types(&events);
    let at = |kind: &str| tail.iter().position(|seen| *seen == kind).unwrap_or_else(|| panic!("no {kind} in {}", tail.join(", ")));
    assert!(at("session.exited") > at("request.resolved"), "session.exited must be the last word");
    let resolved = find_event(&events, "request.resolved", 0).unwrap();
    assert_eq!(resolved["payload"], json!({ "requestType": "command_execution_approval", "decision": "cancel", "withdrawn": true }));
    assert_eq!(tail.iter().filter(|kind| **kind == "request.resolved").count(), 1);
    // The provider's callback is unparked rather than left awaiting forever.
    assert_eq!(decision.behavior().await, "deny");
    assert!(peer.closed.get());
    // And the turn never outlives its process.
    assert!(at("turn.completed") < at("session.exited"));
    h.close().await;
}

/// "an interrupt settles the pending request before the interrupt RPC"
#[rt::test(paused)]
async fn an_interrupt_settles_the_pending_request_first() {
    let OpenApproval { h, peer, .. } = open_approval().await;
    let before = h.seen();
    let interrupt = h.adapter.interrupt_turn(THREAD, None);
    drain().await;
    assert!(h.event_after("request.resolved", before).is_some(), "the card is cancelled first: an open prompt would deadlock Stop");
    assert_eq!(peer.calls_of("interrupt").len(), 1);

    // The receipt was empty, so the session survives once the turn settles.
    peer.emit(success_result());
    soon("the interrupt", String::new, interrupt).await.unwrap();
    assert!(h.has_session());
    h.close().await;
}

/// "a non-empty interrupt receipt escalates to closing the query"
#[rt::test(paused)]
async fn a_non_empty_interrupt_receipt_escalates_to_closing_the_query() {
    let OpenApproval { h, peer, .. } = open_approval().await;
    peer.interrupt_receipt.borrow_mut().still_queued = vec!["queued-uuid".to_owned()];
    let interrupted = h.adapter.interrupt_turn(THREAD, None);
    drain().await;
    assert!(peer.closed.get(), "Stop means stop: queued work escalates to a process kill");
    interrupted.await.unwrap();
    assert!(!h.has_session());
    h.close().await;
}

/// "an interrupt for a turn that is no longer active is a no-op"
#[rt::test(paused)]
async fn an_interrupt_for_an_inactive_turn_is_a_no_op() {
    let h = harness().await;
    let peer = h.start().await;
    h.turn("go").await;
    let interrupted = h.adapter.interrupt_turn(THREAD, Some("some-other-turn"));
    drain().await;
    assert_eq!(peer.calls_of("interrupt").len(), 0);
    assert!(h.has_session());
    interrupted.await.unwrap();
    h.close().await;
}

// claude adapter — stopping one task

/// "sends the stop_task control for that task alone, and the session lives on"
#[rt::test(paused)]
async fn stopping_a_task_sends_its_control_alone() {
    let h = harness().await;
    let peer = h.start().await;
    h.turn("go").await;
    let before = peer.calls.borrow().len();
    h.adapter.stop_task(THREAD, "wvg2ao9ra").await.unwrap();
    assert_eq!(peer.calls.borrow()[before..], [("stopTask", json!("wvg2ao9ra"))], "no interrupt, no close: the turn and the other tasks keep running");
    assert!(h.has_session());
    h.close().await;
}

/// "rejects stopping a task without a live session"
#[rt::test(paused)]
async fn stopping_a_task_without_a_live_session_is_refused() {
    let h = harness().await;
    let refused = h.adapter.stop_task(THREAD, "wvg2ao9ra").await.unwrap_err();
    assert!(refused.message().contains("No live Claude session"), "{refused}");
    h.close().await;
}

// claude adapter — stopped subagents stay resumable (spec 2026-11-14 §2)

const STOPPED_SESSION: &str = "0a8aa749-8f08-45c1-bdc3-61483e589092";
fn subagent_meta() -> Value {
    json!({
        "agentType": "general-purpose",
        "isBuiltIn": true,
        "description": "spike sleeper",
        "toolUseId": "toolu_01",
        "spawnDepth": 1,
        "stoppedByUser": true,
        "pickedEffortModel": "claude-haiku-5-5"
    })
}
fn subagents_dir(home: &TempDir) -> String {
    home.join(&format!("projects/-work-project/{STOPPED_SESSION}/subagents"))
}
/// An account home holding the session's transcript, and its `subagents/` files when given.
fn home_with_subagents(files: &[(&str, &str)]) -> TempDir {
    let home = temp_dir("orq-claude-stop-");
    home.write(&format!("projects/-work-project/{STOPPED_SESSION}.jsonl"), "");
    for (name, text) in files {
        let path = home.write(&format!("projects/-work-project/{STOPPED_SESSION}/subagents/{name}"), text);
        sync::chmod(&path, 0o640).unwrap();
    }
    home
}
fn resuming_start(home: &TempDir) -> StartSessionInput {
    let resume_cursor = Some(resume_cursor_for(AgentAdapterId::Claude, THREAD, STOPPED_SESSION));
    StartSessionInput { home: account_home(home.path()), resume_cursor, ..start() }
}
fn stop_mark_warnings(h: &Harness) -> Vec<String> {
    let warnings = h.events_of("runtime.warning").into_iter().map(|event| str_of(&event["payload"]["message"]).to_owned());
    warnings.filter(|message| message.contains("stop mark")).collect()
}

/// "a start that resumes removes stoppedByUser from the session's subagent meta files, and only that key"
#[rt::test(paused)]
async fn a_resuming_start_removes_only_the_stop_mark_of_the_subagents() {
    let mut kept = subagent_meta();
    kept.as_object_mut().unwrap().shift_remove("stoppedByUser");
    let never_stopped = json::stringify(&with(kept.clone(), json!({ "description": "never stopped" })));
    let (stopped, other) = ("agent-a43ea987758c0b23e.meta.json", "agent-b11ea987758c0b23e.meta.json");
    let home = home_with_subagents(&[(stopped, &json::stringify(&subagent_meta())), (other, &never_stopped)]);
    let dir = subagents_dir(&home);
    let untouched = path::join(&[&dir, other]);
    let before = sync::stat(&untouched).unwrap();
    let h = harness().await;
    h.start_with(resuming_start(&home)).await;

    assert_eq!(h.query_options.borrow().last().unwrap().resume.as_deref(), Some(STOPPED_SESSION));
    let cleared = path::join(&[&dir, stopped]);
    assert_eq!(sync::read_file_to_string(&cleared).unwrap(), json::stringify(&kept), "every other key kept, in order");
    assert_eq!(sync::stat(&cleared).unwrap().mode & 0o777, 0o640, "the file keeps its mode");
    assert_eq!(sync::stat(&untouched).unwrap().mtime_ms(), before.mtime_ms(), "a file without the mark is not rewritten");
    let mut files = sync::readdir(&dir).unwrap();
    files.sort();
    assert_eq!(files, [stopped, other]);
    drain().await;
    assert_eq!(stop_mark_warnings(&h), [] as [&str; 0]);
    h.close().await;
}

/// "a meta file it cannot parse is left untouched and named in a warning; a session with no subagents starts as usual"
#[rt::test(paused)]
async fn an_unreadable_subagent_meta_file_is_left_and_named_in_a_warning() {
    let broken = r#"{"agentType":"general-purpose","stoppedByUser":tru"#;
    let name = "agent-c22ea987758c0b23e.meta.json";
    let home = home_with_subagents(&[(name, broken)]);
    let h = harness().await;
    h.start_with(resuming_start(&home)).await;
    drain().await;
    let warnings = stop_mark_warnings(&h);
    assert_eq!(warnings.len(), 1, "one warning row");
    assert!(warnings[0].contains(name), "{warnings:?}");
    assert_eq!(sync::read_file_to_string(&path::join(&[&subagents_dir(&home), name])).unwrap(), broken);
    h.close().await;

    let bare = home_with_subagents(&[]);
    let h = harness().await;
    h.start_with(resuming_start(&bare)).await;
    assert!(h.has_session());
    drain().await;
    assert_eq!(stop_mark_warnings(&h), [] as [&str; 0]);
    h.close().await;
}

fn task_started(task_id: &str, task_type: &str) -> Value {
    json!({
        "type": "system",
        "subtype": "task_started",
        "task_id": task_id,
        "description": task_id,
        "task_type": task_type,
        "session_id": "sess-1",
        "uuid": format!("u-start-{task_id}")
    })
}
fn task_ended(task_id: &str, status: &str) -> Value {
    json!({
        "type": "system",
        "subtype": "task_notification",
        "task_id": task_id,
        "status": status,
        "summary": status,
        "output_file": "",
        "session_id": "sess-1",
        "uuid": format!("u-note-{task_id}")
    })
}

/// "a per-task stop of a subagent asks for a restart once nothing runs; a shell's stop never does"
#[rt::test(paused)]
async fn a_subagents_stop_asks_for_a_restart_once_nothing_runs() {
    let h = harness().await;
    let peer = h.start().await;
    let wants = || h.adapter.wants_session_restart(THREAD);

    // A shell's stop: its mark means nothing, so nothing asks for a restart.
    h.turn("run a shell").await;
    peer.emit(task_started("bgrthugru", "local_bash"));
    h.wait_for("task.started").await;
    h.adapter.stop_task(THREAD, "bgrthugru").await.unwrap();
    peer.emit(task_ended("bgrthugru", "stopped"));
    h.wait_for("task.completed").await;
    let seen = h.seen();
    peer.emit(success_result());
    h.wait_for_after("turn.completed", seen).await;
    assert!(!wants(), "a stopped shell never restarts the CLI");

    // A subagent's stop, while a turn and a shell still run: the ask waits for both.
    let seen = h.seen();
    h.turn("run a subagent and a shell").await;
    peer.emit(task_started("a43ea987758c0b23e", "local_agent"));
    peer.emit(task_started("bgrtother", "local_bash"));
    h.wait_for_after("task.started", seen).await;
    h.adapter.stop_task(THREAD, "a43ea987758c0b23e").await.unwrap();
    assert!(!wants(), "the turn still runs");
    peer.emit(task_ended("a43ea987758c0b23e", "stopped"));
    h.wait_for_after("task.completed", seen).await;
    let seen = h.seen();
    peer.emit(success_result());
    h.wait_for_after("turn.completed", seen).await;
    assert!(!wants(), "the shell still runs: a restart would kill it");
    let seen = h.seen();
    peer.emit(task_ended("bgrtother", "completed"));
    h.wait_for_after("task.completed", seen).await;
    assert!(wants(), "nothing runs: the next send restarts the CLI first");
    h.close().await;
}

// claude adapter — the session's own catalog (Agent Profiles composer)

/// "answers the commands the session's handshake reported, not the probe's; null without a live session"
#[rt::test(paused)]
async fn the_session_catalog_is_the_handshakes_not_the_probes() {
    let init_commands = json!([
        { "name": "profile-skill", "description": "From the profile's plugin", "argumentHint": "<file>" },
        { "name": "init", "description": "Initialize" }
    ]);
    let h = make_harness(HarnessOptions { init_commands, ..Default::default() }).await;
    assert_eq!(h.adapter.session_catalog(THREAD).await.unwrap(), None, "no session yet");
    h.start().await;
    let catalog = json::to_value(&h.adapter.session_catalog(THREAD).await.unwrap().unwrap());
    let commands = catalog["slashCommands"].as_array().unwrap();
    // Never the probe's Global list, which has `review`.
    assert_eq!(commands.iter().map(|command| str_of(&command["name"])).collect::<Vec<_>>(), ["profile-skill", "init", "compact"]);
    assert_eq!(commands[0], json!({ "name": "profile-skill", "description": "From the profile's plugin", "input": { "hint": "<file>" } }));
    assert_eq!(catalog["skills"], json!([]));
    h.close().await;
}

// claude adapter — questions

fn answers(question: &str, answer: &str) -> Map<String, Value> {
    [(question.to_owned(), json!(answer))].into_iter().collect()
}

/// "an option's preview reaches the card, and the chosen one rides back as an annotation"
#[rt::test(paused)]
async fn an_options_preview_reaches_the_card_and_rides_back() {
    let h = harness().await;
    let peer = h.start().await;
    h.turn("ask me with previews").await;
    let preview = "```ts\nexport const a = 1;\n```";
    let question = json!({
        "question": "Which style?",
        "header": "Style",
        "options": [{ "label": "Const", "description": "", "preview": preview }, { "label": "Let", "description": "" }],
        "multiSelect": false
    });
    let reply = peer.ask("AskUserQuestion", json!({ "questions": [question] }), asked("toolu_p", "req-p"));
    let requested = h.wait_for("user-input.requested").await;
    let shown = &requested["payload"]["questions"][0];
    assert_eq!(shown["id"], "Which style?");
    assert_eq!(
        shown["options"],
        json!([{ "label": "Const", "description": "", "preview": preview, "previewFormat": "markdown" }, { "label": "Let", "description": "" }])
    );

    h.adapter.respond_to_user_input(THREAD, "req-p", answers("Which style?", "Const"), Default::default()).await.unwrap();
    let result = reply.json().await;
    assert_eq!(result["behavior"], "allow");
    assert_eq!(result["updatedInput"]["answers"], json!({ "Which style?": "Const" }));
    assert_eq!(result["updatedInput"]["annotations"], json!({ "Which style?": { "preview": preview } }));
    h.wait_for("user-input.resolved").await;
    h.close().await;
}

// claude adapter — a card nobody answered is withdrawn (final fix wave)
//
// The session's own teardown settled a parked card as `cancel` / `{}`, which ingestion writes as "Approval resolved" / "User input submitted",
// saying someone answered. Nobody did: its row is marked `withdrawn`, so it reads as the host's own "Request cancelled" / "Question cancelled".
// Once.

struct Parked {
    h: Harness,
    reply: Decision,
    abort: AbortController,
}
async fn parked(tool: &str) -> Parked {
    let h = harness().await;
    let peer = h.start().await;
    h.turn("go").await;
    let abort = AbortController::new();
    let (input, opened) = match tool {
        "Bash" => (json!({ "command": "rm -f x" }), "request.opened"),
        _ => {
            let options = json!([{ "label": "a.txt", "description": "" }]);
            let question = json!({ "question": "Which file?", "header": "Choice", "options": options, "multiSelect": false });
            (json!({ "questions": [question] }), "user-input.requested")
        }
    };
    let reply = peer.ask(tool, input, CanUseToolOptions { signal: abort.signal(), ..asked("toolu_1", "req-1") });
    h.wait_for(opened).await;
    Parked { h, reply, abort }
}
/// The payloads of what resolved the parked card.
fn resolutions(h: &Harness) -> Vec<Value> {
    let events = h.events.borrow();
    let resolved = events.iter().filter(|event| ["request.resolved", "user-input.resolved"].contains(&str_of(&event["type"])));
    resolved.filter(|event| event["requestId"] == "req-1").map(|event| event["payload"].clone()).collect()
}

/// "a stop settles an open question once, withdrawn"
#[rt::test(paused)]
async fn a_stop_settles_an_open_question_once_withdrawn() {
    let Parked { h, reply, .. } = parked("AskUserQuestion").await;
    h.stop_session().await;
    drain().await;
    assert_eq!(resolutions(&h), [json!({ "answers": {}, "withdrawn": true })]);
    assert_eq!(reply.behavior().await, "deny");
    h.close().await;
}

/// "the CLI aborting a pending request withdraws it once"
#[rt::test(paused)]
async fn the_cli_aborting_a_request_withdraws_it_once() {
    let Parked { h, abort, reply: _reply } = parked("Bash").await;
    abort.abort();
    drain().await;
    let rows = resolutions(&h);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["withdrawn"], true);
    h.close().await;
}

/// "the user's own decision is never withdrawn"
#[rt::test(paused)]
async fn the_users_own_decision_is_never_withdrawn() {
    let Parked { h, reply: _reply, .. } = parked("Bash").await;
    h.approve("req-1", ApprovalDecision::Cancel, Default::default()).await;
    drain().await;
    assert_eq!(resolutions(&h), [json!({ "requestType": "command_execution_approval", "decision": "cancel" })]);
    h.close().await;
}

// claude adapter — death and recovery

/// "a stream that ends mid-turn settles the turn and closes live tasks first"
#[rt::test(paused)]
async fn a_stream_that_ends_mid_turn_settles_the_turn_and_its_tasks_first() {
    let h = harness().await;
    let peer = h.start().await;
    h.turn("run a subagent").await;
    peer.emit(task_started("task-1", "local_agent"));
    h.wait_for("task.started").await;

    let before = h.seen();
    peer.end_stream();
    h.wait_for_after("session.exited", before).await;
    let events = h.events.borrow()[before..].to_vec();
    let at = |kind: &str| types(&events).iter().position(|seen| *seen == kind).unwrap_or_else(|| panic!("no {kind}: {:?}", types(&events)));
    assert_eq!(events[at("task.completed")]["payload"]["status"], "stopped");
    assert!(at("task.completed") < at("session.exited"));
    assert!(at("turn.completed") < at("session.exited"));
    assert_eq!(events[at("turn.completed")]["payload"]["state"], "interrupted");
    assert!(!h.has_session());
    h.close().await;
}

/// "lazy recovery restarts from the persisted cursor"
#[rt::test(paused)]
async fn lazy_recovery_restarts_from_the_persisted_cursor() {
    const NATIVE: &str = "7f1c9b02-5d4a-4a2e-9f77-2b1d0c8e4a10";
    let h = harness().await;
    let peer = h.start().await;
    h.turn("one").await;
    peer.emit(system_init_of(NATIVE));
    peer.emit(success_result_of(NATIVE));
    h.wait_for("turn.completed").await;

    peer.end_stream();
    h.wait_for("session.exited").await;
    assert!(!h.has_session());

    // A crashed session is indistinguishable from a fresh one (§4.1).
    let before = h.query_options.borrow().len();
    h.send("two").await;
    assert!(h.has_session());
    let options = h.query_options.borrow();
    let resumed = options[before..].last().unwrap();
    assert_eq!(resumed.resume.as_deref(), Some(NATIVE), "the new query must resume the native session");
    assert_eq!(resumed.session_id, None);
    drop(options);
    h.close().await;
}

/// The conversation the resuming and rewinding tests are on.
const CONVERSATION: &str = "b46b654b-57bb-40e4-8c82-d3536bd06a28";

/// `START`, resumed from the picker: the cursor names the conversation and nothing else.
fn resuming() -> StartSessionInput {
    StartSessionInput { resume_cursor: Some(resume_cursor_for(AgentAdapterId::Claude, THREAD, CONVERSATION)), ..start() }
}

/// "the §6.1 create-time cursor resumes, and its first turn refreshes it"
///
/// The minimal `{threadId, resume}` the host builds from the resume picker. Accepting only the adapter's own full cursor would silently degrade a
/// real resume into a fresh session.
#[rt::test(paused)]
async fn the_create_time_cursor_resumes_and_its_first_turn_refreshes_it() {
    let h = harness().await;
    let peer = h.start_with(resuming()).await;
    let options = h.query_options.borrow().last().unwrap().clone();
    assert_eq!(options.resume.as_deref(), Some(CONVERSATION));
    assert_eq!(options.session_id, None);

    // The turn runs, and the cursor it returns is the full shape: the fields the minimal form omits are the adapter's to fill in (§4.1).
    let turn = h.turn("carry on").await;
    let cursor = turn.resume_cursor.unwrap();
    assert_eq!(cursor["resume"], CONVERSATION);
    assert_eq!(cursor["turnCount"], 1);
    assert_eq!(cursor["turnStartMessageIds"], json!([turn.turn_id]));

    peer.emit(system_init_of(CONVERSATION));
    peer.emit(success_result_of(CONVERSATION));
    assert_eq!(h.wait_for("turn.completed").await["payload"]["state"], "completed");
    h.close().await;
}

/// "a cursor that fails its shape check means no resume, never an error"
#[rt::test(paused)]
async fn a_cursor_of_the_wrong_shape_means_no_resume() {
    let h = harness().await;
    h.start_with(StartSessionInput { resume_cursor: Some(json!({ "resume": "-rf" })), ..start() }).await;
    let options = h.query_options.borrow().last().unwrap().clone();
    assert_eq!(options.resume, None);
    assert!(options.session_id.is_some());
    h.close().await;
}

/// "the liveness watchdog cancels a silent turn and pauses on a pending request"
#[rt::test(paused)]
async fn the_watchdog_cancels_a_silent_turn_and_pauses_on_a_pending_request() {
    let h = harness().await;
    let peer = h.start().await;
    h.turn("go").await;
    let silent = || h.events_of("runtime.error").iter().any(|event| str_of(&event["payload"]["message"]).contains("no activity"));

    // A pending approval pauses the watchdog: a turn waiting on a human is not a stalled turn (§3.1).
    let _asking = peer.ask("Bash", json!({ "command": "ls" }), asked("t", "req-w"));
    h.wait_for("request.opened").await;

    // The window really has elapsed, and the turn really is silent...
    advance(11 * 60_000).await;
    drain().await;
    // ...but a turn waiting on a human is not a stalled turn.
    assert!(h.has_session(), "paused, not cancelled");
    assert!(!silent());

    h.approve("req-w", ApprovalDecision::Decline, Default::default()).await;
    drain().await;
    advance(11 * 60_000).await;
    drain().await;
    assert!(silent(), "a silent turn is cancelled rather than left 'working'");
    assert!(!h.has_session());
    h.close().await;
}

// claude adapter — rollback

const FORK_SESSION: &str = "d908c283-1c9a-45ee-9506-3ca4a69c8579";
const SECOND_FORK: &str = "1cd693b5-c8e4-4947-9523-02599edae9a8";

/// The history worker's `forkSession` calls: the session each named and where it cut.
type Forks = Rc<RefCell<Vec<(String, String)>>>;
/// A history worker whose `forkSession` answers [`FORK_SESSION`] and then [`SECOND_FORK`], and whose `getSessionMessages` answers `rows` for the
/// session named (its argv ends `sessionId, json`).
fn history_worker(rows: impl Fn(&str) -> Vec<Value> + 'static) -> (HarnessOptions, Forks) {
    let forks = Forks::default();
    let made = forks.clone();
    let history: HistoryStdout = Rc::new(move |method, args| {
        let [.., session, options] = args else { panic!("{args:?}") };
        if method == "forkSession" {
            let cut = json::parse(options).unwrap()["upToMessageId"].as_str().unwrap().to_owned();
            made.borrow_mut().push((session.clone(), cut));
            return json::stringify(&json!({ "sessionId": if made.borrow().len() == 1 { FORK_SESSION } else { SECOND_FORK } }));
        }
        json::stringify(&rows(session))
    });
    (HarnessOptions { history_stdout: Some(history), ..Default::default() }, forks)
}
fn forks_of(forks: &Forks) -> Vec<(String, String)> {
    forks.borrow().clone()
}

/// The turn ids the adapter minted ARE the native anchors: once a test has them it writes them here, and the transcripts carry them.
type TurnIds = Rc<RefCell<Vec<String>>>;

/// The transcript of two turns, `one` and `two`, on the ids in `ids`; before they are known, on others.
fn two_turn_rows(ids: &TurnIds) -> Vec<Value> {
    let ids = ids.borrow();
    let id = |at: usize, unknown: &str| ids.get(at).map_or(unknown, String::as_str).to_owned();
    vec![user_row(&id(0, "turn-a"), "one"), assistant_row("asst-a"), user_row(&id(1, "turn-b"), "two"), assistant_row("asst-b")]
}
/// The fork that kept the first of them: the same bodies under new uuids.
fn first_turn_fork() -> Vec<Value> {
    vec![user_row("fork-a", "one"), assistant_row("fork-asst-a")]
}
/// [`history_worker`] on two turns whose fork keeps the first, or on one whose fork's body differs.
fn two_turn_worker(aligned: bool) -> (HarnessOptions, Forks, TurnIds) {
    let ids = TurnIds::default();
    let known = ids.clone();
    let rows = move |session: &str| if session == FORK_SESSION && aligned { first_turn_fork() } else { two_turn_rows(&known) };
    let (options, forks) = history_worker(rows);
    (options, forks, ids)
}

/// Sends a turn and settles it.
async fn run_turn(h: &Harness, peer: &ScriptedQuery, text: &str, session_id: &str) -> SendTurnResult {
    let before = h.seen();
    let turn = h.turn(text).await;
    peer.emit(system_init_of(session_id));
    peer.emit(success_result_of(session_id));
    h.wait_for_after("turn.completed", before).await;
    turn
}
async fn two_turns(h: &Harness) -> Rc<ScriptedQuery> {
    let peer = h.start().await;
    run_turn(h, &peer, "one", CONVERSATION).await;
    run_turn(h, &peer, "two", CONVERSATION).await;
    peer
}
fn started_turn_ids(h: &Harness) -> Vec<String> {
    h.events_of("turn.started").iter().map(|event| str_of(&event["turnId"]).to_owned()).collect()
}
/// The cursor the live (restarted) session would persist now.
fn live_cursor(h: &Harness) -> Value {
    h.adapter.list_sessions()[0].resume_cursor.clone().unwrap()
}
async fn snapshot_turn_ids(h: &Harness) -> Vec<String> {
    let snapshot = h.adapter.read_thread(THREAD).await.unwrap();
    assert_eq!(snapshot.thread_id, THREAD);
    snapshot.turns.into_iter().map(|turn| turn.id).collect()
}
fn rewind_to(first_removed: &str, dropped: &[&str], retained: &[&str]) -> Option<RollbackTarget> {
    let owned = |ids: &[&str]| ids.iter().map(|id| (*id).to_owned()).collect();
    Some(RollbackTarget {
        first_removed_turn_id: first_removed.to_owned(),
        dropped_turn_ids: owned(dropped),
        retained_turn_ids: owned(retained),
    })
}
/// The session the last query resumes.
fn last_resume(h: &Harness) -> Option<String> {
    h.query_options.borrow().last().unwrap().resume.clone()
}
async fn rollback_error(h: &Harness, turns: i64, target: Option<RollbackTarget>) -> String {
    h.adapter.rollback_thread(THREAD, turns, target).await.unwrap_err().message().to_owned()
}

/// "forks the native session and restarts on the fork's id"
#[rt::test(paused)]
async fn a_rollback_forks_the_native_session_and_restarts_on_it() {
    let (options, _, ids) = two_turn_worker(true);
    let h = make_harness(options).await;
    let peer = two_turns(&h).await;
    ids.replace(started_turn_ids(&h));
    h.adapter.rollback_thread(THREAD, 1, None).await.unwrap();
    assert_eq!(snapshot_turn_ids(&h).await.len(), 1, "one turn is kept");
    assert_eq!(last_resume(&h).as_deref(), Some(FORK_SESSION));
    assert!(peer.closed.get());
    h.close().await;
}

/// "rolling back every turn starts a fresh session rather than forking"
#[rt::test(paused)]
async fn rolling_back_every_turn_starts_a_fresh_session() {
    let (options, forks, _) = two_turn_worker(true);
    let h = make_harness(options).await;
    two_turns(&h).await;
    let before = h.query_options.borrow().len();
    h.adapter.rollback_thread(THREAD, 2, None).await.unwrap();
    assert_eq!(snapshot_turn_ids(&h).await, [] as [&str; 0]);
    let restarted = h.query_options.borrow()[before..].last().unwrap().clone();
    assert_eq!(restarted.resume, None);
    assert!(restarted.session_id.is_some());
    assert_eq!(forks_of(&forks), []);
    h.close().await;
}

/// "refuses a misaligned fork rather than guessing"
///
/// The fork's retained body differs: role matching alone must not pass.
#[rt::test(paused)]
async fn a_misaligned_fork_is_refused() {
    let (options, _, ids) = two_turn_worker(false);
    let h = make_harness(options).await;
    two_turns(&h).await;
    ids.replace(started_turn_ids(&h));
    let refused = rollback_error(&h, 1, None).await;
    assert!(refused.contains("did not preserve the retained turn boundaries"), "{refused}");
    // Phase 1 refused, so the live session is untouched.
    assert!(h.has_session());
    h.close().await;
}

/// "rejects a non-integer rewind"
#[rt::test(paused)]
async fn a_rewind_of_no_turn_is_refused() {
    let h = harness().await;
    h.start().await;
    assert!(rollback_error(&h, 0, None).await.contains("integer >= 1"));
    h.close().await;
}

// By turn id (`RollbackTarget`): the id decides the cut, never the count.

/// "opens a stopped chat on the verified fork in a single launch"
#[rt::test(paused)]
async fn a_stopped_chat_opens_on_the_verified_fork_in_a_single_launch() {
    let (options, _) = history_worker(|session| {
        if session == FORK_SESSION {
            return vec![user_row("fork-x1", "one"), assistant_row("fork-a1")];
        }
        vec![user_row("x1", "one"), assistant_row("a1"), user_row("x2", "two")]
    });
    let h = make_harness(options).await;
    let cursor = json!({ "resume": "source", "turnBoundaries": [{ "turnId": "t1", "uuid": "x1" }, { "turnId": "t2", "uuid": "x2" }] });
    let input = StartSessionInput { resume_cursor: Some(cursor), ..start() };
    let result = h.adapter.start_rewound_session(input, rewind_to("t2", &["t2"], &["t1"]).unwrap()).await.unwrap();
    let launches = h.query_options.borrow().iter().filter(|options| options.persist_session != Some(false)).map(|o| o.resume.clone()).collect::<Vec<_>>();
    assert_eq!(launches, [Some(FORK_SESSION.to_owned())]);
    assert_eq!(result.resume_cursor.unwrap()["turnBoundaries"], json!([{ "turnId": "t1", "uuid": "fork-x1" }]));
    h.close().await;
}

/// "by id: keeps the turns before the target, resumes on the fork and closes the old peer"
#[rt::test(paused)]
async fn by_id_keeps_the_turns_before_the_target() {
    let (options, forks, ids) = two_turn_worker(true);
    let h = make_harness(options).await;
    let peer = two_turns(&h).await;
    ids.replace(started_turn_ids(&h));
    let known = ids.borrow().clone();
    let [first, second] = known.as_slice() else { panic!("{known:?}") };

    h.adapter.rollback_thread(THREAD, 1, rewind_to(second, &[second], &[first])).await.unwrap();
    assert_eq!(snapshot_turn_ids(&h).await, [first.clone()], "one turn is kept, under its own id");
    assert_eq!(forks_of(&forks), [(CONVERSATION.to_owned(), "asst-a".to_owned())], "the fork is cut at the entry before the removed turn");
    assert_eq!(last_resume(&h).as_deref(), Some(FORK_SESSION));
    assert!(peer.closed.get());
    // The kept turn is re-paired onto the fork's rewritten uuid, and the legacy list carries the same uuid for an older host.
    let cursor = live_cursor(&h);
    assert_eq!(cursor["resume"], FORK_SESSION);
    assert_eq!(cursor["turnBoundaries"], json!([{ "turnId": first, "uuid": "fork-a" }]));
    assert_eq!(cursor["turnStartMessageIds"], json!(["fork-a"]));
    assert_eq!(*h.debug.0.borrow(), [] as [&str; 0], "the host's count agreed with the id");
    h.close().await;
}

/// "by id: a count that disagrees with the ids is logged, and the id decides"
#[rt::test(paused)]
async fn by_id_a_count_that_disagrees_is_logged_and_the_id_decides() {
    let (options, _, ids) = two_turn_worker(true);
    let h = make_harness(options).await;
    two_turns(&h).await;
    ids.replace(started_turn_ids(&h));
    let known = ids.borrow().clone();
    let [first, second] = known.as_slice() else { panic!("{known:?}") };

    // Two over this session's two boundaries is "every turn", a fresh session on the count path. The id says only the second turn goes.
    h.adapter.rollback_thread(THREAD, 2, rewind_to(second, &[second], &[first])).await.unwrap();
    assert_eq!(snapshot_turn_ids(&h).await, [first.clone()]);
    assert_eq!(last_resume(&h).as_deref(), Some(FORK_SESSION));
    let lines = h.debug.0.borrow().join("\n");
    assert!(lines.lines().any(|line| line.contains("the host counted 2") && line.contains("The id wins")), "{lines}");
    h.close().await;
}

/// "by id: a HISTORY turn of a resumed thread is rewindable, cut at its own anchor"
#[rt::test(paused)]
async fn by_id_a_history_turn_of_a_resumed_thread_is_rewindable() {
    let live: Rc<RefCell<String>> = Rc::new(RefCell::new("LIVE".to_owned()));
    let sent = live.clone();
    let (options, forks) = history_worker(move |session| {
        if session == FORK_SESSION {
            // The fork keeps the first history turn's BODIES under new uuids.
            return vec![user_row("fork-h1", "old one"), assistant_row("fork-ha1")];
        }
        // Two turns from before this thread existed, then the live one.
        vec![
            user_row("hist-1", "old one"),
            assistant_row("hist-a1"),
            user_row("hist-2", "old two"),
            assistant_row("hist-a2"),
            user_row(&sent.borrow(), "new"),
            assistant_row("live-a"),
        ]
    });
    let h = make_harness(options).await;
    // Neither history turn is a boundary this adapter recorded.
    let peer = h.start_with(resuming()).await;
    let live_turn = run_turn(&h, &peer, "new", CONVERSATION).await.turn_id;
    live.replace(live_turn.clone());

    // The host's fold holds both projected history turns (their ids are their uuids) and the live one, so a rewind to before `hist-2` drops two.
    // This session recorded ONE boundary: a count of two over it is "every turn", a fresh session that would have lost `hist-1` as well.
    h.adapter.rollback_thread(THREAD, 2, rewind_to("hist-2", &["hist-2", &live_turn], &["hist-1"])).await.unwrap();
    assert_eq!(snapshot_turn_ids(&h).await.len(), 1);
    assert_eq!(forks_of(&forks), [(CONVERSATION.to_owned(), "hist-a1".to_owned())]);
    assert_eq!(last_resume(&h).as_deref(), Some(FORK_SESSION));
    assert!(peer.closed.get());
    // The kept history turn keeps its id, paired onto its fork uuid, so it is still rewindable by id in the forked session.
    let cursor = live_cursor(&h);
    assert_eq!(cursor["turnBoundaries"], json!([{ "turnId": "hist-1", "uuid": "fork-h1" }]));
    assert_eq!(cursor["turnStartMessageIds"], json!(["fork-h1"]));
    h.close().await;
}

/// "by id: a turn one rewind kept is still rewindable by its own id after the fork"
#[rt::test(paused)]
async fn by_id_a_turn_one_rewind_kept_is_still_rewindable_after_the_fork() {
    let ids = TurnIds::default();
    let known = ids.clone();
    let (options, forks) = history_worker(move |session| {
        let ids = known.borrow();
        let id = |at: usize| ids.get(at).map_or("unknown", String::as_str);
        match session {
            SECOND_FORK => vec![user_row("f2-a", "one"), assistant_row("f2-aa")],
            FORK_SESSION => {
                // Every uuid rewritten; the turn sent on the fork appended once sent.
                let mut rows = vec![user_row("f1-a", "one"), assistant_row("f1-aa"), user_row("f1-b", "two"), assistant_row("f1-ab")];
                if ids.len() > 3 {
                    rows.extend([user_row(id(3), "four"), assistant_row("a-d")]);
                }
                rows
            }
            _ => vec![
                user_row(id(0), "one"),
                assistant_row("a-a"),
                user_row(id(1), "two"),
                assistant_row("a-b"),
                user_row(id(2), "three"),
                assistant_row("a-c"),
            ],
        }
    });
    let h = make_harness(options).await;
    let peer = h.start().await;
    for text in ["one", "two", "three"] {
        run_turn(&h, &peer, text, CONVERSATION).await;
    }
    ids.replace(started_turn_ids(&h));
    let turns = ids.borrow().clone();
    let [a, b, c] = turns.as_slice() else { panic!("{turns:?}") };

    h.adapter.rollback_thread(THREAD, 1, rewind_to(c, &[c], &[a, b])).await.unwrap();
    assert_eq!(live_cursor(&h)["turnBoundaries"], json!([{ "turnId": a, "uuid": "f1-a" }, { "turnId": b, "uuid": "f1-b" }]));

    let forked_peer = h.peers.borrow().last().unwrap().clone();
    assert!(!Rc::ptr_eq(&forked_peer, &peer));
    let fourth = run_turn(&h, &forked_peer, "four", FORK_SESSION).await.turn_id;
    ids.borrow_mut().push(fourth.clone());

    // `b` now starts at `f1-b`, a uuid the host never saw: only the pair the first fork wrote can resolve it.
    h.adapter.rollback_thread(THREAD, 2, rewind_to(b, &[b, &fourth], &[a])).await.unwrap();
    assert_eq!(snapshot_turn_ids(&h).await, [a.clone()]);
    assert_eq!(forks.borrow()[1..], [(FORK_SESSION.to_owned(), "f1-aa".to_owned())]);
    assert_eq!(last_resume(&h).as_deref(), Some(SECOND_FORK));
    assert!(forked_peer.closed.get());
    assert_eq!(live_cursor(&h)["turnBoundaries"], json!([{ "turnId": a, "uuid": "f2-a" }]));
    h.close().await;
}

/// "by id: a misaligned fork still refuses, and the live session is untouched"
#[rt::test(paused)]
async fn by_id_a_misaligned_fork_still_refuses() {
    let (options, _, ids) = two_turn_worker(false);
    let h = make_harness(options).await;
    two_turns(&h).await;
    ids.replace(started_turn_ids(&h));
    let known = ids.borrow().clone();
    let [first, second] = known.as_slice() else { panic!("{known:?}") };
    let refused = rollback_error(&h, 1, rewind_to(second, &[second], &[first])).await;
    assert!(refused.contains("did not preserve the retained turn boundaries"), "{refused}");
    assert!(h.has_session());
    h.close().await;
}

/// "by id: an id the transcript cannot place refuses before any fork"
#[rt::test(paused)]
async fn by_id_an_id_the_transcript_cannot_place_refuses_before_any_fork() {
    let (options, forks, ids) = two_turn_worker(false);
    let h = make_harness(options).await;
    two_turns(&h).await;
    ids.replace(started_turn_ids(&h));
    let known = ids.borrow().clone();
    let [first, second] = known.as_slice() else { panic!("{known:?}") };
    let refused = rollback_error(&h, 1, rewind_to("turn-nobody-started", &["turn-nobody-started"], &[first, second])).await;
    assert!(refused.contains("turn boundary is unavailable"), "{refused}");
    assert_eq!(forks_of(&forks), [], "a refused rewind leaves no orphan fork on disk");
    assert!(h.has_session());
    h.close().await;
}

// claude adapter — snapshot

fn probes(h: &Harness) -> Vec<Options> {
    h.query_options.borrow().iter().filter(|options| options.persist_session == Some(false)).cloned().collect()
}
fn in_project() -> RefreshSnapshotInput {
    RefreshSnapshotInput { cwd: Some("/work/project".to_owned()), ..Default::default() }
}

/// "probes without authenticating and publishes the §4.1 shape"
#[rt::test(paused)]
async fn the_probe_publishes_the_snapshot_without_authenticating() {
    let h = harness().await;
    let snapshot = json::to_value(&h.adapter.refresh_snapshot(in_project()).await.unwrap());
    let has = |list: &Value, key: &str, wanted: &str| list.as_array().unwrap().iter().any(|entry| entry[key] == wanted);
    assert_eq!(snapshot["id"], "claude");
    assert_eq!(snapshot["refIds"], json!(["claude"]));
    assert_eq!(snapshot["installed"], true);
    assert_eq!(snapshot["version"], "2.1.210");
    assert_eq!(snapshot["status"], "ready");
    assert_eq!(snapshot["auth"]["status"], "authenticated");
    assert_eq!(snapshot["auth"]["email"], "user@example.invalid");
    assert_eq!(snapshot["auth"]["label"], "Claude Max");
    assert!(has(&snapshot["models"], "slug", "sonnet"));
    // `/compact` is synthesised for every provider that can serve it (§4.6.3).
    assert!(has(&snapshot["slashCommands"], "name", "compact"));
    assert!(has(&snapshot["slashCommands"], "name", "review"));
    let overlays = snapshot["workspaceSnapshots"].as_array().unwrap();
    let overlay = overlays.iter().find(|entry| entry["cwd"] == "/work/project").expect("the per-cwd catalog must exist");
    assert!(has(&overlay["slashCommands"], "name", "compact"));
    assert!(has(&overlay["slashCommands"], "name", "review"));
    assert_eq!(snapshot["capabilities"]["showPlanModeToggle"], true);
    assert_eq!(snapshot["capabilities"]["reportsContextWindow"], true);
    assert_eq!(snapshot["capabilities"]["sessionModelSwitch"], "in-session");
    // An API-key login has no windows: the bars clear rather than lie.
    assert_eq!(snapshot["usageLimits"]["unavailable"]["reason"], "unsupported");
    let probes = probes(&h);
    assert!(probes.first().expect("the probe must use the never-yielding query").can_use_tool.is_none());
    h.close().await;
}

/// "degrades rather than throwing when the CLI is missing"
#[rt::test(paused)]
async fn the_snapshot_degrades_when_the_cli_is_missing() {
    let h = make_harness(HarnessOptions { no_binary: true, ..Default::default() }).await;
    let snapshot = json::to_value(&h.adapter.refresh_snapshot(Default::default()).await.unwrap());
    assert_eq!(snapshot["installed"], false);
    assert_eq!(snapshot["status"], "error");
    assert!(str_of(&snapshot["message"]).contains("not installed"));
    assert!(!snapshot["models"].as_array().unwrap().is_empty(), "a fallback catalogue keeps the picker usable");
    h.close().await;
}

/// "marks a below-minimum CLI degraded and does not probe it"
#[rt::test(paused)]
async fn a_cli_below_the_minimum_is_degraded_and_not_probed() {
    let h = make_harness(HarnessOptions { version: Some("2.0.1"), ..Default::default() }).await;
    let snapshot = json::to_value(&h.adapter.refresh_snapshot(Default::default()).await.unwrap());
    assert_eq!(snapshot["status"], "degraded");
    assert_eq!(snapshot["versionAdvisory"]["status"], "behind_latest");
    assert!(probes(&h).is_empty());
    h.close().await;
}

// claude adapter — fix-wave regressions

/// "R6 #1: a session-scoped Stop with no running turn stops the background work"
#[rt::test(paused)]
async fn a_session_scoped_stop_with_no_running_turn_stops_the_background_work() {
    let h = harness().await;
    let peer = h.start().await;
    h.turn("spawn a watcher").await;
    peer.emit(task_started("watch-1", "local_bash"));
    h.wait_for("task.started").await;
    // The turn settles; the watch loop keeps running inside the CLI.
    peer.emit(success_result());
    h.wait_for("turn.completed").await;
    assert!(h.has_session());

    // §6.2: `/interrupt` is addressed to the SESSION and is valid with no turn running: it is the only way to stop background work.
    let before = h.seen();
    h.adapter.interrupt_turn(THREAD, None).await.unwrap();
    h.wait_for_after("session.exited", before).await;
    let events = h.events.borrow()[before..].to_vec();
    let at = |kind: &str| types(&events).iter().position(|seen| *seen == kind).unwrap_or_else(|| panic!("no {kind}: {:?}", types(&events)));
    let stopped = &events[at("task.completed")]["payload"];
    assert_eq!(stopped["status"], "stopped");
    assert_eq!(stopped["taskId"], "watch-1");
    assert!(at("task.completed") < at("session.exited"));
    assert!(peer.closed.get(), "the CLI owns the background work; closing it is the only reach");
    assert!(!h.has_session());
    h.close().await;
}

/// "R6 #1: naming a turn that is not running is still a no-op"
#[rt::test(paused)]
async fn naming_a_turn_that_is_not_running_is_a_no_op() {
    let h = harness().await;
    let peer = h.start().await;
    h.adapter.interrupt_turn(THREAD, Some("some-other-turn")).await.unwrap();
    assert!(!peer.closed.get());
    assert!(h.has_session());
    h.close().await;
}

/// "Q1 #12: an already-aborted host signal still stops everything"
///
/// A listener on an already-aborted signal never fires, so the adapter has to check it itself or the event queue is never closed and the ingestion
/// iterator hangs forever.
#[rt::test(paused)]
async fn an_already_aborted_host_signal_still_stops_everything() {
    let aborted = AbortController::new();
    aborted.abort();
    let h = make_harness(HarnessOptions { signal: Some(aborted.signal()), ..Default::default() }).await;
    let events = h.adapter.events();
    let ended = rt::spawn(async move { while events.next().await.unwrap().is_some() {} });
    drain().await;
    assert!(ended.is_settled(), "the event stream must end when the host is already stopping");
    h.close().await;
}

/// "Q1 #13: a compaction that never settles is bounded, not a permanent wedge"
#[rt::test(paused)]
async fn a_compaction_that_never_settles_is_bounded() {
    let h = harness().await;
    let peer = h.start().await;
    let compaction = h.adapter.compact(THREAD);
    peer.next_turn().await;
    // The CLI keeps the turn alive and never emits a terminal `result`.
    advance(10 * 60_000).await;
    let refused = soon("the compaction's refusal", String::new, compaction).await.unwrap_err();
    assert!(refused.message().contains("timed out"), "{refused}");
    drain().await;
    assert!(h.events_of("runtime.warning").iter().any(|event| str_of(&event["payload"]["message"]).contains("compacting")));
    h.close().await;
}

/// "Q1 #14: a rewind during a live turn keeps the right number of turns"
#[rt::test(paused)]
async fn a_rewind_during_a_live_turn_keeps_the_right_number_of_turns() {
    // Three human turns, each followed by an assistant reply. The uuids of the three user rows are the turn ids the adapter actually mints.
    let boundaries = TurnIds::default();
    let known = boundaries.clone();
    let (options, _) = history_worker(move |session| {
        if session == FORK_SESSION {
            // The fork rewrites every uuid but preserves the retained BODIES: the four conversation rows before the removed turn.
            return vec![user_row("fork-1", "one"), assistant_row("fork-2"), user_row("fork-3", "two"), assistant_row("fork-4")];
        }
        let mut rows = two_turn_rows(&known);
        rows.push(user_row(known.borrow().get(2).map_or("turn-c", String::as_str), "three"));
        rows
    });
    let h = make_harness(options).await;
    two_turns(&h).await;
    // A third turn that is still RUNNING: `turnStartMessageIds` now leads `turns` by one, which is exactly where the old slice went wrong.
    h.turn("three").await;
    drain().await;
    boundaries.replace(started_turn_ids(&h));
    assert_eq!(boundaries.borrow().len(), 3);

    h.adapter.rollback_thread(THREAD, 1, None).await.unwrap();
    // Three boundaries minus one rewound turn = two retained. The old code sliced `turns.length - numTurns` = 1 and seeded one turn fewer than the
    // cursor claimed, so every later rewind targeted the wrong boundary.
    assert_eq!(snapshot_turn_ids(&h).await.len(), 2);
    h.close().await;
}

/// "Q1 #15 / R3 #5: a rewind across a compaction refuses BEFORE forking"
#[rt::test(paused)]
async fn a_rewind_across_a_compaction_refuses_before_forking() {
    let (options, forks, ids) = two_turn_worker(true);
    let h = make_harness(options).await;
    let peer = two_turns(&h).await;
    ids.replace(started_turn_ids(&h));

    // A compaction whose preserved set does NOT contain the rewind anchor.
    peer.emit(json!({
        "type": "system",
        "subtype": "compact_boundary",
        "compact_metadata": {
            "trigger": "auto",
            "pre_tokens": 30_000,
            "post_tokens": 900,
            "preserved_messages": { "anchor_uuid": "x", "all_uuids": ["something-else"] }
        },
        "session_id": CONVERSATION,
        "uuid": "u-compact"
    }));
    // The marker is held for exactly one frame so the CLI's summary can ride it, so the next frame is what releases it. The preserved-uuid
    // bookkeeping the rewind reads happened at the boundary itself.
    peer.emit(json!({ "type": "system", "subtype": "status", "status": "requesting", "session_id": CONVERSATION, "uuid": "u-after-compact" }));
    h.wait_for("thread.state.changed").await;

    let refused = rollback_error(&h, 1, None).await;
    assert!(refused.contains("compacted after that turn"), "{refused}");
    assert_eq!(forks_of(&forks), [], "no orphan fork session may be created by a doomed rewind");
    assert!(h.has_session());
    h.close().await;
}

/// "Q1 #37: a redelivered question does not open a second card"
#[rt::test(paused)]
async fn a_redelivered_question_does_not_open_a_second_card() {
    let h = harness().await;
    let peer = h.start().await;
    h.turn("ask me").await;
    let input = json!({ "questions": [{ "question": "Which file?", "header": "Choice", "options": [{ "label": "a.txt", "description": "" }] }] });
    let first = peer.ask("AskUserQuestion", input.clone(), asked("toolu_q", "req-q"));
    h.wait_for("user-input.requested").await;
    let second = peer.ask("AskUserQuestion", input, asked("toolu_q", "req-q"));
    drain().await;
    assert_eq!(h.count("user-input.requested"), 1);
    h.adapter.respond_to_user_input(THREAD, "req-q", answers("Which file?", "a.txt"), Default::default()).await.unwrap();
    // BOTH deliveries settle: the old code dropped the first deferred, parking that control request forever.
    assert_eq!(first.behavior().await, "allow");
    assert_eq!(second.behavior().await, "allow");
    h.close().await;
}

/// The CLI opens a dialog on the last query.
fn dialog(h: &Harness, kind: &str, payload: Value, signal: AbortSignal) -> Promise<Result<Option<UserDialogResult>>> {
    let on_user_dialog = h.query_options.borrow().last().unwrap().on_user_dialog.clone().unwrap();
    let request = UserDialogRequest { dialog_kind: kind.to_owned(), payload, tool_use_id: None };
    rt::spawn(on_user_dialog(request, DialogOptions { signal, request_id: "req-d".to_owned() }))
}

/// "R3 #8: an undeclared dialog kind is not answered at all"
///
/// `{behavior:"cancelled"}` is a real settlement the SDK forbids here.
#[rt::test(paused)]
async fn an_undeclared_dialog_kind_is_not_answered() {
    let h = harness().await;
    h.start().await;
    assert_eq!(dialog(&h, "something_new", json!({}), AbortSignal::never()).await.unwrap(), None);
    h.close().await;
}

/// "idle compaction set to Never keeps the full history without asking; other modes ask"
#[rt::test(paused)]
async fn idle_compaction_set_to_never_keeps_the_history_without_asking() {
    let idle = json!({ "sessionAgeMinutes": 90, "estimatedTokens": 250_000 });
    let homes: Rc<RefCell<Vec<AccountHome>>> = Rc::default();
    let seen = homes.clone();
    let mode = move |home: &AccountHome| {
        seen.borrow_mut().push(home.clone());
        IdleCompactionMode::Off
    };
    let never = make_harness(HarnessOptions { idle_compaction_mode: Some(Rc::new(mode)), ..Default::default() }).await;
    never.start().await;
    let answering = dialog(&never, "resume_return", idle.clone(), AbortSignal::never());
    drain().await;
    assert!(never.event("user-input.requested").is_none());
    let answer = soon("an answer", String::new, answering).await.unwrap();
    assert_eq!(answer, Some(UserDialogResult::Completed { result: json!("continue") }));
    // Resolved for the thread's own account home.
    assert_eq!(*homes.borrow(), [start().home]);
    never.close().await;

    let asks = make_harness(HarnessOptions { idle_compaction_mode: Some(Rc::new(|_| IdleCompactionMode::OnReturn)), ..Default::default() }).await;
    asks.start().await;
    let abort = AbortController::new();
    let pending = dialog(&asks, "resume_return", idle, abort.signal());
    asks.wait_for("user-input.requested").await;
    abort.abort();
    assert_eq!(soon("an answer", String::new, pending).await.unwrap(), Some(UserDialogResult::Cancelled));
    asks.close().await;
}

/// "R3 #13: the probe runs under the account home when one is named"
#[rt::test(paused)]
async fn the_probe_runs_under_the_account_home_when_one_is_named() {
    let h = harness().await;
    h.adapter.refresh_snapshot(RefreshSnapshotInput { home: Some(start().home), ..in_project() }).await.unwrap();
    assert_eq!(probes(&h).last().unwrap().env.as_ref().unwrap()["CLAUDE_CONFIG_DIR"], "/homes/acc-1/home");
    h.close().await;
}

/// "Q1 #35: two probes with different keys do not share one in-flight result"
#[rt::test(paused)]
async fn two_probes_with_different_keys_do_not_share_one_result() {
    let h = harness().await;
    let (wide, scoped) = (h.adapter.refresh_snapshot(Default::default()), h.adapter.refresh_snapshot(in_project()));
    let of_project = |snapshot: Value| {
        snapshot["workspaceSnapshots"].as_array().is_some_and(|entries| entries.iter().any(|entry| entry["cwd"] == "/work/project"))
    };
    assert!(!of_project(json::to_value(&wide.await.unwrap())));
    assert!(of_project(json::to_value(&scoped.await.unwrap())));
    h.close().await;
}

/// "Q1 #38: a cursor naming another thread is rejected"
#[rt::test(paused)]
async fn a_cursor_naming_another_thread_is_rejected() {
    let h = harness().await;
    let cursor = json!({ "threadId": "some-other-thread", "resume": CONVERSATION });
    h.start_with(StartSessionInput { resume_cursor: Some(cursor), ..start() }).await;
    let options = h.query_options.borrow().last().unwrap().clone();
    assert_eq!(options.resume, None, "a cursor copied onto the wrong thread must not resume");
    assert!(options.session_id.is_some());
    h.close().await;
}

/// "a supervised start launches supervised — no permission mode, no skip flag"
///
/// The runtime mode is the only authority. The `claude` registry row's TERMINAL argv (`--dangerously-skip-permissions --effort max --verbose`) used
/// to reach this start and was folded into `bypassPermissions`, so the permission chip did nothing.
#[rt::test(paused)]
async fn a_supervised_start_launches_supervised() {
    let h = harness().await;
    assert_eq!(start().runtime_mode, RuntimeMode::ApprovalRequired);
    h.start().await;
    let options = h.query_options.borrow().last().unwrap().clone();
    assert_eq!(options.permission_mode, None);
    assert_eq!(options.allow_dangerously_skip_permissions, None);
    // Only the flag the adapter authors itself; no terminal flag rides along.
    assert_eq!(json::to_value(&options.extra_args), json!({ "thinking-display": "summarized" }));
    h.close().await;
}

// claude adapter — a resumed thread has a timeline (E6)

fn capitals() -> Vec<Value> {
    vec![
        user_row("turn-a", "what is the capital of France?"),
        assistant_row("asst-a"),
        user_row("turn-b", "and of Spain?"),
        assistant_row("asst-b"),
    ]
}

/// "reads the native transcript and projects it"
#[rt::test(paused)]
async fn a_resumed_thread_reads_and_projects_the_native_transcript() {
    let reads = Rc::new(Cell::new(0));
    let counted = reads.clone();
    let (options, _) = history_worker(move |_| {
        counted.set(counted.get() + 1);
        capitals()
    });
    let h = make_harness(options).await;
    h.start_with(resuming()).await;

    // A resume replays NOTHING onto the stream, so the in-memory turns are empty and the snapshot has to come from the provider's own transcript.
    assert_eq!(h.count("turn.started"), 0);
    let snapshot = h.adapter.read_thread(THREAD).await.unwrap();
    assert_eq!(reads.get(), 1);
    assert_eq!(snapshot.turns.iter().map(|turn| turn.id.as_str()).collect::<Vec<_>>(), ["turn-a", "turn-b"]);

    let projected: Vec<Value> = h.adapter.project_history(&snapshot).unwrap().iter().map(json::to_value).collect();
    let count = |kind: &str| projected.iter().filter(|event| event["type"] == kind).count();
    assert_eq!(count("turn.started"), 2);
    assert_eq!(count("turn.completed"), 2);
    assert!(projected.iter().all(|event| event["raw"]["source"] == HISTORICAL_RAW_SOURCE));
    let prompts = projected.iter().filter(|event| event["type"] == "item.completed" && event["payload"]["itemType"] == "user_message");
    let texts: Vec<_> = prompts.map(|event| str_of(&event["payload"]["data"]["text"])).collect();
    assert_eq!(texts, ["what is the capital of France?", "and of Spain?"]);
    h.close().await;
}

/// "reads the transcript alongside the CLI's start-up when the host asks for it"
#[rt::test(paused)]
async fn a_prefetched_history_is_read_during_the_start() {
    let reads: Rc<RefCell<Vec<usize>>> = Rc::default();
    // How many CLIs had been launched, once there is a harness to ask.
    let launched: Rc<RefCell<Option<Rc<RefCell<Vec<Rc<ScriptedQuery>>>>>>> = Rc::default();
    let (seen, peers) = (reads.clone(), launched.clone());
    let (options, _) = history_worker(move |_| {
        seen.borrow_mut().push(peers.borrow().as_ref().unwrap().borrow().len());
        capitals()
    });
    let h = make_harness(options).await;
    launched.replace(Some(h.peers.clone()));
    h.start_with(StartSessionInput { prefetch_history: Some(true), ..resuming() }).await;
    assert_eq!(*reads.borrow(), [0], "read during the start, not after it, and before the CLI was even launched");

    assert_eq!(snapshot_turn_ids(&h).await, ["turn-a", "turn-b"]);
    assert_eq!(reads.borrow().len(), 1, "the host's read is answered from the one already made");
    launched.replace(None);
    h.close().await;
}

/// "an unreadable transcript degrades to an empty timeline, never an error"
#[rt::test(paused)]
async fn an_unreadable_transcript_degrades_to_an_empty_timeline() {
    let garbled: HistoryStdout = Rc::new(|_, _| "not json at all".to_owned());
    let h = make_harness(HarnessOptions { history_stdout: Some(garbled), ..Default::default() }).await;
    h.start_with(resuming()).await;
    assert_eq!(snapshot_turn_ids(&h).await, [] as [&str; 0]);
    h.close().await;
}
