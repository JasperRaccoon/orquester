//! Port of apps/daemon/src/workflows/agent/watch.test.ts
use super::*;
use async_trait::async_trait;
use orq_api_5::api_pkg::{HtmlRenderReference, RegistryKind, SessionStatus};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentChatSessionSummaryFields, ChatBusySwitchState, ChatBusySwitchStep, LatestTurnSummary,
};
use orq_contracts_1::mcp::daemon_api_contract::{
    DaemonEventListener, DaemonOutcome, DaemonRefusal, DaemonResponse, HtmlPreview, HtmlPreviewRequest, HtmlRenderPublishRequest,
    UploadAttachmentMeta, UploadAttachmentResponse,
};
use orq_workflows_1::workflows::contracts::ClockTimer;
use rt::stream::Readable;

const T0: &str = "2026-11-14T06:00:00.000Z";

/// Stands still; its timers never fire.
struct StoppedClock;
impl Clock for StoppedClock {
    fn now(&self) -> Date {
        Date::parse(T0)
    }
    fn set_timeout(&self, _f: Box<dyn FnOnce()>, _ms: i64) -> ClockTimer {
        ClockTimer::new(|| ())
    }
}

/// One chat, idle on every other count: settled turn, no requests, no background work.
struct FakeApi(SessionSummary);

#[async_trait(?Send)]
impl DaemonApi for FakeApi {
    async fn request(&self, method: DaemonMethod, path: &str, _opts: DaemonRequestOptions) -> Result<DaemonResponse> {
        if method == DaemonMethod::Get && path == "/api/sessions" {
            return Ok(DaemonResponse { status: 200, body: json!([json::to_value(&self.0)]) });
        }
        if method == DaemonMethod::Get && path == agent_chat_routes::thread(&self.0.id) {
            let head = json!({
                "id": self.0.id, "projectPath": "/w/p", "cwd": "/w/p", "title": "chat", "adapter": "claude", "refId": "claude", "accountId": "",
                "home": "account", "modelSelection": { "model": "" }, "runtimeMode": "auto",
                "session": { "status": "ready", "activeTurnId": null }, "turnCount": 0, "seq": 0, "createdAt": T0, "updatedAt": T0,
            });
            let pending = json!({ "approvals": [], "userInputs": [] });
            let thread =
                json!({ "head": head, "turns": [], "pending": pending, "items": [], "checkpoints": [], "roster": [], "seq": 0 });
            return Ok(DaemonResponse { status: 200, body: json!({ "kind": "snapshot", "thread": thread }) });
        }
        Ok(DaemonResponse { status: 404, body: Value::Null })
    }
    async fn upload_attachment(&self, _session_id: &str, _meta: UploadAttachmentMeta, _bytes: Readable) -> Result<UploadAttachmentResponse> {
        Err(Error::new("no uploads in tests"))
    }
    fn subscribe(&self, _listener: DaemonEventListener) -> Subscription {
        Subscription::new(|| ())
    }
    async fn publish_html_render(&self, _request: HtmlRenderPublishRequest) -> Result<DaemonOutcome<HtmlRenderReference>> {
        Ok(Err(DaemonRefusal::new("UNAVAILABLE", "no pages in tests")))
    }
    async fn preview_html_render(&self, _request: HtmlPreviewRequest) -> Result<DaemonOutcome<HtmlPreview>> {
        Ok(Err(DaemonRefusal::new("UNAVAILABLE", "no pages in tests")))
    }
    fn fs_root(&self) -> String {
        "/w".into()
    }
    fn workspaces_dir(&self) -> String {
        "/w".into()
    }
}

async fn wait(summary: SessionSummary) -> IdleWaitResult {
    wait_for_idle(WaitForIdleInput {
        api: Rc::new(FakeApi(summary)),
        session_id: "s1".into(),
        clock: Rc::new(StoppedClock),
        signal: AbortSignal::never(),
        until: Date::parse(T0),
        logger: None,
    })
    .await
}

/// a chat a busy account switch fences is not idle: a gate's message waits instead of re-posting into the fence
#[rt::test]
async fn a_chat_a_busy_account_switch_fences_is_not_idle() {
    let switch = ChatBusySwitchState {
        command_id: "sw-1".into(),
        from_account_id: "acc1".into(),
        to_account_id: "acc2".into(),
        started_at: T0.into(),
        step: ChatBusySwitchStep::Settling,
        goal: None,
    };
    let latest = LatestTurnSummary { turn_id: Some("t1".into()), state: TurnState::Completed, started_at: None, completed_at: None };
    let summary = SessionSummary {
        id: "s1".into(),
        kind: RegistryKind::AgentChat,
        ref_id: "claude".into(),
        title: "chat".into(),
        project_path: "/w/p".into(),
        cwd: "/w/p".into(),
        status: SessionStatus::Running,
        created_at: T0.into(),
        chat: AgentChatSessionSummaryFields {
            chat_session_status: Some(ThreadSessionStatus::Ready),
            latest_turn: Some(Some(latest)),
            background_liveness: Some(None),
            ..Default::default()
        },
        account_switch: Some(Some(switch)),
        ..Default::default()
    };
    assert_eq!(wait(summary.clone()).await, IdleWaitResult::Timeout);
    assert_eq!(wait(SessionSummary { account_switch: Some(None), ..summary }).await, IdleWaitResult::Idle);
}
