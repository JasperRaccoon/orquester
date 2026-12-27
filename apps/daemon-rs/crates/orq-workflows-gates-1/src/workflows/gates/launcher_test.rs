//! TS has no test file for this module (the gate block's tests cover it): these pin the delivery on its own.
use super::super::test_support::{MINUTE, Quiet, START};
use super::*;
use async_trait::async_trait;
use orq_api_5::api_pkg::HtmlRenderReference;
use orq_contracts_1::mcp::daemon_api_contract::{
    DaemonEventListener, DaemonMethod, DaemonOutcome, DaemonRefusal, DaemonRequestOptions, DaemonResponse, HtmlPreview, HtmlPreviewRequest,
    HtmlRenderPublishRequest, UploadAttachmentMeta, UploadAttachmentResponse,
};
use orq_workflows_agent_1::workflows::agent::testing::fake_clock::FakeClock;
use rt::events::Subscription;
use rt::json::Value;
use rt::stream::Readable;
use std::cell::RefCell;

/// Answers each post with the next scripted error, then takes it; lists no session.
#[derive(Default)]
struct Scripted {
    errors: RefCell<Vec<(u16, &'static str)>>,
    posts: RefCell<Vec<Value>>,
}

#[async_trait(?Send)]
impl DaemonApi for Scripted {
    async fn request(&self, method: DaemonMethod, _: &str, opts: DaemonRequestOptions) -> Result<DaemonResponse> {
        if method == DaemonMethod::Get {
            return Ok(DaemonResponse { status: 200, body: json!([]) });
        }
        self.posts.borrow_mut().extend(opts.body);
        let mut errors = self.errors.borrow_mut();
        if errors.is_empty() {
            return Ok(DaemonResponse { status: 200, body: json!({ "seq": 1 }) });
        }
        let (status, code) = errors.remove(0);
        Ok(DaemonResponse { status: status.into(), body: json!({ "code": code, "message": "no" }) })
    }
    async fn upload_attachment(&self, _: &str, _: UploadAttachmentMeta, _: Readable) -> Result<UploadAttachmentResponse> {
        Err(rt::Error::new("no uploads in tests"))
    }
    fn subscribe(&self, _: DaemonEventListener) -> Subscription {
        Subscription::new(|| ())
    }
    async fn publish_html_render(&self, _: HtmlRenderPublishRequest) -> Result<DaemonOutcome<HtmlRenderReference>> {
        Ok(Err(DaemonRefusal::new("UNAVAILABLE", "no pages in tests")))
    }
    async fn preview_html_render(&self, _: HtmlPreviewRequest) -> Result<DaemonOutcome<HtmlPreview>> {
        Ok(Err(DaemonRefusal::new("UNAVAILABLE", "no pages in tests")))
    }
    fn fs_root(&self) -> String {
        "/w".into()
    }
    fn workspaces_dir(&self) -> String {
        "/w".into()
    }
}

/// What a delivery that may take `minutes` ends on, the posts it made, and the fake time it took.
async fn deliver(errors: Vec<(u16, &'static str)>, minutes: i64) -> (LauncherDelivery, Vec<Value>, i64) {
    let api = Rc::new(Scripted { errors: RefCell::new(errors), ..Default::default() });
    let clock = FakeClock::starting_at(START);
    let start = clock.now().get_time();
    let input = DeliverToLauncherInput {
        api: api.clone(),
        session_id: "chat".into(),
        command_id: "cmd-1".into(),
        text: "Decide".into(),
        clock: clock.clone(),
        signal: AbortSignal::never(),
        until: Date::new(start + (minutes * MINUTE) as f64),
        log: Some(Rc::new(Quiet)),
    };
    let work = rt::spawn(deliver_to_launcher(input));
    let delivery = clock.drive(work).await.unwrap();
    let posts = api.posts.borrow().clone();
    (delivery, posts, (clock.now().get_time() - start) as i64)
}

/// A new turn only, and a daemon that is away is asked again 5 s later under the same command id.
#[rt::test]
async fn reposts_under_the_same_command_id() {
    let (delivery, posts, took) = deliver(vec![(500, "INTERNAL"), (500, "INTERNAL")], 60).await;
    assert_eq!((delivery, took), (LauncherDelivery::Delivered, 10_000));
    let post = json!({ "input": "Decide", "interactionMode": "default", "ifIdle": true, "commandId": "cmd-1" });
    assert_eq!(posts, [post.clone(), post.clone(), post]);
}

/// What each refusal ends the delivery on.
#[rt::test]
async fn refusals() {
    for (error, expected) in [
        ((404, "THREAD_NOT_FOUND"), LauncherDelivery::Closed),
        ((409, "COMMAND_REJECTED"), LauncherDelivery::Refused { message: "no".into() }),
        // Busy, then no longer listed.
        ((409, "TURN_NOT_IDLE"), LauncherDelivery::Closed),
    ] {
        let (delivery, posts, _) = deliver(vec![error], 60).await;
        assert_eq!((delivery, posts.len()), (expected, 1), "{error:?}");
    }
    let (delivery, posts, _) = deliver(vec![(500, "INTERNAL")], 0).await;
    assert_eq!((delivery, posts.len()), (LauncherDelivery::Timeout, 0));
}
