//! What scheduled-prompts.test.ts (ported beside its host, in orq-adapter-codex-7) leaves out: a repeated id, and the routes' refusals.
use super::*;
use crate::agent_chat::scheduled_prompt_routes::{ScheduledPromptRouteDeps, register_scheduled_prompt_routes};
use async_trait::async_trait;
use fastify::{Fastify, FastifyOptions, Inject};
use orq_api_agent_chat_13::api_pkg::agent_chat::{HtmlRenderReference, agent_chat_routes};
use orq_contracts_1::mcp::daemon_api_contract::{
    DaemonEventListener, DaemonOutcome, DaemonResponse, HtmlPreview, HtmlPreviewRequest, HtmlRenderPublishRequest, UploadAttachmentMeta,
    UploadAttachmentResponse,
};
use rt::Error;
use rt::date::Date;
use rt::stream::Readable;
use serde_json::json as object;

const NOW: i64 = 1_800_000_000_000;

/// One open chat, `s1`, and its prompts.
#[derive(Default)]
struct Chat {
    prompts: RefCell<Vec<ScheduledPrompt>>,
    lifecycle: SessionLifecycle,
}
impl ScheduledPromptsChat for Chat {
    fn get(&self, id: &str) -> Option<SessionSummary> {
        (id == "s1").then(|| SessionSummary { id: id.to_owned(), ..Default::default() })
    }
    fn list(&self) -> Vec<SessionSummary> {
        self.get("s1").into_iter().collect()
    }
    fn scheduled_prompts_of(&self, _: &str) -> Vec<ScheduledPrompt> {
        self.prompts.borrow().clone()
    }
    fn set_scheduled_prompts(&self, _: &str, prompts: &[ScheduledPrompt]) {
        self.prompts.replace(prompts.to_vec());
    }
    fn lifecycle(&self) -> &SessionLifecycle {
        &self.lifecycle
    }
}

/// Time stands still; no timer fires.
struct Still;
impl Clock for Still {
    fn now(&self) -> Date {
        Date::from_ms(NOW)
    }
    fn set_timeout(&self, _: Box<dyn FnOnce()>, _: i64) -> ClockTimer {
        ClockTimer::new(|| ())
    }
}

/// An idle chat whose host refuses every turn.
#[derive(Default)]
struct RefusingHost {
    posts: Cell<usize>,
}
#[async_trait(?Send)]
impl DaemonApi for RefusingHost {
    async fn request(&self, method: DaemonMethod, _: &str, _: DaemonRequestOptions) -> Result<DaemonResponse> {
        if method == DaemonMethod::Get {
            let session = object!({ "status": "ready", "activeTurnId": null });
            let body = object!({ "head": { "session": session }, "pending": { "approvals": [], "userInputs": [] }, "recentTurns": [] });
            return Ok(DaemonResponse { status: 200, body });
        }
        self.posts.set(self.posts.get() + 1);
        assert!(self.posts.get() < 5, "posted over and over");
        Ok(DaemonResponse { status: 409, body: object!({ "error": { "code": "COMMAND_REJECTED", "message": "No." } }) })
    }
    async fn upload_attachment(&self, _: &str, _: UploadAttachmentMeta, _: Readable) -> Result<UploadAttachmentResponse> {
        Err(Error::new("unused"))
    }
    fn subscribe(&self, _: DaemonEventListener) -> Subscription {
        Subscription::new(|| {})
    }
    async fn publish_html_render(&self, _: HtmlRenderPublishRequest) -> Result<DaemonOutcome<HtmlRenderReference>> {
        Err(Error::new("unused"))
    }
    async fn preview_html_render(&self, _: HtmlPreviewRequest) -> Result<DaemonOutcome<HtmlPreview>> {
        Err(Error::new("unused"))
    }
    fn fs_root(&self) -> String {
        "/w".to_owned()
    }
    fn workspaces_dir(&self) -> String {
        "/w".to_owned()
    }
}

fn scheduler_of(chat: &Rc<Chat>) -> Rc<ChatScheduledPrompts> {
    ChatScheduledPrompts::new(ScheduledPromptsOptions::new(chat.clone(), Rc::new(Still)))
}

/// Two records of one id (a hand-edited sessions.json): both hear the refusal, so the second is not posted again without end.
#[rt::test]
async fn a_refusal_ends_every_record_of_a_repeated_id() {
    let chat = Rc::new(Chat::default());
    let record = object!({ "id": "p", "createdAt": date::iso(NOW), "sendAt": date::iso(NOW), "input": "hi", "state": "scheduled", "attempts": 0 });
    let prompt: ScheduledPrompt = json::from_value(record).unwrap();
    chat.set_scheduled_prompts("s1", &[prompt.clone(), prompt.clone()]);
    let (scheduler, host) = (scheduler_of(&chat), Rc::new(RefusingHost::default()));
    scheduler.start();
    scheduler.attach_api(host.clone());
    scheduler.wake("s1");
    scheduler.idle().await;
    assert_eq!(host.posts.get(), 1);
    let failed = ScheduledPrompt { state: ScheduledPromptState::Failed, error: Some("No.".into()), attempts: 1, ..prompt };
    assert_eq!(*chat.prompts.borrow(), [failed.clone(), failed]);
    scheduler.stop();
}

/// The routes answer the scheduler's refusals in the chat envelope, each under its status.
#[rt::test]
async fn the_routes_answer_refusals_in_the_chat_envelope() {
    let scheduler = Rc::new(RefCell::new(None));
    let server = Fastify::new(FastifyOptions::default());
    let wired = scheduler.clone();
    register_scheduled_prompt_routes(
        &server,
        ScheduledPromptRouteDeps { scheduler: Rc::new(move || wired.borrow().clone()), is_chat_session: Rc::new(|id| id == "s1") },
    );
    let ask = async |request: Inject| {
        let answer = server.inject(request).await.unwrap();
        (answer.status_code, answer.json().unwrap())
    };
    let create = |id: &str, body: Value| Inject::post(agent_chat_routes::scheduled_prompts(id)).json(&body);
    let refusal = |code: &str, message: &str| object!({ "error": { "code": code, "message": message } });

    let (status, body) = ask(create("nope", object!({}))).await;
    assert_eq!((status, body), (404, refusal("THREAD_NOT_FOUND", "No chat session with that id.")));
    let (status, body) = ask(create("s1", object!({}))).await;
    assert_eq!((status, body), (503, refusal("HOST_UNAVAILABLE", "The daemon is still starting. Try again in a moment.")));

    scheduler.replace(Some(scheduler_of(&Rc::new(Chat::default()))));
    let (status, body) = ask(create("s1", object!({ "id": "p", "sendAt": "soon" }))).await;
    assert_eq!((status, body), (400, refusal("INVALID_COMMAND", "sendAt must be a time.")));
    let (status, body) = ask(create("s1", object!({ "id": "p", "sendAt": date::iso(NOW + 1), "input": " hi " }))).await;
    assert_eq!((status, &body["scheduledPrompts"][0]["preview"]), (200, &object!("hi")));
    let gone = Inject::delete(agent_chat_routes::scheduled_prompt("s1", "q"));
    assert_eq!(ask(gone).await, (404, refusal("ITEM_NOT_FOUND", "That scheduled prompt was already sent or cancelled.")));
    let (status, body) = ask(Inject::delete(agent_chat_routes::scheduled_prompt("s1", "p"))).await;
    assert_eq!((status, &body["scheduledPrompts"], &body["cancelled"]["input"]), (200, &object!([]), &object!("hi")));
}
