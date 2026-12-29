//! Port of apps/daemon/src/agent-host/adapters/claude/lifecycle.test.ts
//!
//! Runtime-level tests: the real adapter, the real normaliser and the real supervision, driven against a **scripted peer** that speaks the Agent
//! SDK's `Query` surface. Nothing here waits on a timer: every deadline is advanced on a paused clock, and every I/O wait follows file
//! completion.
//!
//! Covered: spawn failure, a missing binary, a CLI below the version gate, a handshake timeout, an exit mid-turn, interrupt ordering with a
//! pending approval, settle-as-cancel, lazy recovery after death, steering, resume, rollback and compaction.
use crate::support::{DebugLines, connect_in_process};
use claude_sdk::testing::FakeCli;
use claude_sdk::{
    CanUseTool, CanUseToolOptions, DialogOptions, InterruptReceipt, McpServerConfig, Options, PermissionMode, Prompt, Query, QueryParams, SDKMessage,
    SDKUserMessage, Skills, UserDialogRequest, UserDialogResult,
};
use futures::{FutureExt, StreamExt};
use orq_adapter_claude_3::agent_host::adapters::claude::fixtures::{FixtureLineKind, counting_ids, read_claude_fixture};
use orq_adapter_claude_4::agent_host::adapters::claude::deps::ClaudeAdapterDeps;
use orq_adapter_claude_6::agent_host::adapters::claude::create_claude_adapter_with;
use orq_adapters_1::agent_host::adapters::event_queue::AsyncEventQueue;
use orq_agent_host_2::agent_host::orchestration::testing::{TestClock, create_test_clock};
use orq_agent_host_2::agent_host::session_tools::testing::recording_session_tools;
use orq_agent_host_boxes_1::agent_host::adapter::{
    APPROVAL_REDIRECT_MESSAGE, AdapterContext, AgentAdapter, ApprovalResponseOptions, Clock, ForkConversationInput, ForkCut, RefreshSnapshotInput,
    RollbackTarget, SendTurnInput, SendTurnResult, StartSessionInput, StopSessionOptions,
};
use orq_agent_host_boxes_1::agent_host::boxes::connections::BoxConnector;
use orq_agent_host_boxes_1::agent_host::boxes::{AgentHostBoxes, AgentHostBoxesOptions, create_agent_host_boxes};
use orq_agent_host_index_1::agent_host::boxes::testing::{
    recording_sync, recording_tokens, redirected_box_connection, rooted_reads_box_connection, write_executable, write_login_shell,
};
use orq_agent_host_session_tools_1::agent_host::support::spawn::{ChildExitReason, ProviderChild};
use orq_agent_host_session_tools_2::agent_host::session_tools::SessionToolsHost;
use orq_agent_host_store_1::agent_host::orchestration::resume::resume_cursor_for;
use orq_agent_host_support_1::agent_host::host_protocol::{HostThreadBox, HostThreadProfile};
use orq_api_5::api_pkg::{BoxOs, BoxPathMap};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AccountHome, AccountHomeKind, AgentAdapterId, ApprovalDecision, AttachmentRef, HISTORICAL_RAW_SOURCE, InteractionMode, ModelSelection,
    ProviderSessionStatus, RuntimeMode,
};
use orq_boxes_1::boxes::contracts::{AgentTokenGrant, BoxConnection, BoxExecOptions, BoxReadFileOptions};
use orq_boxes_client_1::boxes::testing::{BoxSysInfoOverrides, LocalBoxConnection, LocalBoxConnectionOptions, local_box_connection};
use orq_config_3::config_pkg::IdleCompactionMode;
use orq_mcp_7::session_profiles::preparers::claude_testing::{FIXTURE_SECRETS, FIXTURE_SETTINGS, make_claude_profile_fixture};
use orq_session_profiles_3::session_profiles::manifest::{PreparedManifest, write_prepared_manifest};
use orq_session_profiles_3::session_profiles::preparer::SessionProfilePreparer;
use orq_session_profiles_3::session_profiles::preparers::claude::ClaudePreparer;
use rt::abort::{AbortController, AbortSignal};
use rt::crypto::random_uuid;
use rt::date;
use rt::fs::{MkdirOptions, sync};
use rt::json::with;
use rt::promise::{after_microtasks, tick};
use rt::stream::{PassThrough, Readable, Writable};
use rt::testing::{TempDir, hold_file_calls, temp_dir};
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

/// How the scripted peer answers `getContextUsage`.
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
    /// Runs inside the call it names, before that answers.
    on_call: RefCell<Option<(&'static str, Box<dyn FnOnce()>)>>,
    /// What the handshake's `commands` carries.
    init_commands: Value,
    /// How many turns [`Self::next_turn`] has waited for.
    awaited: Cell<usize>,
    turn_waiters: RefCell<Vec<Deferred<()>>>,
}
impl ScriptedQuery {
    fn new(params: QueryParams, options: &HarnessOptions) -> Rc<Self> {
        let peer = Rc::new(Self {
            messages: Rc::default(),
            received: RefCell::default(),
            calls: RefCell::default(),
            can_use_tool: params.options.can_use_tool,
            initialized: Deferred::new(),
            init_resolves: !options.init_hangs,
            context_usage: options.context_usage,
            context_usage_calls: Cell::new(0),
            interrupt_receipt: RefCell::default(),
            closed: Cell::new(false),
            on_call: RefCell::default(),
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
        let hook = self.on_call.borrow_mut().take_if(|hook| hook.0 == op);
        if let Some((_, run)) = hook {
            run();
        }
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
    /// Told that an attachment's path is asked for, and what the path then waits for; absent = nothing.
    attachments_held: Option<(Deferred<()>, Promise<()>)>,
    /// The host's session-tool service; absent = none registered.
    session_tools: Option<Rc<dyn SessionToolsHost>>,
    /// `<appdir>/tmp` (a profile chat writes its launch files there); default `/tmp`.
    tmp_dir: Option<String>,
    /// The NODE_OPTIONS `build_env` adds (the plugins' preload); default none.
    node_options: Option<&'static str>,
    /// What launches a box thread's CLI; absent = no box is served.
    boxes: Option<Rc<dyn AgentHostBoxes>>,
    /// Where a thread's attachments live (made at a box start); default `/appdir/threads/<id>/attachments`.
    attachments_dir: Option<String>,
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
    /// 2026-09-21, moved by the harness alone.
    clock: Rc<TestClock>,
}

async fn make_harness(options: HarnessOptions) -> Harness {
    let events: Rc<RefCell<Vec<Value>>> = Rc::default();
    let listeners: Rc<RefCell<Vec<Deferred<()>>>> = Rc::default();
    let peers: Rc<RefCell<Vec<Rc<ScriptedQuery>>>> = Rc::default();
    let query_options: Rc<RefCell<Vec<Options>>> = Rc::default();
    let debug = Rc::new(DebugLines::default());
    let clock = create_test_clock(date::utc(2026, 8, 21, 0, 0, 0, 0));
    let first_peer = Deferred::new();
    let first = first_peer.promise();

    let binary = (!options.no_binary).then(|| "/usr/local/bin/claude".to_owned());
    let attachments = options.attachments.clone().unwrap_or_else(|| "/attachments".to_owned());
    let attachments_held = options.attachments_held.clone();
    let attachments_dir = options.attachments_dir.clone();
    let node_options = options.node_options;
    let tmp_dir = options.tmp_dir.clone().unwrap_or_else(|| "/tmp".to_owned());
    let context = AdapterContext {
        logger: debug.clone(),
        clock: clock.clone(),
        ids: counting_ids(),
        resolve_attachment_path: Rc::new(move |_, id| {
            let found = path::join(&[&attachments, id]);
            let held = attachments_held.clone();
            Box::pin(async move {
                if let Some((asked, held)) = held {
                    asked.resolve(());
                    held.await;
                }
                Ok(found)
            })
        }),
        attachments_dir: Rc::new(move |thread_id| {
            attachments_dir.clone().unwrap_or_else(|| format!("/appdir/threads/{thread_id}/attachments"))
        }),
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
        tmp_dir: Rc::new(move || tmp_dir.clone()),
        leftover_work_path: None,
        signal: options.signal.clone().unwrap_or_else(AbortSignal::never),
        session_tools: options.session_tools.clone(),
        boxes: options.boxes.clone(),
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
    Harness { adapter, events, listeners, peers, query_options, first_peer: first, debug, clock }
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
        // A box start runs real processes, whose deadlines a paused clock would skip to at once.
        let in_box = input.box_.is_some();
        if in_box {
            tokio::time::resume();
        }
        self.adapter.start_session(input).await.unwrap();
        if in_box {
            tokio::time::pause();
        }
        self.peers.borrow().last().unwrap().clone()
    }
    /// Moves the injected clock, then the timers, so a window expires without a real wait.
    async fn advance(&self, ms: i64) {
        self.clock.advance(ms);
        rt::time::advance(ms.unsigned_abs()).await;
    }
    /// Lets the file operations under way finish: a paused clock moves only once nothing is running, so this returns a millisecond later.
    async fn settle_files(&self) {
        rt::time::sleep(1).await;
        self.clock.advance(1);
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
fn str_of(value: &Value) -> &str {
    value.as_str().unwrap()
}

/// A project dir holding one real `review` skill, so a `$review` turn takes the dispatch branch. The harness's own cwd does not exist, so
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
    h.advance(30_000).await;
    let refused = starting.await.unwrap_err();
    assert!(refused.message().contains("timed out"), "{refused}");
    let exited = h.wait_for("session.exited").await;
    assert_eq!(exited["payload"]["exitKind"], "error");
    assert!(h.peers.borrow()[0].closed.get(), "the query must be closed on an expired deadline");
    assert!(!h.has_session());
    h.close().await;
}

// claude adapter — Agent Profile threads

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
    // The turn id is stamped on the SDKUserMessage, so the native transcript id equals our turn id: the whole basis of rollback.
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

/// "under a skill dispatch, a path typed after the `$skill` mention is not repeated "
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

/// "under a skill dispatch, the block rides the LEADING text and the command block stays last and untouched "
#[rt::test(paused)]
async fn the_attachment_block_rides_the_leading_text_of_a_skill_dispatch() {
    let project = project_with_review_skill();
    let h = harness().await;
    let peer = h.start_with(StartSessionInput { cwd: project.path().to_owned(), ..start() }).await;
    h.turn_with(SendTurnInput { attachments: spreadsheet(), ..turn("please $review") }).await;
    assert_eq!(
        peer.content(0),
        [json!({ "type": "text", "text": "please\n\nAttached files:\n- q3.xlsx: /attachments/att-2" }), json!({ "type": "text", "text": "/review" })]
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

/// "a message whose running turn settles while it is prepared opens a turn of its own"
#[rt::test(paused)]
async fn a_message_whose_running_turn_settles_while_it_is_prepared_opens_a_turn_of_its_own() {
    let (asked, held) = (Deferred::new(), Deferred::new());
    let h = make_harness(HarnessOptions { attachments_held: Some((asked.clone(), held.promise())), ..Default::default() }).await;
    let peer = h.start().await;
    let first = h.turn("do the thing").await;
    let attachments = vec![AttachmentRef::file("att-1", "q3.xlsx", None, 10)];
    let sending = h.adapter.send_turn(SendTurnInput { attachments, ..turn("and then this") });
    asked.promise().await;
    peer.emit(success_result());
    h.wait_for("turn.completed").await;
    held.resolve(());
    let second = soon("the send", String::new, sending).await.unwrap();
    peer.next_turn().await;
    assert_ne!(second.turn_id, first.turn_id);
    drain().await;
    assert_eq!(h.count("turn.started"), 2);
    assert_eq!(h.count("turn.completed"), 1);
    assert_eq!(peer.message(1)["uuid"], second.turn_id.as_str());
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

// claude adapter — attachment delivery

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
    assert_eq!(opened["payload"]["options"], json!([{ "decision": "decline", "label": "Decline" }, { "decision": "accept", "label": "Approve" }]));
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
        let options =
            CanUseToolOptions { description: Some("Remove x".to_owned()), decision_reason: reason.map(str::to_owned), ..asked("toolu_1", "req-1") };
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

/// Answers the open request while `op` runs in the peer; what [`assert_settled_before`] reads.
fn answer_during(op: &'static str, h: &Harness, peer: &ScriptedQuery, request_id: String) -> Promise<Result<()>> {
    let (adapter, answered) = (h.adapter.clone(), Deferred::new());
    let answer = answered.promise();
    let run = move || {
        let accepted = adapter.respond_to_approval(THREAD, &request_id, ApprovalDecision::Accept, Default::default());
        rt::spawn(async move { answered.resolve(accepted.await) }).detach();
    };
    peer.on_call.replace(Some((op, Box::new(run))));
    answer
}
/// The adapter had settled the request before the call of [`answer_during`].
async fn assert_settled_before(answer: Promise<Result<()>>) {
    let refused = soon("the peer's call", String::new, answer).await.expect_err("the request was still open");
    assert!(refused.message().contains("Unknown pending approval request"), "{refused}");
}

/// "a stop settles the open request as cancel BEFORE it closes the query"
#[rt::test(paused)]
async fn a_stop_settles_the_open_request_before_it_closes_the_query() {
    let OpenApproval { h, peer, decision, request_id } = open_approval().await;
    let before = h.seen();
    let answer = answer_during("close", &h, &peer, request_id);
    h.stop_session().await;
    assert_settled_before(answer).await;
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
    let OpenApproval { h, peer, request_id, .. } = open_approval().await;
    let before = h.seen();
    // An open prompt would deadlock Stop on a transport that it blocks.
    let answer = answer_during("interrupt", &h, &peer, request_id);
    let interrupt = h.adapter.interrupt_turn(THREAD, None);
    assert_settled_before(answer).await;
    drain().await;
    let resolved = h.event_after("request.resolved", before).expect("the card is cancelled");
    assert_eq!(resolved["payload"]["decision"], "cancel");

    // The receipt was empty, so the session survives once the turn settles.
    peer.emit(success_result());
    soon("the interrupt", String::new, interrupt).await.unwrap();
    assert!(h.has_session());
    h.close().await;
}

/// Over the real SDK: how many of several open requests are answered before a Stop's interrupt. The orders are the ones the TypeScript's callbacks,
/// the SDK and `settlePendingRequests` give (measured).
#[rt::test(paused)]
async fn a_stop_with_several_open_requests_answers_as_many_before_the_interrupt() {
    let approval = json!({ "subtype": "can_use_tool", "tool_name": "Bash", "input": {}, "tool_use_id": "t" });
    let question = json!({
        "subtype": "can_use_tool", "tool_name": "AskUserQuestion", "tool_use_id": "t",
        "input": { "questions": [{ "header": "H", "question": "Which?", "options": [], "multiSelect": false }] }
    });
    let dialog = json!({ "subtype": "request_user_dialog", "dialog_kind": "resume_return", "payload": {} });
    for (open, want) in [
        ("a", "interrupt 0"),
        ("q", "interrupt 0"),
        ("d", "interrupt 0"),
        ("aa", "0 interrupt 1"),
        ("aq", "0 interrupt 1"),
        ("qq", "interrupt 0 1"),
        ("dd", "interrupt 0 1"),
        ("aaa", "0 1 interrupt 2"),
        ("qqq", "0 interrupt 1 2"),
        ("ddd", "0 interrupt 1 2"),
    ] {
        let h = harness().await;
        h.start().await;
        let cli: Rc<RefCell<Option<Rc<FakeCli>>>> = Rc::default();
        let started = cli.clone();
        let of = h.session_options();
        let options = Options {
            can_use_tool: of.can_use_tool,
            on_user_dialog: of.on_user_dialog,
            supported_dialog_kinds: of.supported_dialog_kinds,
            path_to_claude_code_executable: Some("/x/claude".into()),
            spawn_claude_code_process: Some(FakeCli::spawner(move |cli| *started.borrow_mut() = Some(cli.clone()), |_, _| {})),
            ..Options::default()
        };
        let query = claude_sdk::query(QueryParams { prompt: Prompt::never(), options }).unwrap();
        let cli = cli.take().unwrap();
        for (n, kind) in open.char_indices() {
            let request = match kind {
                'a' => &approval,
                'q' => &question,
                _ => &dialog,
            };
            cli.send(&json!({ "type": "control_request", "request_id": n.to_string(), "request": request }));
        }
        drain().await;
        assert_eq!(h.count("request.opened") + h.count("user-input.requested"), open.len(), "{open}");
        let before = cli.frames().len();
        // As `settle_pending_requests` and its caller, in a task of its own: the test's body does not take its turns with the tasks.
        let (adapter, asks) = (h.adapter.clone(), query.clone());
        rt::spawn(async move {
            for (n, kind) in open.char_indices() {
                let id = n.to_string();
                let settled = match kind {
                    'a' => adapter.respond_to_approval(THREAD, &id, ApprovalDecision::Cancel, Default::default()),
                    _ => adapter.respond_to_user_input(THREAD, &id, Map::new(), Default::default()),
                };
                settled.await.unwrap();
                after_microtasks(1).await;
            }
            after_microtasks(1).await;
            asks.interrupt().detach();
        })
        .detach();
        drain().await;
        let frames = cli.frames();
        let said: Vec<&str> = frames[before..].iter().map(|f| f["request"]["subtype"].as_str().or(f["response"]["request_id"].as_str()).unwrap()).collect();
        assert_eq!(said.join(" "), want, "{open}");
        query.close();
        h.close().await;
    }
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
    assert_eq!(
        peer.calls.borrow()[before..],
        [("stopTask", json!("wvg2ao9ra"))],
        "no interrupt, no close: the turn and the other tasks keep running"
    );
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

// claude adapter — stopped subagents stay resumable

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

// claude adapter — a card nobody answered is withdrawn
//
// Nobody answered a card that teardown settles, so its row is marked `withdrawn`, once: "Request cancelled" / "Question cancelled", not "Approval
// resolved" / "User input submitted".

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

    // A crashed session is indistinguishable from a fresh one.
    let before = h.query_options.borrow().len();
    h.send("two").await;
    assert!(h.has_session());
    let resumed = h.query_options.borrow()[before..].last().map(|options| (options.resume.clone(), options.session_id.clone()));
    assert_eq!(resumed, Some((Some(NATIVE.to_owned()), None)), "the new query must resume the native session");
    h.close().await;
}

/// The conversation the resuming and rewinding tests are on.
const CONVERSATION: &str = "b46b654b-57bb-40e4-8c82-d3536bd06a28";

/// `START`, resumed from the picker: the cursor names the conversation and nothing else.
fn resuming() -> StartSessionInput {
    StartSessionInput { resume_cursor: Some(resume_cursor_for(AgentAdapterId::Claude, THREAD, CONVERSATION)), ..start() }
}

/// "the create-time cursor resumes, and its first turn refreshes it"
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

    // The turn runs, and the cursor it returns is the full shape: the fields the minimal form omits are the adapter's to fill in.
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

    // A pending approval pauses the watchdog: a turn waiting on a human is not a stalled turn.
    let _asking = peer.ask("Bash", json!({ "command": "ls" }), asked("t", "req-w"));
    h.wait_for("request.opened").await;

    // The window really has elapsed, and the turn really is silent...
    h.advance(11 * 60_000).await;
    drain().await;
    // ...but a turn waiting on a human is not a stalled turn.
    assert!(h.has_session(), "paused, not cancelled");
    assert!(!silent());

    h.approve("req-w", ApprovalDecision::Decline, Default::default()).await;
    drain().await;
    h.advance(11 * 60_000).await;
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
fn rewind_to(first_removed: &str, dropped: &[&str], retained: &[&str]) -> RollbackTarget {
    let owned = |ids: &[&str]| ids.iter().map(|id| (*id).to_owned()).collect();
    RollbackTarget { first_removed_turn_id: first_removed.to_owned(), dropped_turn_ids: owned(dropped), retained_turn_ids: owned(retained) }
}
/// The session the last query resumes.
fn last_resume(h: &Harness) -> Option<String> {
    h.query_options.borrow().last().unwrap().resume.clone()
}
async fn rollback_error(h: &Harness, turns: i64, target: RollbackTarget) -> String {
    h.adapter.rollback_thread(THREAD, turns, target).await.unwrap_err().message().to_owned()
}

/// "rolling back every turn starts a fresh session rather than forking"
#[rt::test(paused)]
async fn rolling_back_every_turn_starts_a_fresh_session() {
    let (options, forks, ids) = two_turn_worker(true);
    let h = make_harness(options).await;
    two_turns(&h).await;
    ids.replace(started_turn_ids(&h));
    let known = ids.borrow().clone();
    let [first, second] = known.as_slice() else { panic!("{known:?}") };
    let before = h.query_options.borrow().len();
    h.adapter.rollback_thread(THREAD, 2, rewind_to(first, &[first, second], &[])).await.unwrap();
    assert_eq!(snapshot_turn_ids(&h).await, [] as [&str; 0]);
    let restarted = h.query_options.borrow()[before..].last().unwrap().clone();
    assert_eq!(restarted.resume, None);
    assert!(restarted.session_id.is_some());
    assert_eq!(forks_of(&forks), []);
    h.close().await;
}

/// "rejects a non-integer rewind"
#[rt::test(paused)]
async fn a_rewind_of_no_turn_is_refused() {
    let h = harness().await;
    h.start().await;
    assert!(rollback_error(&h, 0, rewind_to("t1", &["t1"], &[])).await.contains("integer >= 1"));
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
    let result = h.adapter.start_rewound_session(input, rewind_to("t2", &["t2"], &["t1"])).await.unwrap();
    let launches =
        h.query_options.borrow().iter().filter(|options| options.persist_session != Some(false)).map(|o| o.resume.clone()).collect::<Vec<_>>();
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

    // Two of this session's two turns would be a fresh session. The id says only the second one goes.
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

/// "probes without authenticating and publishes the shape"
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
    // `/compact` is synthesised for every provider that can serve it.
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
    assert!(str_of(&snapshot["message"]).contains("2.0.1 is below"));
    assert!(probes(&h).is_empty());
    h.close().await;
}

// claude adapter — stops, compaction, rewinds and probes

/// "a session-scoped Stop with no running turn stops the background work"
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

    // `/interrupt` is addressed to the SESSION and is valid with no turn running: it is the only way to stop background work.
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

/// "naming a turn that is not running is still a no-op"
#[rt::test(paused)]
async fn naming_a_turn_that_is_not_running_is_a_no_op() {
    let h = harness().await;
    let peer = h.start().await;
    h.adapter.interrupt_turn(THREAD, Some("some-other-turn")).await.unwrap();
    assert!(!peer.closed.get());
    assert!(h.has_session());
    h.close().await;
}

/// "an already-aborted host signal still stops everything"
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

/// "a compaction that never settles is bounded, not a permanent wedge"
#[rt::test(paused)]
async fn a_compaction_that_never_settles_is_bounded() {
    let h = harness().await;
    let peer = h.start().await;
    let compaction = h.adapter.compact(THREAD);
    peer.next_turn().await;
    // The CLI keeps the turn alive and never emits a terminal `result`.
    h.advance(10 * 60_000).await;
    let refused = soon("the compaction's refusal", String::new, compaction).await.unwrap_err();
    assert!(refused.message().contains("timed out"), "{refused}");
    drain().await;
    assert!(h.events_of("runtime.warning").iter().any(|event| str_of(&event["payload"]["message"]).contains("compacting")));
    h.close().await;
}

/// "a stop while the compaction is still being sent ends it"
#[rt::test(paused)]
async fn a_stop_while_the_compaction_is_still_being_sent_ends_it() {
    let project = temp_dir("orq-skill-");
    let h = harness().await;
    h.start_with(StartSessionInput { cwd: project.path().to_owned(), ..start() }).await;
    h.settle_files().await;
    // The send reads the project's skills before it opens a turn. This one is a FIFO: opening its writing end waits for that read, which then
    // waits for the writer to close.
    sync::mkdir(&project.join(".claude/skills/held"), MkdirOptions::RECURSIVE).unwrap();
    let skill = project.join(".claude/skills/held/SKILL.md");
    rt::process::exec_file_sync("mkfifo", &[&skill], Default::default()).unwrap();
    let compaction = h.adapter.compact(THREAD);
    let reading = rt::fs::open(&skill, "w").await.unwrap();
    h.adapter.interrupt_turn(THREAD, None).await.unwrap();
    reading.close().await.unwrap();
    let refused = soon("the compaction's end", String::new, compaction).await.unwrap_err();
    assert!(refused.message().contains("no longer running"), "{refused}");
    h.close().await;
}

/// "a rewind during a live turn keeps the right number of turns"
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
    // A third turn that is still RUNNING: `turnStartMessageIds` now leads `turns` by one.
    h.turn("three").await;
    drain().await;
    boundaries.replace(started_turn_ids(&h));
    assert_eq!(boundaries.borrow().len(), 3);

    let known = boundaries.borrow().clone();
    let [first, second, third] = known.as_slice() else { panic!("{known:?}") };
    h.adapter.rollback_thread(THREAD, 1, rewind_to(third, &[third], &[first, second])).await.unwrap();
    // Three boundaries minus one rewound turn: two retained.
    assert_eq!(snapshot_turn_ids(&h).await.len(), 2);
    h.close().await;
}

/// "a rewind across a compaction refuses BEFORE forking"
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

    let known = ids.borrow().clone();
    let [first, second] = known.as_slice() else { panic!("{known:?}") };
    let refused = rollback_error(&h, 1, rewind_to(second, &[second], &[first])).await;
    assert!(refused.contains("compacted after that turn"), "{refused}");
    assert_eq!(forks_of(&forks), [], "no orphan fork session may be created by a doomed rewind");
    assert!(h.has_session());
    h.close().await;
}

/// "a redelivered question does not open a second card"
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
    // BOTH deliveries settle.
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

/// "an undeclared dialog kind is not answered at all"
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

/// "the probe runs under the account home when one is named"
#[rt::test(paused)]
async fn the_probe_runs_under_the_account_home_when_one_is_named() {
    let h = harness().await;
    h.adapter.refresh_snapshot(RefreshSnapshotInput { home: Some(start().home), ..in_project() }).await.unwrap();
    assert_eq!(probes(&h).last().unwrap().env.as_ref().unwrap()["CLAUDE_CONFIG_DIR"], "/homes/acc-1/home");
    h.close().await;
}

/// "two probes with different keys do not share one in-flight result"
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

/// "two projects scanned at once both keep their overlay"
#[rt::test(paused)]
async fn two_projects_scanned_at_once_both_keep_their_overlay() {
    let h = harness().await;
    let scan = |cwd: &str| h.adapter.refresh_snapshot(RefreshSnapshotInput { cwd: Some(cwd.to_owned()), ..Default::default() });
    let (project, other) = (scan("/work/project"), scan("/work/other"));
    project.await.unwrap();
    other.await.unwrap();
    let wide = h.adapter.refresh_snapshot(Default::default()).await.unwrap();
    let mut cwds: Vec<_> = wide.workspace_snapshots.unwrap_or_default().into_iter().map(|entry| entry.cwd).collect();
    cwds.sort();
    assert_eq!(cwds, ["/work/other", "/work/project"]);
    h.close().await;
}

/// "a cursor naming another thread is rejected"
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
/// The runtime mode is the only authority: the `claude` registry row's terminal argv (`--dangerously-skip-permissions …`) must never reach this
/// start, or the permission chip does nothing.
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

// claude adapter — a resumed thread has a timeline

fn capitals() -> Vec<Value> {
    vec![user_row("turn-a", "what is the capital of France?"), assistant_row("asst-a"), user_row("turn-b", "and of Spain?"), assistant_row("asst-b")]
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

// Background shells

const SHELL_TASK: &str = "bvf4wz8g5";
const SHELL_TOOL_USE: &str = "toolu_01St";
const SHELL_ITEM: &str = "bgshell:bvf4wz8g5";
/// How often a tail polls its file.
const POLL_MS: i64 = 750;

/// A chat whose CLI runs in a box whose files are those below `root` (this machine's own at the same paths are not the box's).
struct BoxChat {
    options: HarnessOptions,
    start: StartSessionInput,
    local: Rc<LocalBoxConnection>,
    /// The link is up and nothing answers.
    silent: Rc<Cell<bool>>,
    /// A file read brings its first bytes and then nothing.
    stalling: Rc<Cell<bool>>,
    /// Such a read has begun.
    stalled: Promise<()>,
}
/// Such a chat on the account home `config_dir`.
fn box_chat(root: &str, config_dir: &str) -> BoxChat {
    let home = path::join(&[root, "box-user"]);
    let shell = write_login_shell(&home);
    write_executable(&path::join(&[&home, ".local/bin/claude"]), "#!/bin/sh\necho \"9.9.9 (stand-in)\"\n");
    let sys = BoxSysInfoOverrides { home: Some(home), shell: Some(shell), agent_path: Some("/opt/orq-agent".into()), ..Default::default() };
    box_chat_on(local_box_connection(LocalBoxConnectionOptions { sys, ..Default::default() }), root, config_dir)
}

const WINDOWS_HOME: &str = r"C:\Users\dev";
/// [`box_chat`] in a Windows box, which maps this machine's paths to below `C:\orq`.
fn windows_box_chat(root: &str, config_dir: &str) -> BoxChat {
    let sys = BoxSysInfoOverrides {
        os: Some(BoxOs::Win32),
        home: Some(WINDOWS_HOME.to_owned()),
        agent_path: Some(r"C:\orq\orq-agent.exe".to_owned()),
        ..Default::default()
    };
    let paths = Some(BoxPathMap::WindowsPrefix { prefix: r"C:\orq".to_owned() });
    let local = local_box_connection(LocalBoxConnectionOptions { sys, paths, ..Default::default() });
    let exec = local.exec.borrow().clone();
    local.exec.replace(Rc::new(move |options| {
        // PowerShell's PATH, `where.exe claude` and `claude --version`.
        let said = match options.command.as_str() {
            "powershell.exe" => r"C:\Windows".to_owned(),
            "where.exe" => format!(r"{WINDOWS_HOME}\claude.exe"),
            _ => "9.9.9 (stand-in)".to_owned(),
        };
        exec(BoxExecOptions { command: "/bin/echo".to_owned(), args: vec![said], ..Default::default() })
    }));
    let answer = local.request.borrow().clone();
    // The directories of a Windows path are not made on this machine.
    local.request.replace(Rc::new(move |method, params, options| {
        if method == "agent.ensurePaths" { Box::pin(async { Ok(Value::Null) }) } else { answer(method, params, options) }
    }));
    box_chat_on(local, root, config_dir)
}

fn box_chat_on(local: Rc<LocalBoxConnection>, root: &str, config_dir: &str) -> BoxChat {
    let silent = Rc::new(Cell::new(false));
    let (quiet, answer) = (silent.clone(), local.request.borrow().clone());
    // A box that does not answer: the request ends with its own time limit, or later than a tail's read may take.
    local.request.replace(Rc::new(move |method, params, options| {
        if !quiet.get() {
            return answer(method, params, options);
        }
        let within = options.timeout_ms.is_some_and(|limit| limit < 5_000);
        Box::pin(async move { if within { Err(rt::Error::new(format!("{method} timed out")).with_code("TIMEOUT")) } else { std::future::pending().await } })
    }));
    let (stalling, begun) = (Rc::new(Cell::new(false)), Deferred::new());
    let (stalls, stalled, read) = (stalling.clone(), begun.promise(), local.read_file.borrow().clone());
    local.read_file.replace(Rc::new(move |path, options| {
        if !stalls.get() {
            return read(path, options);
        }
        let first = read(path, BoxReadFileOptions { length: Some(4), ..options.clone() });
        let begun = begun.clone();
        Box::pin(async move {
            let stream = PassThrough::new();
            if let Some(signal) = &options.signal {
                let aborted = stream.clone();
                signal.on_abort(move |_| aborted.destroy());
            }
            let mut chunks = first.await?.iter();
            while let Some(chunk) = chunks.next().await {
                stream.write(chunk?);
            }
            begun.resolve(());
            Ok(stream.into())
        })
    }));
    let connection = redirected_box_connection(rooted_reads_box_connection(local.clone(), root), &path::join(&[root, "writes"]));
    let host_box = HostThreadBox {
        box_id: connection.box_id().to_owned(),
        socket_path: "/nonexistent/relay.sock".to_owned(),
        sys: (*connection.sys()).clone(),
        paths: connection.paths(),
        ..Default::default()
    };
    let connector: BoxConnector = Rc::new(move |_, _| {
        let connection = connection.clone();
        Box::pin(async move { Ok(connection as Rc<dyn BoxConnection>) })
    });
    let tokens = recording_tokens(AgentTokenGrant { access_token: "t".to_owned(), expires_at: None, extra: None });
    let appdir = path::join(&[root, "appdir"]);
    let boxes = AgentHostBoxesOptions::new(&appdir, Some(connector), tokens, recording_sync(), Rc::new(DebugLines::default()));
    BoxChat {
        options: HarnessOptions {
            boxes: Some(create_agent_host_boxes(boxes)),
            attachments_dir: Some(path::join(&[root, "attachments"])),
            ..Default::default()
        },
        start: StartSessionInput { home: account_home(config_dir), box_: Some(host_box), ..start() },
        local,
        silent,
        stalling,
        stalled,
    }
}

/// What a turn that runs the suites in a background shell emits: the call, the task, and the placeholder result naming the output file.
async fn background_shell(output_file: &str) -> (Harness, Rc<ScriptedQuery>) {
    background_shell_of(output_file, HarnessOptions::default(), start()).await
}
async fn background_shell_of(output_file: &str, options: HarnessOptions, start: StartSessionInput) -> (Harness, Rc<ScriptedQuery>) {
    let h = make_harness(options).await;
    let peer = h.start_with(start).await;
    h.turn("run the suites in the background").await;
    peer.emit(json!({
        "type": "stream_event",
        "uuid": "u-bash",
        "session_id": "sess-1",
        "parent_tool_use_id": null,
        "event": {
            "type": "content_block_start",
            "index": 0,
            "content_block": {
                "type": "tool_use",
                "id": SHELL_TOOL_USE,
                "name": "Bash",
                "input": { "command": "pnpm -r test", "description": "Run the suites", "run_in_background": true }
            }
        }
    }));
    peer.emit(json!({
        "type": "system",
        "subtype": "task_started",
        "task_id": SHELL_TASK,
        "tool_use_id": SHELL_TOOL_USE,
        "description": "Run the suites",
        "is_backgrounded": true,
        "task_type": "local_bash",
        "session_id": "sess-1",
        "uuid": "u-task"
    }));
    let started = h.wait_for("task.started").await;
    assert_eq!(started["payload"]["isBackgrounded"], true);
    drain().await;
    assert!(
        h.events_of("item.started").iter().any(|event| event["itemId"] == SHELL_ITEM),
        "the shell gets its own row, or the drill-in has nothing to show"
    );
    let placeholder = format!(
        "Command running in background with ID: {SHELL_TASK}. Output is being written to: {output_file}. You will be notified when it completes. To \
         check interim output, use Read on that file path."
    );
    peer.emit(json!({
        "type": "user",
        "uuid": "u-launch",
        "session_id": "sess-1",
        "parent_tool_use_id": null,
        "message": {
            "role": "user",
            "content": [{ "type": "tool_result", "tool_use_id": SHELL_TOOL_USE, "is_error": false, "content": placeholder }]
        }
    }));
    drain().await;
    (h, peer)
}
fn shell_completed(output_file: &str) -> Value {
    json!({
        "type": "system",
        "subtype": "task_notification",
        "task_id": SHELL_TASK,
        "tool_use_id": SHELL_TOOL_USE,
        "status": "completed",
        "output_file": output_file,
        "summary": "Background command \"Run the suites\" completed (exit code 0)",
        "session_id": "sess-1",
        "uuid": "u-note"
    })
}
/// The shell's output among some events.
fn shell_deltas(events: &[Value]) -> Vec<&str> {
    let deltas = events.iter().filter(|event| event["type"] == "content.delta" && event["itemId"] == SHELL_ITEM);
    deltas.map(|event| str_of(&event["payload"]["delta"])).collect()
}
fn append(file: &str, text: &str) {
    sync::append_file(file, text).unwrap();
}

/// "tails the CLI's output file and drains it BEFORE the completion bookend"
#[rt::test(paused)]
async fn a_background_shells_output_is_tailed_and_drained_before_its_completion() {
    let dir = temp_dir("orq-bgshell-");
    let output = dir.write("bvf4wz8g5.output", "");
    let (h, peer) = background_shell(&output).await;

    // The file grows between polls; each poll ships only what was appended.
    append(&output, "ok 1 - first\n");
    let seen = h.seen();
    h.settle_files().await;
    h.advance(POLL_MS).await;
    let first = h.wait_for_after("content.delta", seen).await;
    assert_eq!(first["itemId"], SHELL_ITEM);
    assert_eq!(first["agentId"], SHELL_TASK);
    assert_eq!(first["payload"]["streamKind"], "command_output");
    assert_eq!(first["payload"]["delta"], "ok 1 - first\n");

    append(&output, "ok 2 - second\n");
    let seen = h.seen();
    h.settle_files().await;
    h.advance(POLL_MS).await;
    let second = h.wait_for_after("content.delta", seen).await;
    assert_eq!(second["payload"]["delta"], "ok 2 - second\n", "only the appended bytes");

    // The last lines land after the final poll and before the notification: without the drain they would arrive after `item.completed`, which is
    // where ingestion closes the item's output buffer, and be lost.
    append(&output, "# pass 2\n");
    let seen = h.seen();
    peer.emit(shell_completed(&output));
    let completed = h.wait_for_after("task.completed", seen).await;
    assert_eq!(completed["payload"]["exitCode"], 0);

    let tail = h.events.borrow()[seen..].to_vec();
    let kinds = types(&tail);
    let last_delta = kinds.iter().rposition(|kind| *kind == "content.delta").unwrap_or_else(|| panic!("expected a drained delta, saw {kinds:?}"));
    let at = |kind: &str| kinds.iter().position(|seen| *seen == kind).unwrap();
    assert!(at("item.completed") > last_delta, "the drain must precede the item's bookend: {kinds:?}");
    assert!(at("task.completed") > at("item.completed"));
    assert_eq!(shell_deltas(&tail)[0], "# pass 2\n");

    // The tail is over: a later poll adds nothing, even if the file grows.
    append(&output, "late\n");
    let after = h.seen();
    h.settle_files().await;
    h.advance(POLL_MS).await;
    h.settle_files().await;
    assert_eq!(h.events.borrow()[after..], [] as [Value; 0]);
    h.close().await;
}

// Real transcript races: a file operation is held, and does what it does once let go.

/// A held file operation: the `nth` call of a name on a file, counted from when the gate was made.
struct Gate {
    file: String,
    call: &'static str,
    left: Cell<usize>,
    parked: Deferred<()>,
    released: Deferred<Result<()>>,
}
impl Gate {
    /// Resolves once the operation has come.
    async fn parked(&self) {
        soon("the held file operation", String::new, self.parked.promise()).await;
    }
    fn release(&self) {
        self.released.resolve(Ok(()));
    }
    /// Lets the operation go, to fail.
    fn fail(&self, error: Error) {
        self.released.resolve(Err(error));
    }
}
thread_local!(static GATES: RefCell<Vec<Rc<Gate>>> = const { RefCell::new(Vec::new()) });

/// Holds the `nth` opening from now on of a transcript: at its `stat`, which is what every reader of one does first with what it opened.
fn hold_open(file: &str, nth: usize) -> Rc<Gate> {
    hold(file, "fstat", nth)
}
/// Holds the first read from now on of a file, whoever waits for its bytes still waiting.
fn hold_read(file: &str) -> Rc<Gate> {
    hold(file, "read", 1)
}
fn hold(file: &str, call: &'static str, nth: usize) -> Rc<Gate> {
    let gate = Rc::new(Gate { file: file.to_owned(), call, left: Cell::new(nth), parked: Deferred::new(), released: Deferred::new() });
    GATES.with_borrow_mut(|gates| gates.push(gate.clone()));
    let held = hold_file_calls(|call, fd| {
        let file = sync::readlink(&format!("/proc/self/fd/{fd}")).unwrap_or_default();
        let gates = GATES.with_borrow(Clone::clone);
        let waits: Vec<_> = gates
            .iter()
            .filter(|gate| gate.call == call && gate.file == file && gate.left.get() > 0)
            .filter(|gate| {
                gate.left.set(gate.left.get() - 1);
                gate.left.get() == 0
            })
            .map(|gate| {
                gate.parked.resolve(());
                gate.released.promise()
            })
            .collect();
        async move {
            for wait in waits {
                wait.await?;
            }
            Ok(())
        }
        .boxed_local()
    });
    // For the rest of the test, whose thread this is.
    std::mem::forget(held);
    gate
}

/// "a poll whose read is in flight when the shell completes lands its bytes before the completion, once"
#[rt::test(paused)]
async fn a_poll_in_flight_when_the_shell_completes_lands_before_the_completion_once() {
    let dir = temp_dir("orq-bgshell-");
    let output = dir.write("bvf4wz8g5.output", "");
    let (h, peer) = background_shell(&output).await;

    // The poll is reading the last lines when the completion frame arrives: held there, its answer still owed.
    append(&output, "# pass 2\n");
    let gate = hold_read(&output);
    h.advance(POLL_MS).await;
    gate.parked().await;
    let seen = h.seen();
    peer.emit(shell_completed(&output));
    // The message loop runs on meanwhile: the drain must not finish the shell under the poll.
    drain().await;
    gate.release();
    h.wait_for_after("task.completed", seen).await;
    drain().await;

    let tail = h.events.borrow()[seen..].to_vec();
    assert_eq!(shell_deltas(&tail), ["# pass 2\n"], "once, never read twice from one offset");
    let kinds = types(&tail);
    let last_delta = kinds.iter().rposition(|kind| *kind == "content.delta");
    assert!(last_delta < kinds.iter().position(|kind| *kind == "item.completed"), "no chunk after the shell's bookend: {kinds:?}");
    h.close().await;
}

/// "a box chat lists no project skill of this machine"
#[rt::test(paused)]
async fn a_box_chat_lists_no_project_skill_of_this_machine() {
    let dir = temp_dir("orq-box-skills-");
    dir.write("workspace/.claude/skills/release/SKILL.md", "---\ndescription: Release\n---\nx\n");
    dir.write("workspace/project/.keep", "");
    let BoxChat { options, start, .. } = box_chat(&dir.join("box"), &dir.join("account"));
    let h = make_harness(HarnessOptions { init_commands: json!([]), ..options }).await;
    h.start_with(StartSessionInput { cwd: dir.join("workspace/project"), ..start }).await;
    assert_eq!(h.adapter.session_catalog(THREAD).await.unwrap().unwrap().skills, []);
    h.settle_files().await;
    assert_eq!(h.adapter.refresh_snapshot(RefreshSnapshotInput::default()).await.unwrap().workspace_snapshots, None);
    h.close().await;
}

/// "a box chat's output file is the box's, never this machine's at the same path"
#[rt::test(paused)]
async fn a_box_chats_output_file_is_the_boxs() {
    let dir = temp_dir("orq-bgshell-");
    let output = dir.write("bvf4wz8g5.output", "of this machine\n");
    let root = dir.join("box");
    let in_box = path::join(&[&root, &output]);
    sync::mkdir(&path::dirname(&in_box), MkdirOptions::RECURSIVE).unwrap();
    append(&in_box, "of the box\n");
    let BoxChat { options, start, local, silent, .. } = box_chat(&root, &dir.join("account"));
    let (h, peer) = background_shell_of(&output, options, start).await;

    // A link that is down, or up without an answer, says nothing about the file: the tail goes on when it is back.
    let seen = h.seen();
    for connected in [false, true] {
        local.set_connected(connected);
        silent.set(connected);
        h.advance(POLL_MS).await;
        drain().await;
        assert_eq!(h.events.borrow()[seen..], [] as [Value; 0]);
    }
    silent.set(false);
    h.advance(POLL_MS).await;
    let polled = h.wait_for_after("content.delta", seen).await;
    assert_eq!(polled["payload"]["delta"], "of the box\n");

    append(&in_box, "# pass 1\n");
    let seen = h.seen();
    peer.emit(shell_completed(&output));
    h.wait_for_after("task.completed", seen).await;
    assert_eq!(shell_deltas(&h.events.borrow()[seen..]), ["# pass 1\n"]);
    h.close().await;
}

/// "a box link that goes silent in the middle of a read of the output file does not end its tail"
#[rt::test(paused)]
async fn a_box_link_that_goes_silent_in_the_middle_of_a_read_does_not_end_the_tail() {
    let dir = temp_dir("orq-bgshell-");
    let (root, output) = (dir.join("box"), dir.join("bvf4wz8g5.output"));
    let in_box = path::join(&[&root, &output]);
    sync::mkdir(&path::dirname(&in_box), MkdirOptions::RECURSIVE).unwrap();
    append(&in_box, "ok 1\nok 2\n");
    let BoxChat { options, start, stalling, stalled, .. } = box_chat(&root, &dir.join("account"));
    let (h, _peer) = background_shell_of(&output, options, start).await;

    let seen = h.seen();
    stalling.set(true);
    h.advance(POLL_MS).await;
    stalled.await;
    drain().await;
    h.advance(3_000).await;
    drain().await;
    stalling.set(false);
    h.advance(2_000).await;
    let first = h.wait_for_after("content.delta", seen).await;
    assert_eq!(first["payload"]["delta"], "ok 1", "what had arrived is kept");
    let seen = h.events.borrow().iter().position(|event| *event == first).unwrap() + 1;
    let rest = h.wait_for_after("content.delta", seen).await;
    assert_eq!(rest["payload"]["delta"], "\nok 2\n");
    h.close().await;
}

/// "a Windows box's output file is tailed at the path the CLI abbreviated"
#[rt::test(paused)]
async fn a_windows_boxs_output_file_is_tailed_at_the_path_the_cli_abbreviated() {
    let dir = temp_dir("orq-bgshell-");
    dir.write("box/Users/dev/tasks/bvf4wz8g5.output", "of the box\n");
    let BoxChat { options, start, .. } = windows_box_chat(&dir.join("box"), &dir.join("account"));
    let (h, _peer) = background_shell_of(r"~\tasks\bvf4wz8g5.output", options, start).await;
    let seen = h.seen();
    h.advance(POLL_MS).await;
    let polled = h.wait_for_after("content.delta", seen).await;
    assert_eq!(polled["payload"]["delta"], "of the box\n");
    h.close().await;
}

/// "an unreadable output file says so once and stops, rather than polling forever"
#[rt::test(paused)]
async fn an_unreadable_output_file_says_so_once_and_stops() {
    let dir = temp_dir("orq-bgshell-");
    let missing = dir.join("never-created.output");
    let (h, _peer) = background_shell(&missing).await;
    let seen = h.seen();
    h.settle_files().await;
    h.advance(POLL_MS).await;
    let notice = h.wait_for_after("content.delta", seen).await;
    let notice = str_of(&notice["payload"]["delta"]);
    assert!(notice.contains("ENOENT") && notice.contains(&missing), "{notice}");

    let after = h.seen();
    h.settle_files().await;
    h.advance(POLL_MS).await;
    h.settle_files().await;
    assert_eq!(h.events.borrow()[after..], [] as [Value; 0], "one notice, never a stream of them");
    h.close().await;
}

// claude adapter — the context meter asks the CLI for its own /context accounting

/// "reads the window once the session is ready, before any turn has run"
#[rt::test(paused)]
async fn the_meter_is_read_once_the_session_is_ready() {
    let h = harness().await;
    let peer = h.start().await;
    let row = h.wait_for("thread.token-usage.updated").await;
    assert_eq!(peer.context_usage_calls.get(), 1);
    assert_eq!(
        peer.calls_of("getContextUsage")[0],
        json!({ "detail": "summary" }),
        "summary mode: it answers from the last response and makes no token-count call"
    );
    // Without the denominator, the opening turn shows a bare count and no ring.
    let usage = &row["payload"]["usage"];
    assert_eq!(usage["usedTokens"], 15_868);
    assert_eq!(usage["maxTokens"], 1_000_000);
    assert_eq!(usage["autoCompactAtTokens"], 967_000);
    assert_eq!(usage["compactsAutomatically"], true);
    h.close().await;
}

/// "refreshes after a result, attributing the row to the turn it was asked for"
#[rt::test(paused)]
async fn the_meter_refreshes_after_a_result_for_its_turn() {
    let h = harness().await;
    let peer = h.start().await;
    h.wait_for("thread.token-usage.updated").await;
    let turn = h.turn("do the thing").await;
    drain().await;
    let before = h.seen();
    peer.emit(system_init());
    peer.emit(success_result());
    h.wait_for("turn.completed").await;
    drain().await;

    assert_eq!(peer.context_usage_calls.get(), 2, "ready, then once per settled turn");
    let events = h.events.borrow()[before..].to_vec();
    let refreshed: Vec<_> = events.iter().filter(|event| event["type"] == "thread.token-usage.updated").collect();
    assert_eq!(refreshed.len(), 1, "the settled turn produced exactly one fresh reading");
    assert_eq!(refreshed[0]["payload"]["usage"]["usedTokens"], 16_868);
    assert_eq!(refreshed[0]["turnId"], turn.turn_id, "the row names the turn it was asked for, never the next one");
    // The result's `modelUsage[*].contextWindow` must not take the denominator back off the CLI's own resolved window.
    assert_eq!(refreshed[0]["payload"]["usage"]["maxTokens"], 1_000_000);
    h.close().await;
}

/// A turn on a CLI whose meter does not work, settled: it completes all the same.
async fn turn_without_meter(context_usage: ContextUsage) -> (Harness, Rc<ScriptedQuery>) {
    let h = make_harness(HarnessOptions { context_usage, ..Default::default() }).await;
    let peer = h.start().await;
    h.turn("do the thing").await;
    peer.emit(success_result());
    assert_eq!(h.wait_for("turn.completed").await["payload"]["state"], "completed");
    drain().await;
    (h, peer)
}

/// "a CLI that rejects the control request never fails the turn and never warns"
#[rt::test(paused)]
async fn a_cli_that_rejects_the_meter_request_never_fails_the_turn() {
    let (h, peer) = turn_without_meter(ContextUsage::Reject).await;
    assert!(peer.context_usage_calls.get() >= 1, "it was tried");
    let rows = [h.events_of("runtime.warning"), h.events_of("runtime.error")].concat();
    assert_eq!(rows, [] as [Value; 0], "an unavailable meter refresh is a debug line, never a row in the chat");
    h.close().await;
}

/// "an unanswered request expires on its own deadline rather than hanging the thread"
#[rt::test(paused)]
async fn an_unanswered_meter_request_expires_on_its_own_deadline() {
    let (h, _peer) = turn_without_meter(ContextUsage::Hang).await;
    h.advance(5_000).await;
    drain().await;
    assert_eq!(h.count("thread.token-usage.updated"), 0, "no answer, no reading, and no invented one");
    assert_eq!(h.count("runtime.error"), 0);
    h.close().await;
}

/// "an SDK with no getContextUsage at all degrades silently"
#[rt::test(paused)]
async fn an_sdk_without_the_meter_degrades_silently() {
    let (h, peer) = turn_without_meter(ContextUsage::Absent).await;
    assert_eq!(peer.context_usage_calls.get(), 0);
    assert_eq!(h.count("runtime.error"), 0);
    h.close().await;
}

// claude adapter — goals

/// The CLI session every goal test's frames name, so its transcript is `<id>.jsonl`.
const GOAL_SESSION: &str = "5e0c7a1d-2b3f-4c5d-8e9f-0a1b2c3d4e5f";

/// An account home of its own (`CLAUDE_CONFIG_DIR` is the home path in this harness) and, when there is content, the session's transcript in it.
struct GoalHome {
    dir: TempDir,
    transcript: String,
}
fn goal_home(content: Option<String>) -> GoalHome {
    let dir = temp_dir("orq-claude-goals-");
    let transcript = dir.join(&format!("projects/-work-project/{GOAL_SESSION}.jsonl"));
    sync::mkdir(&dir.join("projects/-work-project"), MkdirOptions { recursive: true, ..Default::default() }).unwrap();
    if let Some(content) = content {
        sync::write_file(&transcript, content).unwrap();
    }
    GoalHome { dir, transcript }
}
/// One whose session had a turn before.
fn used_goal_home() -> GoalHome {
    goal_home(Some(conversation_row("an earlier turn")))
}
impl GoalHome {
    fn start(&self) -> StartSessionInput {
        StartSessionInput { home: account_home(self.dir.path()), ..start() }
    }
    fn append(&self, text: &str) {
        append(&self.transcript, text);
    }
}

fn transcript_row(row: Value) -> String {
    let named = json!({ "uuid": format!("row-{}", random_uuid()), "sessionId": GOAL_SESSION });
    format!("{}\n", json::stringify(&with(named, row)))
}
fn goal_status(attachment: Value) -> String {
    transcript_row(json!({ "type": "attachment", "attachment": with(json!({ "type": "goal_status" }), attachment) }))
}
/// The row a set goal leaves.
fn goal_sentinel() -> String {
    goal_status(json!({ "met": false, "sentinel": true, "condition": "ship the release" }))
}
fn goal_met(iterations: i64) -> String {
    goal_status(json!({ "met": true, "condition": "ship the release", "iterations": iterations }))
}
fn conversation_row(text: &str) -> String {
    transcript_row(json!({ "type": "user", "message": { "role": "user", "content": text } }))
}
/// The `/goal` command's own output frame.
fn goal_output(text: &str) -> Value {
    json!({
        "type": "assistant",
        "message": {
            "id": format!("synthetic-{}", random_uuid()),
            "model": "<synthetic>",
            "role": "assistant",
            "type": "message",
            "stop_reason": "end_turn",
            "stop_sequence": null,
            "content": [{ "type": "text", "text": text }]
        },
        "parent_tool_use_id": null,
        "local_command_source": format!("<local-command-stdout>{text}</local-command-stdout>"),
        "local_command_run": { "command": "goal", "args": text.strip_prefix("Goal set: ").unwrap_or(text) },
        "session_id": GOAL_SESSION,
        "uuid": random_uuid()
    })
}
fn goal_task_started() -> Value {
    with(task_started("task-1", "local_agent"), json!({ "description": "Run the e2e suite", "session_id": GOAL_SESSION }))
}

fn goal_rows(h: &Harness, from: usize) -> Vec<Value> {
    h.events.borrow()[from..].iter().filter(|event| event["type"] == "thread.goal.updated").cloned().collect()
}
fn goal_changes(h: &Harness, from: usize) -> Vec<String> {
    goal_rows(h, from).iter().map(|row| str_of(&row["payload"]["change"]).to_owned()).collect()
}
async fn settled_goal(h: &Harness, from: usize, change: &str) -> Value {
    h.settle_files().await;
    drain().await;
    let goal = goal_rows(h, from).into_iter().next().unwrap_or_else(|| panic!("no goal row: {:?}", types(&h.events.borrow()[from..])));
    assert_eq!(goal["payload"]["change"], change);
    goal
}
/// Ends the running turn; resolves once it is settled.
async fn end_goal_turn(h: &Harness, peer: &ScriptedQuery) -> usize {
    let before = h.seen();
    peer.emit(success_result_of(GOAL_SESSION));
    h.wait_for_after("turn.completed", before).await;
    before
}

/// Starts, opens a turn and sets a goal on it; resolves once the set point is marked.
async fn goal_turn(h: &Harness, start: StartSessionInput) -> (Rc<ScriptedQuery>, SendTurnResult) {
    let peer = h.start_with(start).await;
    let turn = h.turn("/goal ship the release").await;
    peer.emit(system_init_of(GOAL_SESSION));
    let before = h.seen();
    peer.emit(goal_output("Goal set: ship the release"));
    let set = h.wait_for_after("thread.goal.updated", before).await;
    assert_eq!(set["payload"]["change"], "set");
    h.settle_files().await;
    (peer, turn)
}

/// "declares the provider-command goal surface "
#[rt::test(paused)]
async fn the_goal_surface_is_the_providers_command() {
    let h = harness().await;
    assert_eq!(
        json::to_value(&h.adapter.capabilities().goals),
        json!({ "command": "provider", "actions": ["continue", "clear"], "continuesAcrossTurns": false })
    );
    h.close().await;
}

/// "reads the transcript after a result: a met goal is `achieved`, after the turn's own events"
#[rt::test(paused)]
async fn a_met_goal_is_achieved_after_the_turns_own_events() {
    let home = used_goal_home();
    let h = harness().await;
    let (peer, turn) = goal_turn(&h, home.start()).await;

    // What the CLI writes at the turn end that met the goal: nothing on stdout.
    let met = json!({
        "met": true,
        "condition": "ship the release",
        "reason": "everything is green",
        "iterations": 2,
        "durationMs": 90_000,
        "tokens": 4_200
    });
    home.append(&(goal_sentinel() + &goal_status(met)));
    let before = h.seen();
    peer.emit(success_result_of(GOAL_SESSION));
    let achieved = h.wait_for_after("thread.goal.updated", before).await;
    let payload = &achieved["payload"];
    assert_eq!(payload["change"], "achieved");
    assert_eq!(payload["goal"], Value::Null);
    assert_eq!(payload["previous"]["status"], "complete");
    assert_eq!(payload["previous"]["rounds"], 2);
    assert_eq!(payload["previous"]["elapsedMs"], 90_000);
    assert_eq!(payload["previous"]["tokensUsed"], 4_200);
    assert_eq!(achieved["turnId"], turn.turn_id, "the turn that met it");
    let events = h.events.borrow()[before..].to_vec();
    let at = |kind: &str| types(&events).iter().position(|seen| *seen == kind).unwrap();
    assert!(at("turn.completed") < at("thread.goal.updated"), "the turn settles first: {:?}", types(&events));
    h.close().await;
}

/// "a row of the goal's previous run, behind the set point, never ends the new run"
#[rt::test(paused)]
async fn a_row_of_the_goals_previous_run_never_ends_the_new_one() {
    let home = goal_home(Some(goal_sentinel() + &goal_met(5)));
    let h = harness().await;
    let (peer, _) = goal_turn(&h, home.start()).await;
    home.append(&goal_sentinel());
    let before = end_goal_turn(&h, &peer).await;
    h.settle_files().await;
    assert_eq!(goal_rows(&h, before), [] as [Value; 0], "the old met row is behind the set point");
    h.close().await;
}

/// "still unmet with background work live at turn end is `waiting-background`; a throttled change is flushed by its timer"
#[rt::test(paused)]
async fn an_unmet_goal_waits_for_the_background_and_a_throttled_change_is_flushed() {
    let home = goal_home(None);
    let h = harness().await;
    let (peer, _) = goal_turn(&h, home.start()).await;
    peer.emit(goal_task_started());
    h.wait_for("task.started").await;

    let emitted = h.clock.now().get_time() as i64;
    let before = end_goal_turn(&h, &peer).await;
    let waiting = settled_goal(&h, before, "progress").await;
    assert_eq!(waiting["payload"]["goal"]["phase"], "waiting-background");
    // The task finishes and its notification turn ends with nothing in the background, inside the 30 s window, so the phase change is deferred.
    h.turn("go on").await;
    peer.emit(with(task_ended("task-1", "completed"), json!({ "session_id": GOAL_SESSION })));
    let before = end_goal_turn(&h, &peer).await;
    h.settle_files().await;
    assert_eq!(goal_rows(&h, before), [] as [Value; 0], "throttled, not dropped");
    h.advance(emitted + 29_999 - h.clock.now().get_time() as i64).await;
    drain().await;
    assert_eq!(goal_rows(&h, before), [] as [Value; 0], "never before the throttle window ends");
    h.advance(1).await;
    let flushed = h.wait_for_after("thread.goal.updated", before).await;
    assert_eq!(flushed["payload"]["change"], "progress");
    assert_eq!(flushed["payload"]["goal"].get("phase"), None, "nothing is in the background any more");
    h.close().await;
}

/// "a session dying with a goal read parked finishes its teardown before its recovery starts"
#[rt::test(paused)]
async fn a_dying_session_finishes_its_teardown_before_its_recovery_starts() {
    let home = used_goal_home();
    let h = harness().await;
    let (peer, _) = goal_turn(&h, home.start()).await;
    let gate = hold_open(&home.transcript, 1);
    let before = end_goal_turn(&h, &peer).await;
    gate.parked().await;
    // The CLI dies with the turn-end read parked: the teardown waits on it.
    peer.end_stream();
    drain().await;
    assert_eq!(h.event_after("session.exited", before), None, "still tearing down");

    let queries = h.query_options.borrow().len();
    let sending = h.adapter.send_turn(turn("carry on"));
    drain().await;
    assert_eq!(h.query_options.borrow().len(), queries, "no replacement starts while the old one is still exiting");

    gate.release();
    soon("the recovery", String::new, sending).await.unwrap();
    drain().await;
    let events = h.events.borrow()[before..].to_vec();
    let at = |kind: &str| types(&events).iter().position(|seen| *seen == kind).unwrap_or_else(|| panic!("no {kind}: {:?}", types(&events)));
    assert!(at("session.exited") < at("session.started"), "old exit first");
    assert_eq!(last_resume(&h).as_deref(), Some(GOAL_SESSION), "the recovery resumes the cursor the dead session last held: its onClosed ran first");
    h.close().await;
}

/// "a stop on a session already closing waits for all of its teardown"
#[rt::test(paused)]
async fn a_stop_on_a_closing_session_waits_for_all_of_its_teardown() {
    let home = used_goal_home();
    let h = harness().await;
    let (peer, _) = goal_turn(&h, home.start()).await;
    let gate = hold_open(&home.transcript, 1);
    let before = end_goal_turn(&h, &peer).await;
    gate.parked().await;
    peer.end_stream();
    drain().await;

    let stopping = h.adapter.stop_session(THREAD, StopSessionOptions::default());
    drain().await;
    assert!(!stopping.is_settled(), "not while the first teardown is still running");
    gate.release();
    soon("the stop", String::new, stopping).await.unwrap();
    drain().await;
    assert!(h.event_after("session.exited", before).is_some(), "fully exited when stop resolves");
    h.close().await;
}

/// "a met verdict the CLI writes ~100 ms AFTER its result is found by the re-read, stamped with the turn that ended"
#[rt::test(paused)]
async fn a_verdict_written_after_the_result_is_found_by_the_re_read() {
    let home = used_goal_home();
    let h = harness().await;
    let (peer, turn) = goal_turn(&h, home.start()).await;
    let before = end_goal_turn(&h, &peer).await;
    h.settle_files().await;
    assert_eq!(goal_rows(&h, before), [] as [Value; 0], "the walk at the result finds no verdict yet");
    // An SDK session's transcript write queue drains ~100 ms after `result`.
    home.append(&goal_status(json!({ "met": true, "condition": "ship the release", "reason": "all green", "iterations": 2 })));
    h.advance(300).await;
    let achieved = settled_goal(&h, before, "achieved").await;
    assert_eq!(achieved["turnId"], turn.turn_id, "stamped with the turn that ended");
    h.close().await;
}

/// "an impossible verdict landing only by the second re-read is `failed`"
#[rt::test(paused)]
async fn an_impossible_verdict_found_by_the_second_re_read_is_failed() {
    let home = used_goal_home();
    let h = harness().await;
    let (peer, turn) = goal_turn(&h, home.start()).await;
    let before = end_goal_turn(&h, &peer).await;
    h.settle_files().await;

    h.advance(300).await;
    h.settle_files().await;
    assert_eq!(goal_rows(&h, before), [] as [Value; 0], "not there at the first re-read either");
    let impossible = json!({ "met": false, "failed": true, "condition": "ship the release", "reason": "there is no repo", "iterations": 1 });
    home.append(&goal_status(impossible));
    h.advance(1_200).await;
    let failed = settled_goal(&h, before, "failed").await;
    assert_eq!(failed["payload"]["previous"]["lastCheck"], "there is no repo");
    assert_eq!(failed["turnId"], turn.turn_id);
    h.close().await;
}

/// "a new turn supersedes a pending re-read"
#[rt::test(paused)]
async fn a_new_turn_supersedes_a_pending_re_read() {
    let home = used_goal_home();
    let h = harness().await;
    let (peer, _) = goal_turn(&h, home.start()).await;
    let before = end_goal_turn(&h, &peer).await;
    h.settle_files().await;
    let next = h.turn("keep going").await;
    home.append(&goal_met(2));
    h.advance(1_500).await;
    h.settle_files().await;
    assert_eq!(goal_rows(&h, before), [] as [Value; 0], "the old retry cannot complete the new turn's goal");
    peer.emit(success_result_of(GOAL_SESSION));
    let achieved = h.wait_for_after("thread.goal.updated", before).await;
    assert_eq!(achieved["payload"]["change"], "achieved");
    assert_eq!(achieved["turnId"], next.turn_id, "the later turn reads the still-unconsumed verdict");
    h.close().await;
}

/// "a walk whose epoch moved before it started ends WITHOUT reading: its rows stay for the next walk"
#[rt::test(paused)]
async fn a_walk_whose_epoch_moved_ends_without_reading() {
    let home = used_goal_home();
    let h = harness().await;
    let peer = h.start_with(home.start()).await;
    h.turn("/goal ship the release").await;
    peer.emit(system_init_of(GOAL_SESSION));
    // A slow set-point read keeps the following walk queued. (Its place is the size the file had before the read, so what is appended meanwhile is
    // after it, as when only the closing of the file is slow.)
    let gate = hold_read(&home.transcript);
    peer.emit(goal_output("Goal set: ship the release"));
    h.wait_for("thread.goal.updated").await;
    gate.parked().await;
    let before = end_goal_turn(&h, &peer).await;
    peer.emit(json!({
        "type": "user",
        "message": { "role": "user", "content": "Stop hook feedback:\n[ship the release]: not yet" },
        "parent_tool_use_id": null,
        "session_id": GOAL_SESSION,
        "uuid": "u-feedback",
        "isSynthetic": true
    }));
    h.wait_for_after("thread.goal.updated", before).await;
    home.append(&goal_met(2));
    gate.release();
    h.settle_files().await;
    assert!(!goal_changes(&h, before).iter().any(|change| change == "achieved"));
    let next = h.turn("keep going").await;
    let before = end_goal_turn(&h, &peer).await;
    let achieved = settled_goal(&h, before, "achieved").await;
    assert_eq!(achieved["turnId"], next.turn_id);
    h.close().await;
}

/// "a read that fails ends its walk and hands off to the next waiting walk"
///
/// TS puts a directory in the transcript's place until the first walk's read has failed with EISDIR. Here a held read has the file open already, so
/// it is made to fail with that very error.
#[rt::test(paused)]
async fn a_read_that_fails_hands_off_to_the_next_waiting_walk() {
    let home = used_goal_home();
    let h = harness().await;
    let (peer, _) = goal_turn(&h, home.start()).await;
    let first = hold_open(&home.transcript, 1);
    let second = hold_open(&home.transcript, 2);
    end_goal_turn(&h, &peer).await;
    first.parked().await;
    let next = h.turn("keep going").await;
    let before = end_goal_turn(&h, &peer).await;
    first.fail(sync::read_file(home.dir.path()).unwrap_err());
    second.parked().await;
    home.append(&goal_met(1));
    second.release();
    h.settle_files().await;
    drain().await;
    let achieved = goal_rows(&h, before).into_iter().find(|row| row["payload"]["change"] == "achieved");
    let achieved = achieved.expect("the queued walk reads the next turn's verdict after the first read failed");
    assert_eq!(achieved["turnId"], next.turn_id);
    h.close().await;
}

/// "a stop mid-way through a multi-chunk walk still lands the verdict before session.exited"
#[rt::test(paused)]
async fn a_stop_mid_way_through_a_walk_still_lands_the_verdict() {
    let home = used_goal_home();
    let h = harness().await;
    let (peer, _) = goal_turn(&h, home.start()).await;
    let gate = hold_open(&home.transcript, 2);
    // A goal run writes well over 1 MiB since its set point: the verdict is in the walk's LAST chunk.
    home.append(&(conversation_row(&"x".repeat(64 * 1024)).repeat(40) + &goal_met(2)));
    let before = end_goal_turn(&h, &peer).await;
    gate.parked().await;
    // A deploy drain stops the session with chunk 2 of 3 in flight.
    let stopping = h.adapter.stop_session(THREAD, StopSessionOptions::default());
    drain().await;
    gate.release();
    soon("the stop", String::new, stopping).await.unwrap();
    h.wait_for_after("session.exited", before).await;
    let events = h.events.borrow()[before..].to_vec();
    let verdict = events.iter().position(|event| event["type"] == "thread.goal.updated" && event["payload"]["change"] == "achieved");
    let exit = events.iter().position(|event| event["type"] == "session.exited");
    assert!(verdict.is_some() && verdict < exit, "the verdict lands before the exit: {:?}", types(&events));
    h.close().await;
}

/// "two turn-end walks never interleave: a verdict keeps the turn that wrote it"
#[rt::test(paused)]
async fn two_turn_end_walks_never_interleave() {
    let home = used_goal_home();
    let h = harness().await;
    let (peer, turn) = goal_turn(&h, home.start()).await;
    let gate = hold_open(&home.transcript, 1);
    // Turn 1's delta: ~1.5 MiB of tool output, then the met row, in the second chunk of turn 1's walk.
    home.append(&(conversation_row(&"x".repeat(64 * 1024)).repeat(24) + &goal_met(1)));
    end_goal_turn(&h, &peer).await;
    gate.parked().await;
    // Turn 2 ends while turn 1's walk has not read a byte.
    let second = h.turn("and update the docs").await;
    let before = end_goal_turn(&h, &peer).await;
    gate.release();
    let achieved = h.wait_for_after("thread.goal.updated", before).await;
    assert_eq!(achieved["payload"]["change"], "achieved");
    assert_ne!(turn.turn_id, second.turn_id);
    assert_eq!(achieved["turnId"], turn.turn_id, "stamped with the turn whose end met it");
    h.close().await;
}

/// "a session that ends drops the waiting phase — unthrottled, before session.exited"
#[rt::test(paused)]
async fn a_session_that_ends_drops_the_waiting_phase() {
    let home = goal_home(None);
    let h = harness().await;
    let (peer, _) = goal_turn(&h, home.start()).await;
    peer.emit(goal_task_started());
    h.wait_for("task.started").await;
    let before = h.seen();
    peer.emit(success_result_of(GOAL_SESSION));
    let waiting = h.wait_for_after("thread.goal.updated", before).await;
    assert_eq!(waiting["payload"]["goal"]["phase"], "waiting-background");

    // Inside the 30 s window: an ordinary progress would be deferred.
    let before = h.seen();
    h.stop_session().await;
    h.wait_for_after("session.exited", before).await;
    let events = h.events.borrow()[before..].to_vec();
    let at = |kind: &str| types(&events).iter().position(|seen| *seen == kind).unwrap_or_else(|| panic!("no {kind}: {:?}", types(&events)));
    assert!(at("thread.goal.updated") < at("session.exited"));
    let ended = &events[at("thread.goal.updated")]["payload"];
    assert_eq!(ended["change"], "progress");
    assert_eq!(ended["goal"].get("phase"), None, "no background work outlives its process");
    assert_eq!(ended["goal"]["status"], "active", "the goal itself goes on, in the transcript");
    h.close().await;
}

// On resume, the transcript's goal against the thread's

fn ship() -> Value {
    json!({ "objective": "ship the release", "status": "active", "rounds": 0 })
}
fn knowing_ship(input: StartSessionInput) -> StartSessionInput {
    StartSessionInput { known_goal: Some(Some(json::from_value(ship()).unwrap())), ..input }
}
fn resuming_goal(home: &GoalHome) -> StartSessionInput {
    StartSessionInput { resume_cursor: Some(json!({ "threadId": THREAD, "resume": GOAL_SESSION })), ..home.start() }
}

/// "a slow scan never resurrects a goal the user cleared meanwhile"
#[rt::test(paused)]
async fn a_slow_scan_never_resurrects_a_goal_cleared_meanwhile() {
    let home = goal_home(Some(goal_sentinel()));
    let gate = hold_open(&home.transcript, 1);
    let h = harness().await;
    let peer = h.start_with(knowing_ship(resuming_goal(&home))).await;
    gate.parked().await;
    let before = h.seen();
    peer.emit(goal_output("Goal cleared: ship the release"));
    let cleared = h.wait_for_after("thread.goal.updated", before).await;
    assert_eq!(cleared["payload"]["change"], "cleared");
    gate.release();
    h.settle_files().await;
    assert_eq!(goal_changes(&h, before), ["cleared"], "the scan still reads the goal as running, and is moot");
    h.close().await;
}

/// "a goal the CLI re-arms but the thread lacks is `restored`"
#[rt::test(paused)]
async fn a_goal_the_cli_re_arms_but_the_thread_lacks_is_restored() {
    let home = goal_home(Some(goal_sentinel()));
    let h = harness().await;
    h.start_with(resuming_goal(&home)).await;
    let restored = h.wait_for("thread.goal.updated").await;
    assert_eq!(restored["payload"]["change"], "restored");
    assert_eq!(restored["payload"]["goal"], ship());
    assert_eq!(restored.get("turnId"), None);
    h.close().await;
}

/// "a missing transcript leaves the thread's goal alone, with a debug line"
#[rt::test(paused)]
async fn a_missing_transcript_leaves_the_threads_goal_alone() {
    let home = goal_home(None);
    let h = harness().await;
    h.start_with(knowing_ship(resuming_goal(&home))).await;
    h.settle_files().await;
    assert_eq!(goal_rows(&h, 0), [] as [Value; 0]);
    assert!(h.debug.0.borrow().iter().any(|line| line.contains("not there")), "{:?}", h.debug.0.borrow());
    h.close().await;
}

/// "a fresh session holds no goal: the thread's is `cleared`"
#[rt::test(paused)]
async fn a_fresh_session_clears_the_threads_goal() {
    let home = goal_home(None);
    let h = harness().await;
    h.start_with(knowing_ship(home.start())).await;
    settled_goal(&h, 0, "cleared").await;
    h.close().await;
}

/// "a lazy recovery compares with the goal the dead session last reported, not the one it started with"
#[rt::test(paused)]
async fn a_lazy_recovery_compares_with_the_goal_last_reported() {
    let home = goal_home(Some(goal_sentinel()));
    let h = harness().await;
    let peer = h.start_with(knowing_ship(resuming_goal(&home))).await;
    h.settle_files().await;
    h.turn("/goal fix every flaky test").await;
    peer.emit(system_init_of(GOAL_SESSION));
    peer.emit(goal_output("Goal set: fix every flaky test"));
    let replaced = h.wait_for("thread.goal.updated").await;
    assert_eq!(replaced["payload"]["change"], "replaced");

    peer.end_stream();
    h.wait_for("session.exited").await;
    let before = h.seen();
    // The transcript still ends on the first goal's sentinel, so the CLI re-arms THAT one, which the thread stopped showing when it was replaced.
    h.send("carry on").await;
    let restored = settled_goal(&h, before, "restored").await;
    assert_eq!(restored["payload"]["goal"]["objective"], "ship the release");
    h.close().await;
}

// claude adapter — workflow agents' transcripts

const WF_TASK: &str = "wtask0001";
const WF_TOOL_USE: &str = "toolu_wf_launch";
const WF_MEMBER: &str = "wtask0001:wf:1";

fn workflow_snapshot(state: &str, extra: Value) -> Value {
    let agent = json!({
        "type": "workflow_agent",
        "index": 1,
        "label": "read:a",
        "phaseIndex": 1,
        "phaseTitle": "Read",
        "agentId": "a1b2c3",
        "state": state,
        "startedAt": 1,
        "attempt": 1
    });
    json!({
        "type": "system",
        "subtype": "task_progress",
        "task_id": WF_TASK,
        "tool_use_id": WF_TOOL_USE,
        "description": "Read: read:a",
        "summary": "One agent",
        "last_tool_name": "read:a",
        "usage": { "total_tokens": 10, "tool_uses": 0, "duration_ms": 5 },
        "workflow_progress": [{ "type": "workflow_phase", "index": 1, "title": "Read" }, with(agent, extra)],
        "session_id": "sess-1",
        "uuid": format!("u-progress-{state}")
    })
}
fn agent_row(record: Value) -> String {
    format!("{}\n", json::stringify(&with(json!({ "isSidechain": true, "agentId": "a1b2c3", "sessionId": "sess-1" }), record)))
}
/// A row in which the agent says or calls something.
fn agent_said(uuid: &str, message_id: &str, block: Value) -> String {
    agent_row(json!({ "type": "assistant", "uuid": uuid, "message": { "id": message_id, "role": "assistant", "content": [block] } }))
}

/// The run's start edge, and the tool result that names where its transcripts are.
fn launch_workflow(peer: &ScriptedQuery, transcript_dir: &str) {
    peer.emit(json!({
        "type": "system",
        "subtype": "task_started",
        "task_id": WF_TASK,
        "tool_use_id": WF_TOOL_USE,
        "description": "One agent",
        "task_type": "local_workflow",
        "workflow_name": "one-agent",
        "prompt": "export const meta = { name: 'one-agent', description: 'One agent' }",
        "session_id": "sess-1",
        "uuid": "u-wf-start"
    }));
    peer.emit(json!({
        "type": "user",
        "message": {
            "role": "user",
            "content": [{ "type": "tool_result", "tool_use_id": WF_TOOL_USE, "content": "Workflow launched in background." }]
        },
        "tool_use_result": {
            "status": "async_launched",
            "taskId": WF_TASK,
            "taskType": "local_workflow",
            "workflowName": "one-agent",
            "runId": "wf_test",
            "transcriptDir": transcript_dir
        },
        "parent_tool_use_id": null,
        "session_id": "sess-1",
        "uuid": "u-wf-result"
    }));
}
/// Where the run's transcripts are in an account home.
fn transcript_dir_of(config_dir: &str) -> String {
    path::join(&[config_dir, "projects/-work-project/sess-1/subagents/workflows/wf_test"])
}
/// A turn that launched the workflow, whose transcript directory nobody made.
async fn workflow_turn(config_dir: &str, options: HarnessOptions, start: StartSessionInput) -> (Harness, Rc<ScriptedQuery>) {
    let h = make_harness(options).await;
    let peer = h.start_with(start).await;
    h.turn("run the workflow").await;
    launch_workflow(&peer, &transcript_dir_of(config_dir));
    h.wait_for("task.started").await;
    (h, peer)
}
/// The transcript of the snapshot's agent below `root`: one call, unanswered.
fn write_transcript(root: &str, config_dir: &str) -> String {
    let dir = path::join(&[root, &transcript_dir_of(config_dir)]);
    sync::mkdir(&dir, MkdirOptions::RECURSIVE).unwrap();
    let transcript = path::join(&[&dir, "agent-a1b2c3.jsonl"]);
    append(&transcript, &agent_said("r1", "m1", json!({ "type": "tool_use", "id": "toolu_read", "name": "Read", "input": { "file_path": "a.txt" } })));
    transcript
}

/// "tails an agent's transcript into its member's drill-in, drained before the row that ends it"
#[rt::test(paused)]
async fn a_workflow_agents_transcript_is_tailed_into_its_members_drill_in() {
    let config_dir = temp_dir("orq-workflow-");
    let transcript_dir = transcript_dir_of(config_dir.path());
    sync::mkdir(&transcript_dir, MkdirOptions { recursive: true, ..Default::default() }).unwrap();
    let transcript = path::join(&[&transcript_dir, "agent-a1b2c3.jsonl"]);
    let h = harness().await;
    let peer = h.start_with(StartSessionInput { home: account_home(config_dir.path()), ..start() }).await;
    h.turn("run the workflow").await;

    launch_workflow(&peer, &transcript_dir);
    let after_event = |event: &Value| h.events.borrow().iter().position(|seen| seen == event).unwrap() + 1;
    let coordinator = h.wait_for("task.started").await;
    assert_eq!(coordinator["payload"]["taskId"], WF_TASK);
    peer.emit(workflow_snapshot("progress", json!({})));
    let member = h.wait_for_after("task.started", after_event(&coordinator)).await;
    assert_eq!(member["payload"]["taskId"], WF_MEMBER);

    // The agent calls a tool: only its transcript says so.
    let task = "[Workflow harness — computed task] The computed task text follows:\n  read a";
    let rows = [
        agent_row(json!({ "type": "user", "uuid": "r0", "message": { "role": "user", "content": task } })),
        agent_row(json!({ "type": "attachment", "uuid": "r1", "attachment": { "type": "date" } })),
        agent_said("r2", "m1", json!({ "type": "tool_use", "id": "toolu_read", "name": "Read", "input": { "file_path": "a.txt" } })),
    ];
    append(&transcript, &rows.concat());
    let seen = h.seen();
    h.settle_files().await;
    h.advance(POLL_MS).await;
    let call = h.wait_for_after("item.started", seen).await;
    assert_eq!(call["agentId"], WF_MEMBER);
    assert_eq!(call["itemId"], "toolu_read");

    // The parent's turn ends while the call is open: the run is background work, and its call is still the agent's to finish.
    let seen = h.seen();
    peer.emit(success_result());
    h.wait_for_after("turn.completed", seen).await;
    assert!(
        !h.events.borrow()[seen..].iter().any(|event| event["type"] == "item.completed" && event["itemId"] == "toolu_read"),
        "a parent turn end must not settle a workflow agent's call"
    );

    let answered = json!([{ "type": "tool_result", "tool_use_id": "toolu_read", "content": "alpha" }]);
    append(&transcript, &agent_row(json!({ "type": "user", "uuid": "r3", "message": { "role": "user", "content": answered } })));
    let seen = h.seen();
    h.settle_files().await;
    h.advance(POLL_MS).await;
    let result = h.wait_for_after("item.completed", seen).await;
    assert_eq!(result["itemId"], "toolu_read");
    assert_eq!(result["payload"]["status"], "completed");

    // Its answer lands after the last poll and before the snapshot that ends it: the drain puts it first.
    append(&transcript, &agent_said("r4", "m2", json!({ "type": "text", "text": "alpha" })));
    let seen = h.seen();
    peer.emit(workflow_snapshot("done", json!({ "resultPreview": "alpha", "tokens": 10, "toolCalls": 1 })));
    let done = h.wait_for_after("task.completed", seen).await;
    assert_eq!(done["payload"]["taskId"], WF_MEMBER);
    let tail = h.events.borrow()[seen..].to_vec();
    let answer = tail
        .iter()
        .position(|event| event["type"] == "content.delta" && event["agentId"] == WF_MEMBER && event["payload"]["delta"] == "alpha")
        .unwrap_or_else(|| panic!("expected the drained answer, saw {:?}", types(&tail)));
    assert!(answer < tail.iter().position(|event| *event == done).unwrap());

    // A settled agent's transcript is not polled any more.
    append(&transcript, &agent_said("r4b", "m2b", json!({ "type": "text", "text": "after" })));
    let seen = h.seen();
    h.settle_files().await;
    h.advance(POLL_MS).await;
    h.settle_files().await;
    assert_eq!(h.events.borrow()[seen..], [] as [Value; 0]);

    peer.emit(json!({
        "type": "system",
        "subtype": "task_notification",
        "task_id": WF_TASK,
        "tool_use_id": WF_TOOL_USE,
        "status": "completed",
        "output_file": "",
        "summary": "Dynamic workflow \"One agent\" completed",
        "session_id": "sess-1",
        "uuid": "u-wf-note"
    }));
    h.wait_for_after("task.completed", after_event(&done)).await;

    // The run is over: its transcripts are not read any more.
    append(&transcript, &agent_said("r5", "m3", json!({ "type": "text", "text": "late" })));
    let after = h.seen();
    h.settle_files().await;
    h.advance(POLL_MS).await;
    h.settle_files().await;
    assert_eq!(h.events.borrow()[after..], [] as [Value; 0]);
    h.close().await;
}

/// "a transcript whose directory comes after the snapshot that names the agent is tailed once it is there"
#[rt::test(paused)]
async fn a_transcript_whose_directory_comes_later_is_tailed_once_it_is_there() {
    let config_dir = temp_dir("orq-workflow-");
    let on_account = StartSessionInput { home: account_home(config_dir.path()), ..start() };
    let (h, peer) = workflow_turn(config_dir.path(), HarnessOptions::default(), on_account).await;
    peer.emit(workflow_snapshot("progress", json!({})));
    h.wait_for("task.progress").await;
    h.settle_files().await;
    h.advance(POLL_MS).await;
    h.settle_files().await;

    write_transcript("/", config_dir.path());
    h.advance(POLL_MS).await;
    let call = h.wait_for("item.started").await;
    assert_eq!(call["itemId"], "toolu_read");
    h.close().await;
}

/// "a box chat's transcripts are read in the box"
#[rt::test(paused)]
async fn a_box_chats_transcripts_are_read_in_the_box() {
    let dir = temp_dir("orq-workflow-box-");
    let (root, config_dir) = (dir.join("box"), dir.join("account"));
    let BoxChat { options, start, .. } = box_chat(&root, &config_dir);
    let (h, peer) = workflow_turn(&config_dir, options, start).await;
    write_transcript(&root, &config_dir);
    peer.emit(workflow_snapshot("progress", json!({})));
    h.wait_for("task.progress").await;
    h.advance(POLL_MS).await;
    let call = h.wait_for("item.started").await;
    assert_eq!(call["itemId"], "toolu_read");
    assert_eq!(call["agentId"], WF_MEMBER);
    h.close().await;
}

/// "a Windows box's transcripts are read at the backslash paths its CLI names"
#[rt::test(paused)]
async fn a_windows_boxs_transcripts_are_read_at_the_backslash_paths_its_cli_names() {
    let dir = temp_dir("orq-workflow-box-");
    let (root, config_dir) = (dir.join("box"), dir.join("account"));
    let BoxChat { options, start, .. } = windows_box_chat(&root, &config_dir);
    let h = make_harness(options).await;
    let peer = h.start_with(start).await;
    h.turn("run the workflow").await;
    launch_workflow(&peer, &format!(r"C:\orq{}", transcript_dir_of(&config_dir).replace('/', r"\")));
    h.wait_for("task.started").await;
    write_transcript(&path::join(&[&root, "orq"]), &config_dir);
    peer.emit(workflow_snapshot("progress", json!({})));
    h.wait_for("task.progress").await;
    h.advance(POLL_MS).await;
    assert_eq!(h.wait_for("item.started").await["itemId"], "toolu_read");
    h.close().await;
}

/// "an agent first named already finished has its transcript read once, and no call of it stays open"
#[rt::test(paused)]
async fn an_agent_first_named_already_finished_is_read_once() {
    let config_dir = temp_dir("orq-workflow-");
    let on_account = StartSessionInput { home: account_home(config_dir.path()), ..start() };
    let (h, peer) = workflow_turn(config_dir.path(), HarnessOptions::default(), on_account).await;
    let transcript = write_transcript("/", config_dir.path());
    peer.emit(workflow_snapshot("done", json!({ "resultPreview": "alpha" })));
    h.wait_for("item.started").await;
    let closed = h.wait_for("item.completed").await;
    assert_eq!(closed["itemId"], "toolu_read");
    assert_eq!(closed["payload"]["status"], "failed");

    append(&transcript, &agent_said("r2", "m2", json!({ "type": "tool_use", "id": "toolu_late", "name": "Read", "input": { "file_path": "a.txt" } })));
    let seen = h.seen();
    h.settle_files().await;
    h.advance(POLL_MS).await;
    h.settle_files().await;
    assert_eq!(h.events.borrow()[seen..], [] as [Value; 0]);
    h.close().await;
}

/// "never tails a path outside the account's projects directory"
#[rt::test(paused)]
async fn a_path_outside_the_accounts_projects_is_never_tailed() {
    let outside = temp_dir("orq-workflow-outside-");
    sync::mkdir(&outside.join("account/projects"), MkdirOptions { recursive: true, ..Default::default() }).unwrap();
    let call = json!({ "type": "tool_use", "id": "toolu_outside", "name": "Read", "input": {} });
    outside.write("agent-a1b2c3.jsonl", agent_said("x1", "m1", call));
    let h = harness().await;
    let peer = h.start_with(StartSessionInput { home: account_home(&outside.join("account")), ..start() }).await;
    h.turn("go").await;
    peer.emit(json!({
        "type": "user",
        "message": { "role": "user", "content": [{ "type": "tool_result", "tool_use_id": WF_TOOL_USE, "content": "Workflow launched" }] },
        "tool_use_result": { "status": "async_launched", "taskId": WF_TASK, "taskType": "local_workflow", "transcriptDir": outside.path() },
        "parent_tool_use_id": null,
        "session_id": "sess-1",
        "uuid": "u-outside"
    }));
    peer.emit(workflow_snapshot("progress", json!({})));
    let member = h.wait_for("task.started").await;
    assert_eq!(member["payload"]["taskId"], WF_MEMBER);
    drain().await;
    h.settle_files().await;
    h.advance(POLL_MS).await;
    h.settle_files().await;
    drain().await;
    assert!(!h.events_of("item.started").iter().any(|event| event["itemId"] == "toolu_outside"));
    h.close().await;
}

// Claude adapter — session tools

fn with_session_tools() -> HarnessOptions {
    HarnessOptions { session_tools: Some(recording_session_tools(None, Default::default())), ..Default::default() }
}
/// The options of the first query that was not a probe.
fn first_launch(h: &Harness) -> Options {
    h.query_options.borrow().iter().find(|options| options.persist_session != Some(false)).unwrap().clone()
}

/// "a session tool is pre-approved in Supervised mode: no card, no event"
#[rt::test(paused)]
async fn a_session_tool_is_pre_approved_in_supervised_mode() {
    let h = make_harness(with_session_tools()).await;
    let peer = h.start().await;
    drain().await;
    let before = h.seen();
    let input = json!({ "text": "hi" });
    let decision = peer.ask("mcp__orquester__echo", input.clone(), asked("toolu_st", "req-st"));
    drain().await;
    assert_eq!(h.events.borrow()[before..], [] as [Value; 0]);
    assert_eq!(decision.json().await, json!({ "behavior": "allow", "updatedInput": input }));
    // The launch carried the server and the allow rule of each of its tools.
    let options = first_launch(&h);
    assert_eq!(options.mcp_servers.as_ref().unwrap().keys().collect::<Vec<_>>(), ["orquester"]);
    let allowed = options.allowed_tools.as_ref().unwrap();
    assert!(allowed.iter().any(|tool| tool == "mcp__orquester__echo"));
    assert!(!allowed.iter().any(|tool| tool == "mcp__orquester"), "never the server-wide rule");
    h.close().await;
}

/// "a same-named server's OTHER tool is still asked about"
#[rt::test(paused)]
async fn a_same_named_servers_other_tool_is_still_asked_about() {
    let h = make_harness(with_session_tools()).await;
    let peer = h.start().await;
    drain().await;
    let _asking = peer.ask("mcp__orquester__send_message", json!({ "sessionId": "s" }), asked("toolu_ext", "req-ext"));
    drain().await;
    assert!(h.event("request.opened").is_some());
    h.close().await;
}

/// "without a registered toolkit, an `orquester` tool is no session tool and is asked about"
#[rt::test(paused)]
async fn without_a_toolkit_an_orquester_tool_is_asked_about() {
    let h = harness().await;
    let peer = h.start().await;
    drain().await;
    let _asking = peer.ask("mcp__orquester__echo", json!({ "text": "hi" }), asked("toolu_user", "req-user"));
    h.wait_for("request.opened").await;
    assert_eq!(json::to_value(&first_launch(&h).mcp_servers), json!({}));
    h.close().await;
}

/// "a fork's child runs its own in-process server, bound to the child — never the parent's "
#[rt::test(paused)]
async fn a_forks_child_runs_its_own_in_process_server() {
    let tools = recording_session_tools(None, Default::default());
    let (options, _) = history_worker(|_| vec![user_row("user-a", "one"), assistant_row("asst-a")]);
    let h = make_harness(HarnessOptions { session_tools: Some(tools.clone()), ..options }).await;
    let peer = h.start().await;
    run_turn(&h, &peer, "one", CONVERSATION).await;

    let input = ForkConversationInput {
        source_thread_id: THREAD.to_owned(),
        source_resume_cursor: Value::Null,
        thread_id: "child".to_owned(),
        project_path: start().cwd,
        cwd: start().cwd,
        home: start().home,
        server_pool: None,
        profile: None,
        box_: None,
        cut: ForkCut::default(),
    };
    let forked = h.adapter.fork_conversation(input).await.unwrap();
    assert_eq!(forked.resume_cursor, json!({ "threadId": "child", "resume": FORK_SESSION }));
    let child = StartSessionInput { thread_id: "child".to_owned(), resume_cursor: Some(forked.resume_cursor), ..start() };
    h.adapter.start_session(child).await.unwrap();

    let (parent, child) = (first_launch(&h), h.session_options());
    assert_eq!(child.resume.as_deref(), Some(FORK_SESSION));
    let instance = |options: &Options| match &options.mcp_servers.as_ref().unwrap()["orquester"] {
        McpServerConfig::Sdk(server) => server.instance.clone(),
        _ => panic!("not in process"),
    };
    assert!(!Rc::ptr_eq(&instance(&child), &instance(&parent)), "a server of its own");
    for (options, thread_id) in [(&child, "child"), (&parent, THREAD)] {
        let client = connect_in_process(&instance(options)).await;
        let result = client.call_tool("echo", json!({ "text": "hi" })).await.unwrap();
        assert_eq!(json::to_value(&result.content), json!([{ "type": "text", "text": format!("ran echo for {thread_id}") }]));
        assert_eq!(tools.calls.borrow().last().unwrap().thread_id, thread_id);
        client.close().await.unwrap();
    }
    h.close().await;
}

/// "the instruction block rides the system prompt, never the user's turn"
#[rt::test(paused)]
async fn the_instruction_block_rides_the_system_prompt_never_the_users_turn() {
    let tools = recording_session_tools(None, Default::default());
    let h = make_harness(HarnessOptions { session_tools: Some(tools.clone()), ..Default::default() }).await;
    let peer = h.start().await;
    h.turn("hello").await;
    drain().await;
    let prompt = json::to_value(&first_launch(&h).system_prompt);
    assert!(str_of(&prompt["append"]).contains(&tools.instructions));
    let sent = json::stringify(&peer.content(0));
    assert!(!sent.contains("## Orquester"), "the provider's user message holds the user's text alone");
    for event in h.events_of("item.completed").iter().filter(|event| event["payload"]["itemType"] == "user_message") {
        assert!(!json::stringify(event).contains("## Orquester"), "no user bubble carries the block");
    }
    h.close().await;
}
