//! Port of apps/daemon/src/agent-host/adapters/antigravity/index.test.ts. `plan/units.json` files that test under `orq-agent-host-2`, whose
//! `adapter_factory` and recording session tools it uses; here it drives [`create_antigravity_adapter`] with its own small fake.
use super::create_antigravity_adapter;
use indexmap::{IndexMap, IndexSet};
use mcp_sdk::types::CallToolResult;
use orq_agent_host_boxes_1::agent_host::adapter::{
    AdapterContext, AdapterLogger, AgentAdapter, ApprovalResponseOptions, Clock, IdGen, LogDetail, RefreshSnapshotInput, SendTurnInput,
    StartSessionInput, StopSessionOptions, UserInputResponseOptions,
};
use orq_agent_host_session_tools_1::agent_host::session_tools::mcp_server::SessionToolsListSource;
use orq_agent_host_session_tools_2::agent_host::session_tools::{
    InProcessSessionTools, LiveSessionToolsListener, PreparedSessionTools, PreparedSessionToolsSource, SessionToolsApplied, SessionToolsCallInput,
    SessionToolsGrant, SessionToolsHost, SessionToolsLaunch,
};
use orq_agent_host_support_1::agent_host::host_protocol::SessionToolsManifest;
use orq_agent_host_support_2::agent_host::support::env::{BuildProviderEnvInput, build_provider_env};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AccountHome, AccountHomeKind, AgentAdapterId, ApprovalDecision, AttachmentRef, InteractionMode, ModelSelection, ProviderAuthStatus,
    ProviderOptionSelection, RuntimeEvent, RuntimeEventType, RuntimeItemStatus, RuntimeMode, RuntimeTurnState, ThreadTokenUsage,
    default_runtime_mode_for, find_reasoning_descriptor,
};
use rt::abort::AbortSignal;
use rt::date::Date;
use rt::testing::{TempDir, temp_dir};
use rt::{Error, Promise, Result, json};
use serde_json::{Map, json};
use std::cell::{Cell, RefCell};
use std::ops::Deref;
use std::rc::Rc;

/// A synthetic ACP v1 subprocess. It has no network access requirements or Google credentials.
const MOCK_CLI: &str = r##"#!/usr/bin/env node
const lines = require("node:readline").createInterface({ input: process.stdin });
const send = frame => console.log(JSON.stringify({ jsonrpc: "2.0", ...frame }));
const sessionId = "google-session";
const update = data => send({ method: "session/update", params: { sessionId, update: data } });
const select = (id, currentValue, values) => ({ id, currentValue, type: "select", options: values.map(value => ({ value, name: value })) });
let model = "first", mode = "default", effort = process.env.AGY_CLI_AUTO_COMPACT_OVERRIDE ?? "low", pending, resumed = false;
const options = () => [
  select("model", model, ["first", "second"]),
  select("thought_level", effort, model === "first" ? ["low"] : ["low", "high"]),
  select("mode", mode, ["default", "accept-edits", "plan"])
];
lines.on("line", line => {
  const { id, method, params, result } = JSON.parse(line);
  const reply = result => send({ id, result });
  if (method === "initialize") {
    if (process.argv[2] !== "acp" || params.clientInfo.name !== "orquester" || process.env.GEMINI_API_KEY ||
        process.argv.includes("--dangerously-skip-permissions")) process.exit(3);
    return reply({ protocolVersion: 1, agentInfo: { name: "Antigravity ACP Server", version: "1.5.30" },
      agentCapabilities: { _meta: { antigravity: { systemPrompt: { append: true } } }, sessionCapabilities: { resume: {}, close: {} }, promptCapabilities: { image: true } } });
  }
  if (method === "authenticate") process.exit(4);
  if (process.env.NO_LOGIN) return send({ id, error: { code: -32000, message: "private token data" } });
  if (method === "session/list") return reply({ sessions: [] });
  if (method === "session/new" || method === "session/resume") {
    resumed = params.sessionId === sessionId;
    if (params.cwd === process.env.HOME) {
      const server = params.mcpServers[0];
      if (server?.name !== "orquester" || !server.headers[0]?.value.startsWith("Bearer ") ||
          !params._meta?.antigravity?.systemPrompt?.append) process.exit(6);
    } else if (params.mcpServers.length) process.exit(7);
    update({ sessionUpdate: "available_commands_update", availableCommands: [{ name: "compact", description: "Summarize" }] });
    return reply(resumed ? {} : { sessionId, configOptions: options() });
  }
  if (method === "session/close") return reply({});
  if (method === "session/set_config_option") {
    if (params.configId === "model") model = params.value;
    if (params.configId === "thought_level") effort = params.value;
    if (params.configId === "mode") mode = params.value;
    return reply({ configOptions: options() });
  }
  if (method === "session/prompt") {
    pending = id;
    if (params.prompt[0]?.text === "question") {
      return send({ id: 101, method: "session/request_permission", params: {
        sessionId, toolCall: { toolCallId: "interaction_123", title: "Which?" },
        options: [{ kind: "allow_once", optionId: "1", name: "One" }, { kind: "allow_once", optionId: "2", name: "Two" }]
      } });
    }
    if (params.prompt[0]?.text === "expired") {
      return send({ id, error: { code: -32000, message: "private token data" } });
    }
    if (process.env.AGY_CLI_AUTO_COMPACT_OVERRIDE) update({ sessionUpdate: "usage_update", used: 5, size: 500000 });
    const image = params.prompt.find(part => part.type === "image");
    update({ sessionUpdate: "agent_message_chunk", content: { type: "text", text: [model, mode, effort, resumed, image?.data].join("/") } });
    update({ sessionUpdate: "tool_call", toolCallId: "cmd", kind: "execute", title: "Test", status: "pending", rawInput: { CommandLine: "git status --short" } });
    send({ id: 100, method: "session/request_permission", params: { sessionId, toolCall: { toolCallId: "cmd", title: "Test", kind: "execute" },
      options: [{ kind: "allow_always", optionId: "persist", name: "Always" }, { kind: "allow_once", optionId: "one", name: "Once" }] } });
    return;
  }
  if (method === "session/cancel") return send({ id: pending, result: { stopReason: "cancelled" } });
  if (id === 101) {
    return send({ id: pending, result: { stopReason: result.outcome.optionId === "2" ? "end_turn" : "refusal" } });
  }
  if (id === 100) {
    if (result.outcome.outcome === "cancelled") return;
    update({ sessionUpdate: "tool_call_update", toolCallId: "cmd", status: "completed", rawOutput: result.outcome.optionId });
    return send({ id: pending, result: { stopReason: result.outcome.optionId === "one" ? "end_turn" : "refusal" } });
  }
  process.exit(5);
});"##;

struct Quiet;
impl AdapterLogger for Quiet {
    fn debug(&self, _: &str, _: Option<LogDetail<'_>>) {}
    fn info(&self, _: &str, _: Option<LogDetail<'_>>) {}
    fn warn(&self, _: &str, _: Option<LogDetail<'_>>) {}
    fn error(&self, _: &str, _: Option<LogDetail<'_>>) {}
}
struct Now;
impl Clock for Now {
    fn now(&self) -> Date {
        Date::now()
    }
    fn now_iso(&self) -> String {
        Date::now().to_iso_string().unwrap()
    }
}
struct RandomIds;
impl IdGen for RandomIds {
    fn event_id(&self) -> String {
        rt::crypto::random_uuid()
    }
    fn message_id(&self, _: &str) -> String {
        rt::crypto::random_uuid()
    }
    fn uuid(&self) -> String {
        rt::crypto::random_uuid()
    }
}

/// What the adapter asks of a session-tools host: a grant per session. Keeps whether each was revoked.
#[derive(Default)]
struct RecordingTools {
    grants: RefCell<Vec<Rc<Cell<bool>>>>,
}
impl SessionToolsHost for RecordingTools {
    fn issue(&self, thread_id: &str, _: SessionToolsLaunch) -> Promise<Result<SessionToolsGrant>> {
        let revoked = Rc::new(Cell::new(false));
        self.grants.borrow_mut().push(revoked.clone());
        let prepared = PreparedSessionTools {
            thread_id: thread_id.to_owned(),
            tools: Rc::from([]),
            names: IndexSet::new(),
            instructions: "Use the Orquester tools.".to_owned(),
            deny: Vec::new(),
            key: "key".to_owned(),
            seq: None,
            epoch: None,
            source: PreparedSessionToolsSource::Manifest,
        };
        Promise::resolved(Ok(SessionToolsGrant {
            thread_id: thread_id.to_owned(),
            url: "http://127.0.0.1:9/mcp".to_owned(),
            denied_url: "http://127.0.0.1:9/mcp/denied".to_owned(),
            token: "cred".to_owned(),
            authorization: "Bearer cred".to_owned(),
            prepared: Rc::new(prepared),
            revoke: Rc::new(move || revoked.set(true)),
        }))
    }
    fn known_names(&self) -> Rc<IndexSet<String>> {
        Rc::default()
    }
    fn prepare(&self, _: &str, _: SessionToolsLaunch) -> Promise<Result<Rc<PreparedSessionTools>>> {
        Promise::resolved(Err(Error::new("not in this test")))
    }
    fn launch_in_process(&self, _: &str, _: SessionToolsLaunch, _: LiveSessionToolsListener) -> Promise<Result<InProcessSessionTools>> {
        Promise::resolved(Err(Error::new("not in this test")))
    }
    fn current(&self, _: &str) -> Option<Rc<PreparedSessionTools>> {
        None
    }
    fn list_source(&self, _: &str) -> Rc<dyn SessionToolsListSource> {
        panic!("not in this test")
    }
    fn apply_manifest(&self, _: &str, _: SessionToolsManifest) -> Promise<SessionToolsApplied> {
        panic!("not in this test")
    }
    fn needs_restart(&self, _: &str) -> bool {
        false
    }
    fn call(&self, _: SessionToolsCallInput) -> Promise<CallToolResult> {
        panic!("not in this test")
    }
    fn denied_url(&self) -> Promise<Option<String>> {
        Promise::resolved(None)
    }
    fn abort_thread_calls(&self, _: &str) {}
    fn forget_thread(&self, _: &str) {}
    fn stop(&self) -> Promise<()> {
        Promise::resolved(())
    }
}

pub(super) struct Setup {
    adapter: Rc<dyn AgentAdapter>,
    tools: Rc<RecordingTools>,
    pub(super) cwd: TempDir,
}
impl Deref for Setup {
    type Target = Rc<dyn AgentAdapter>;
    fn deref(&self) -> &Self::Target {
        &self.adapter
    }
}

async fn setup(logged_in: bool) -> Setup {
    setup_with(MOCK_CLI, logged_in, Rc::new(RandomIds)).await
}

/// The adapter over `cli`, a Node script.
pub(super) async fn setup_with(cli: &str, logged_in: bool, ids: Rc<dyn IdGen>) -> Setup {
    let cwd = temp_dir("orq-agy-test-");
    let bin = cwd.write("agy.cjs", cli);
    rt::fs::chmod(&bin, 0o700).await.unwrap();
    let tools = Rc::new(RecordingTools::default());
    let dir = cwd.path().to_owned();
    let session_path = || rt::env::get("PATH").unwrap_or_default();
    let env_dir = dir.clone();
    let (tmp_dir, attachments_dir, image) = (dir.clone(), dir.clone(), cwd.join("image"));
    let adapter = create_antigravity_adapter(AdapterContext {
        logger: Rc::new(Quiet),
        clock: Rc::new(Now),
        ids,
        resolve_bin: Rc::new(move |ref_id| {
            let bin = (ref_id == "agy").then(|| bin.clone());
            Box::pin(async move { Ok(bin) })
        }),
        build_env: Rc::new(move |_| {
            Ok(build_provider_env(BuildProviderEnvInput {
                adapter: AgentAdapterId::Antigravity,
                session_path: session_path(),
                tmp_dir: env_dir.clone(),
                home_dir: env_dir.clone(),
                account_home_dir: None,
                extra_env: IndexMap::from([
                    ("GEMINI_API_KEY".to_owned(), Some("ambient".to_owned())),
                    ("NO_LOGIN".to_owned(), (!logged_in).then(|| "1".to_owned())),
                ]),
                session_id: "t".to_owned(),
                launch_id: rt::crypto::random_uuid(),
                node_preload_path: None,
            }))
        }),
        signal: AbortSignal::never(),
        session_path: Rc::new(session_path),
        tmp_dir: Rc::new(move || tmp_dir.clone()),
        attachments_dir: Rc::new(move |_| attachments_dir.clone()),
        resolve_attachment_path: Rc::new(move |_, _| {
            let image = image.clone();
            Box::pin(async move { Ok(image) })
        }),
        store_attachment: None,
        log_raw_frame: Rc::new(|_, _| {}),
        leftover_work_path: None,
        session_tools: Some(tools.clone()),
        boxes: None,
        idle_compaction_mode: None,
        auto_compact_limits: None,
    })
    .await
    .unwrap();
    Setup { adapter, tools, cwd }
}

impl Setup {
    /// The next event of `event_type`. A session's or a turn's end before it fails the test.
    async fn next(&self, event_type: RuntimeEventType) -> RuntimeEvent {
        loop {
            let event = self.events().next().await.unwrap().expect("the event stream ended");
            if event.event_type() == event_type {
                return event;
            }
            let ended = matches!(event.event_type(), RuntimeEventType::SessionExited | RuntimeEventType::TurnCompleted);
            assert!(!ended, "{}", json::stringify(&event));
        }
    }
    async fn next_delta(&self) -> String {
        self.next(RuntimeEventType::ContentDelta).await.as_content_delta().unwrap().payload.delta.clone()
    }
    pub(super) fn start(&self) -> StartSessionInput {
        let home = AccountHome { kind: AccountHomeKind::System, account_id: None, path: String::new() };
        StartSessionInput::new("t", self.cwd.path(), home, model("first"), default_runtime_mode_for("agy"))
    }
    /// `t.after`.
    pub(super) async fn done(self) {
        self.stop_all().await.unwrap();
    }
}

pub(super) fn model(slug: &str) -> ModelSelection {
    ModelSelection { model: slug.to_owned(), ..Default::default() }
}
pub(super) fn turn(input: &str) -> SendTurnInput {
    SendTurnInput {
        thread_id: "t".to_owned(),
        input: input.to_owned(),
        attachments: Vec::new(),
        model_selection: None,
        interaction_mode: InteractionMode::Default,
        continuation: None,
    }
}

/// a missing Google login stays in the CLI and does not expose RPC error details
#[rt::test]
async fn missing_login_is_told_without_rpc_details() {
    let s = setup(false).await;
    let status = s.refresh_snapshot(RefreshSnapshotInput::default()).await.unwrap();
    assert_eq!(status.auth.status, ProviderAuthStatus::Unauthenticated);
    assert!(!json::stringify(&status).contains("private token data"));
    let error = s.start_session(s.start()).await.unwrap_err();
    assert!(rt::re!(r"agy acp .*--login").test(error.message()), "{error:?}");
    assert!(!s.has_session("t"));
    s.done().await;
}

/// ACP catalog, live model and plan, attachments, one-time approval, resume and stop with a pending card
#[rt::test]
async fn catalog_turns_approval_resume_and_stop() {
    let s = setup(true).await;
    let pending = s.pending_snapshot("2026-01-01T00:00:00Z");
    let background = s.refresh_snapshot(RefreshSnapshotInput { background: Some(pending), ..Default::default() }).await.unwrap();
    assert_eq!(background.auth.status, ProviderAuthStatus::Authenticated);
    assert_eq!(background.models[0].slug, "default", "automatic checks do not create a discovery session");
    let status = s.refresh_snapshot(RefreshSnapshotInput::default()).await.unwrap();
    assert_eq!(status.auth.status, ProviderAuthStatus::Authenticated);
    let again = s.refresh_snapshot(RefreshSnapshotInput { background: Some(status.clone()), ..Default::default() }).await.unwrap();
    assert_eq!(again.models, status.models);
    assert_eq!(s.tools.grants.borrow().len(), 0, "discovery gets no access to the chat tools");
    let effort = find_reasoning_descriptor(status.models.iter().find(|model| model.slug == "second")).unwrap();
    assert_eq!(effort.options.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(), ["low", "high"]);

    s.start_session(s.start()).await.unwrap();
    s.cwd.write("image", "abc");
    let options = vec![ProviderOptionSelection { id: "thought_level".to_owned(), value: "high".into(), origin: rt::Origin::new() }];
    let sent = s
        .send_turn(SendTurnInput {
            interaction_mode: InteractionMode::Plan,
            model_selection: Some(ModelSelection { options: Some(options), ..model("second") }),
            attachments: vec![AttachmentRef::image("img", "a.png", "image/png", 3)],
            ..turn("test")
        })
        .await
        .unwrap();
    assert_eq!(s.next_delta().await, "second/plan/high/false/YWJj");
    let approval = s.next(RuntimeEventType::RequestOpened).await;
    let opened = approval.as_request_opened().unwrap().payload;
    assert_eq!(opened.detail.as_deref(), Some("git status --short"));
    assert!(!opened.dismissible);
    let request_id = approval.request_id.as_deref().unwrap();
    s.respond_to_approval("t", request_id, ApprovalDecision::Accept, ApprovalResponseOptions::default()).await.unwrap();
    assert_eq!(s.next(RuntimeEventType::ItemCompleted).await.as_item_completed().unwrap().payload.status, Some(RuntimeItemStatus::Completed));
    let completed = s.next(RuntimeEventType::TurnCompleted).await;
    assert_eq!(completed.as_turn_completed().unwrap().payload.stop_reason, Some(Some("end_turn".to_owned())));
    s.stop_session("t", StopSessionOptions::default()).await.unwrap();
    assert!(s.tools.grants.borrow()[0].get(), "stopping revokes the thread's MCP grant");

    s.start_session(StartSessionInput { model_selection: model("second"), resume_cursor: sent.resume_cursor, ..s.start() }).await.unwrap();
    s.send_turn(turn("again")).await.unwrap();
    assert_eq!(s.next_delta().await, "second/default/low/true/");
    s.next(RuntimeEventType::RequestOpened).await;
    s.interrupt_turn("t", None).await.unwrap();
    assert_eq!(s.next(RuntimeEventType::TurnCompleted).await.as_turn_completed().unwrap().payload.state, RuntimeTurnState::Interrupted);
    s.done().await;
}

/// the selected model's autocompact limit is the CLI process's, in tokens
#[rt::test]
async fn auto_compact_limit_is_the_process_env() {
    let s = setup(true).await;
    let limits = IndexMap::from([("first".to_owned(), 300_000), ("second".to_owned(), 200_000)]);
    s.start_session(StartSessionInput { auto_compact_limits: Some(limits), ..s.start() }).await.unwrap();
    s.send_turn(turn("test")).await.unwrap();
    let usage = s.next(RuntimeEventType::ThreadTokenUsageUpdated).await;
    assert_eq!(
        usage.as_thread_token_usage_updated().unwrap().payload.usage,
        ThreadTokenUsage { used_tokens: 5, max_tokens: Some(500_000), auto_compact_at_tokens: Some(300_000), ..Default::default() }
    );
    assert_eq!(s.next_delta().await, "first/default/300000/false/");
    s.done().await;
}

/// a limit over what the model has is said in the chat
#[rt::test]
async fn limit_over_the_window_warns() {
    let s = setup(true).await;
    let limits = IndexMap::from([("first".to_owned(), 700_000)]);
    s.start_session(StartSessionInput { auto_compact_limits: Some(limits), ..s.start() }).await.unwrap();
    s.send_turn(turn("test")).await.unwrap();
    let warning = s.next(RuntimeEventType::RuntimeWarning).await;
    let message = &warning.as_runtime_warning().unwrap().payload.message;
    assert!(rt::re!(r"500,000 tokens.*700,000").test(message), "{message}");
    s.done().await;
}

/// full access grants only one use and leaves interactions to the user
#[rt::test]
async fn full_access_grants_one_use_only() {
    let s = setup(true).await;
    s.start_session(StartSessionInput { runtime_mode: RuntimeMode::FullAccess, ..s.start() }).await.unwrap();
    s.send_turn(turn("test")).await.unwrap();
    assert_eq!(s.next(RuntimeEventType::TurnCompleted).await.as_turn_completed().unwrap().payload.state, RuntimeTurnState::Completed);
    s.send_turn(turn("question")).await.unwrap();
    let question = s.next(RuntimeEventType::UserInputRequested).await;
    let answers = Map::from_iter([("interaction_123".to_owned(), json!(["2"]))]);
    s.respond_to_user_input("t", question.request_id.as_deref().unwrap(), answers, UserInputResponseOptions::default()).await.unwrap();
    assert_eq!(s.next(RuntimeEventType::TurnCompleted).await.as_turn_completed().unwrap().payload.state, RuntimeTurnState::Completed);
    s.send_turn(turn("expired")).await.unwrap();
    assert!(!json::stringify(&s.next(RuntimeEventType::AuthStatus).await).contains("private token data"));
    let failure = s.next(RuntimeEventType::TurnCompleted).await;
    assert_eq!(failure.as_turn_completed().unwrap().payload.state, RuntimeTurnState::Failed);
    assert!(!json::stringify(&failure).contains("private token data"));
    s.done().await;
}
