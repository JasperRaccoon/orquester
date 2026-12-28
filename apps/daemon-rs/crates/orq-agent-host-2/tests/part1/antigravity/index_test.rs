//! Port of apps/daemon/src/agent-host/adapters/antigravity/index.test.ts
use orq_adapters_2::agent_host::adapters::{ADAPTER_PENDING_SNAPSHOTS, adapter_factory};
use orq_agent_host_2::agent_host::session_tools::testing::{RecordingSessionTools, recording_session_tools};
use orq_agent_host_boxes_1::agent_host::adapter::{
    AdapterContext, AgentAdapter, Clock, IdGen, RefreshSnapshotInput, RuntimeEventStream, SendTurnInput, StartSessionInput,
};
use orq_agent_host_support_2::agent_host::support::env::{BuildProviderEnvInput, build_provider_env};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AccountHome, AccountHomeKind, AgentAdapterId, ApprovalDecision, AttachmentRef, InteractionMode, ModelSelection, ProviderAuth, ProviderAuthStatus,
    ProviderOptionSelection, ProviderOptionSelectionValue, ProviderSnapshot, ProviderSnapshotStatus, RuntimeMode, default_runtime_mode_for, find_reasoning_descriptor,
};
use rt::abort::AbortSignal;
use rt::crypto::random_uuid;
use rt::date::Date;
use rt::testing::{TempDir, temp_dir};
use rt::{fs, json};
use serde_json::{Map, Value, json};
use std::cell::Cell;
use std::rc::Rc;

use crate::support::DebugLines;

/// A synthetic ACP v1 subprocess. It has no network access requirements or Google credentials.
const MOCK_CLI: &str = r#"#!/usr/bin/env node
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
});"#;

struct RealClock;
impl Clock for RealClock {
    fn now(&self) -> Date {
        Date::now()
    }
    fn now_iso(&self) -> String {
        rt::date::now_iso()
    }
}
struct RandomIds;
impl IdGen for RandomIds {
    fn event_id(&self) -> String {
        random_uuid()
    }
    fn message_id(&self, _prefix: &str) -> String {
        random_uuid()
    }
    fn uuid(&self) -> String {
        random_uuid()
    }
}

struct Setup {
    adapter: Rc<dyn AgentAdapter>,
    start: StartSessionInput,
    tools: Rc<RecordingSessionTools>,
    events: Rc<dyn RuntimeEventStream>,
    cwd: TempDir,
    logged_in: Rc<Cell<bool>>,
}
impl Setup {
    /// The next event of a type; the end of the session or of a turn before it fails.
    async fn next(&self, kind: &str) -> Value {
        loop {
            let row = json::to_value(&self.events.next().await.unwrap().expect("the event stream ended"));
            if row["type"] == kind {
                return row;
            }
            assert!(row["type"] != "session.exited" && row["type"] != "turn.completed", "{row}");
        }
    }
    /// The payload of [`Self::next`].
    async fn payload(&self, kind: &str) -> Value {
        self.next(kind).await["payload"].take()
    }
    async fn send(&self, input: &str) {
        self.adapter.send_turn(turn(input)).await.unwrap();
    }
    /// `t.after`; the directory goes with `self`.
    async fn close(self) {
        self.adapter.stop_all().await.unwrap();
    }
}

fn turn(input: &str) -> SendTurnInput {
    SendTurnInput {
        thread_id: "t".to_owned(),
        input: input.to_owned(),
        attachments: vec![],
        model_selection: None,
        interaction_mode: InteractionMode::Default,
        continuation: None,
    }
}
fn model(model: &str) -> ModelSelection {
    ModelSelection { model: model.to_owned(), ..Default::default() }
}

async fn setup(logged_in: bool) -> Setup {
    let logged_in = Rc::new(Cell::new(logged_in));
    let login = logged_in.clone();
    let cwd = temp_dir("orq-agy-test-");
    let bin = cwd.write("agy.cjs", MOCK_CLI);
    fs::chmod(&bin, 0o700).await.unwrap();
    let path = || rt::env::get("PATH").unwrap();
    let tools = recording_session_tools(None, Default::default());
    let dir = cwd.path().to_owned();
    let (home, tmp, attachments, image) = (dir.clone(), dir.clone(), dir.clone(), cwd.join("image"));
    let context = AdapterContext {
        logger: Rc::new(DebugLines::default()),
        clock: Rc::new(RealClock),
        ids: Rc::new(RandomIds),
        resolve_attachment_path: Rc::new(move |_, _| {
            let image = image.clone();
            Box::pin(async move { Ok(image) })
        }),
        attachments_dir: Rc::new(move |_| attachments.clone()),
        store_attachment: None,
        log_raw_frame: Rc::new(|_, _| {}),
        build_env: Rc::new(move |_| {
            Ok(build_provider_env(BuildProviderEnvInput {
                adapter: AgentAdapterId::Antigravity,
                session_path: path(),
                tmp_dir: home.clone(),
                home_dir: home.clone(),
                account_home_dir: None,
                extra_env: [("GEMINI_API_KEY".to_owned(), Some("ambient".to_owned())), ("NO_LOGIN".to_owned(), (!login.get()).then(|| "1".to_owned()))]
                    .into_iter()
                    .collect(),
                session_id: "t".to_owned(),
                launch_id: random_uuid(),
                node_preload_path: None,
            }))
        }),
        resolve_bin: Rc::new(move |ref_id| {
            let found = (ref_id == "agy").then(|| bin.clone());
            Box::pin(async move { Ok(found) })
        }),
        tmp_dir: Rc::new(move || tmp.clone()),
        leftover_work_path: None,
        signal: AbortSignal::never(),
        session_tools: Some(tools.clone()),
        boxes: None,
        idle_compaction_mode: None,
        auto_compact_limits: None,
    };
    let adapter = adapter_factory(AgentAdapterId::Antigravity)(context).await.unwrap();
    let start = StartSessionInput::new(
        "t",
        dir,
        AccountHome { kind: AccountHomeKind::System, account_id: None, path: String::new() },
        model("first"),
        default_runtime_mode_for("agy"),
    );
    let events = adapter.events();
    Setup { adapter, start, tools, events, cwd, logged_in }
}

/// "a missing Google login stays in the CLI and does not expose RPC error details"
#[rt::test]
async fn a_missing_login_stays_in_the_cli() {
    let t = setup(false).await;
    let status = t.adapter.refresh_snapshot(RefreshSnapshotInput::default()).await.unwrap();
    assert_eq!(status.auth.status, ProviderAuthStatus::Unauthenticated);
    assert!(!json::stringify(&status).contains("private token data"));
    let refused = t.adapter.start_session(t.start.clone()).await.unwrap_err().to_string();
    assert!(rt::re!("agy acp .*--login").test(&refused), "{refused}");
    assert!(!t.adapter.has_session("t"));
    t.close().await;
}

/// "ACP catalog, live model and plan, attachments, one-time approval, resume and stop with a pending card"
#[rt::test]
async fn catalog_live_model_and_plan_attachments_approval_resume_and_stop() {
    let t = setup(true).await;
    let adapter = &t.adapter;
    let refresh = |background| adapter.refresh_snapshot(RefreshSnapshotInput { background, ..Default::default() });
    let background = refresh(Some((ADAPTER_PENDING_SNAPSHOTS.antigravity)("2026-01-01T00:00:00Z"))).await.unwrap();
    assert_eq!(background.auth.status, ProviderAuthStatus::Authenticated);
    assert_eq!(background.models[0].slug, "default", "automatic checks do not create a discovery session");
    let status = refresh(None).await.unwrap();
    assert_eq!(status.auth.status, ProviderAuthStatus::Authenticated);
    assert_eq!(refresh(Some(status.clone())).await.unwrap().models, status.models);
    assert_eq!(t.tools.grants.borrow().len(), 0, "discovery gets no access to the chat tools");
    let effort = find_reasoning_descriptor(status.models.iter().find(|model| model.slug == "second")).unwrap();
    assert_eq!(effort.options.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(), ["low", "high"]);
    adapter.start_session(t.start.clone()).await.unwrap();
    t.cwd.write("image", "abc");
    let high = ProviderOptionSelection { id: "thought_level".to_owned(), value: ProviderOptionSelectionValue::String("high".to_owned()), origin: rt::Origin::new() };
    let sent = adapter
        .send_turn(SendTurnInput {
            interaction_mode: InteractionMode::Plan,
            model_selection: Some(ModelSelection { options: Some(vec![high]), ..model("second") }),
            attachments: vec![AttachmentRef::image("img", "a.png", "image/png", 3)],
            ..turn("test")
        })
        .await
        .unwrap();
    assert_eq!(t.payload("content.delta").await["delta"], "second/plan/high/false/YWJj");
    let approval = t.next("request.opened").await;
    let request_id = approval["requestId"].as_str().unwrap();
    assert!(!request_id.is_empty());
    assert_eq!(approval["payload"]["detail"], "git status --short");
    assert_eq!(approval["payload"]["dismissible"], false);
    adapter.respond_to_approval("t", request_id, ApprovalDecision::Accept, Default::default()).await.unwrap();
    assert_eq!(t.payload("item.completed").await["status"], "completed");
    assert_eq!(t.payload("turn.completed").await["stopReason"], "end_turn");
    adapter.stop_session("t", Default::default()).await.unwrap();
    assert!(t.tools.grants.borrow()[0].revoked(), "stopping revokes the thread's MCP grant");
    let resumed = StartSessionInput { model_selection: model("second"), resume_cursor: sent.resume_cursor, ..t.start.clone() };
    adapter.start_session(resumed).await.unwrap();
    t.send("again").await;
    assert_eq!(t.payload("content.delta").await["delta"], "second/default/low/true/");
    t.next("request.opened").await;
    adapter.interrupt_turn("t", None).await.unwrap();
    assert_eq!(t.payload("turn.completed").await["state"], "interrupted");
    t.close().await;
}

/// "a failed check keeps the models for the next good one"
#[rt::test]
async fn a_failed_check_keeps_the_models_for_the_next_good_one() {
    let t = setup(true).await;
    let refresh = |background| t.adapter.refresh_snapshot(RefreshSnapshotInput { background, ..Default::default() });
    let models = refresh(None).await.unwrap().models;
    assert_eq!(models.len(), 2);
    let known = ProviderSnapshot { version: Some("1.5.30".to_owned()), models: models.clone(), ..(ADAPTER_PENDING_SNAPSHOTS.antigravity)("") };
    for background in [Some(known), None] {
        t.logged_in.set(false);
        let failed = refresh(background).await.unwrap();
        assert_eq!(failed.status, ProviderSnapshotStatus::Error);
        assert_eq!(failed.models, models);
        t.logged_in.set(true);
        // What the registry stores after a turn-time auth error.
        let stored = ProviderSnapshot { auth: ProviderAuth::new(ProviderAuthStatus::Unknown), ..failed };
        let again = refresh(Some(stored)).await.unwrap();
        assert_eq!(again.status, ProviderSnapshotStatus::Ready);
        assert_eq!(again.models, models);
    }
    t.close().await;
}

fn limits<const N: usize>(limits: [(&str, i64); N]) -> Option<indexmap::IndexMap<String, i64>> {
    Some(limits.into_iter().map(|(model, limit)| (model.to_owned(), limit)).collect())
}

/// "the selected model's autocompact limit is the CLI process's, in tokens"
#[rt::test]
async fn the_models_autocompact_limit_is_the_processes_in_tokens() {
    let t = setup(true).await;
    let auto_compact_limits = limits([("first", 300_000), ("second", 200_000)]);
    t.adapter.start_session(StartSessionInput { auto_compact_limits, ..t.start.clone() }).await.unwrap();
    t.send("test").await;
    assert_eq!(
        t.payload("thread.token-usage.updated").await["usage"],
        json!({ "usedTokens": 5, "maxTokens": 500_000, "autoCompactAtTokens": 300_000 })
    );
    assert_eq!(t.payload("content.delta").await["delta"], "first/default/300000/false/");
    t.close().await;
}

/// "a limit over what the model has is said in the chat"
#[rt::test]
async fn a_limit_over_what_the_model_has_is_said_in_the_chat() {
    let t = setup(true).await;
    t.adapter.start_session(StartSessionInput { auto_compact_limits: limits([("first", 700_000)]), ..t.start.clone() }).await.unwrap();
    t.send("test").await;
    let warning = t.payload("runtime.warning").await;
    assert!(rt::re!("500,000 tokens.*700,000").test(warning["message"].as_str().unwrap()), "{warning}");
    t.close().await;
}

/// "full access grants only one use and leaves interactions to the user"
#[rt::test]
async fn full_access_grants_one_use_and_leaves_interactions_to_the_user() {
    let t = setup(true).await;
    t.adapter.start_session(StartSessionInput { runtime_mode: RuntimeMode::FullAccess, ..t.start.clone() }).await.unwrap();
    t.send("test").await;
    assert_eq!(t.payload("turn.completed").await["state"], "completed");
    t.send("question").await;
    let question = t.next("user-input.requested").await;
    let request_id = question["requestId"].as_str().unwrap();
    assert!(!request_id.is_empty());
    let answers: Map<String, Value> = [("interaction_123".to_owned(), json!(["2"]))].into_iter().collect();
    t.adapter.respond_to_user_input("t", request_id, answers, Default::default()).await.unwrap();
    assert_eq!(t.payload("turn.completed").await["state"], "completed");
    t.send("expired").await;
    let auth = t.next("auth.status").await;
    assert!(!auth.to_string().contains("private token data"), "{auth}");
    let failure = t.next("turn.completed").await;
    assert_eq!(failure["payload"]["state"], "failed");
    assert!(!failure.to_string().contains("private token data"), "{failure}");
    t.close().await;
}
