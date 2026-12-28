//! More refusals and failure codes than the TS tests of this route (service-boxes.test.ts, ported in orq-agent-chat-5).
use super::*;
use async_trait::async_trait;
use fastify::{FastifyOptions, Inject, InjectResponse};
use orq_boxes_1::boxes::contracts::BoxTranscriptRequest;
use rt::Error;
use rt::abort::AbortSignal;
use rt::events::Subscription;
use std::cell::RefCell;

/// What the sync track was asked, and what it answers.
#[derive(Default)]
struct Fake {
    calls: RefCell<Vec<String>>,
    failure: RefCell<Option<Error>>,
    logs: RefCell<Vec<String>>,
}
impl Fake {
    fn answer(&self, call: String) -> rt::Result<()> {
        self.calls.borrow_mut().push(call);
        self.failure.borrow().clone().map_or(Ok(()), Err)
    }
}
#[async_trait(?Send)]
impl BoxConfigSync for Fake {
    async fn ensure_synced(&self, id: &str, scope: &BoxSyncScope, _: AbortSignal, _: BoxEnsureSyncedOptions) -> rt::Result<()> {
        self.answer(format!("ensureSynced {id} {} {:?}", scope.config_roots.join(","), scope.thread_id))
    }
    fn watch(&self, _: &str, _: &BoxSyncScope) -> rt::Result<Subscription> {
        unreachable!("the route never watches")
    }
    async fn turn_ended(&self, id: &str, thread_id: &str) -> rt::Result<()> {
        self.answer(format!("turnEnded {id} {thread_id}"))
    }
    fn turn_started(&self, id: &str, thread_id: &str) -> rt::Result<()> {
        self.answer(format!("turnStarted {id} {thread_id}"))
    }
}
#[async_trait(?Send)]
impl BoxTranscriptSync for Fake {
    async fn push_for_resume(&self, id: &str, request: &BoxTranscriptRequest, _: AbortSignal) -> rt::Result<()> {
        self.answer(format!("pushForResume {id} {} {:?}", request.cwd, request.session_ref))
    }
    async fn pull_after_turn(&self, id: &str, request: &BoxTranscriptRequest, _: AbortSignal) -> rt::Result<()> {
        self.answer(format!("pullAfterTurn {id} {} {:?}", request.cwd, request.session_ref))
    }
}
impl Logger for Fake {
    fn warn(&self, line: &str) {
        self.logs.borrow_mut().push(line.to_owned());
    }
}

fn app() -> (Fastify, Rc<Fake>) {
    let fake = Rc::new(Fake::default());
    let app = Fastify::new(FastifyOptions::default());
    register_box_host_routes(
        &app,
        BoxHostRoutesDeps {
            authorize_host: Rc::new(|header| header == Some("Bearer host")),
            sync: fake.clone(),
            transcripts: fake.clone(),
            logger: Some(fake.clone()),
        },
    );
    (app, fake)
}
async fn post(app: &Fastify, body: &Value) -> InjectResponse {
    app.inject(Inject::post(daemon_routes_for_host::BOX_SYNC).header("authorization", "Bearer host").json(body)).await.unwrap()
}

#[rt::test]
async fn carries_every_op_to_the_sync_track_and_answers_204() {
    let (app, fake) = app();
    let transcript = json!({ "agent": "codex", "configRoot": "/c", "cwd": "/w", "sessionRef": null });
    for body in [
        json!({ "op": "ensureSynced", "boxId": "b1", "scope": { "agent": "claude", "configRoots": ["/a", "/b"], "threadId": null } }),
        json!({ "op": "pushForResume", "boxId": "b1", "transcript": transcript }),
        json!({ "op": "pullAfterTurn", "boxId": "b1", "transcript": transcript }),
        json!({ "op": "turnStarted", "boxId": "b1", "threadId": "t1" }),
        json!({ "op": "turnEnded", "boxId": "b1", "threadId": "t1" }),
    ] {
        let answer = post(&app, &body).await;
        assert_eq!((answer.status_code, answer.body()), (204, ""), "{body}");
    }
    assert_eq!(
        *fake.calls.borrow(),
        ["ensureSynced b1 /a,/b None", "pushForResume b1 /w None", "pullAfterTurn b1 /w None", "turnStarted b1 t1", "turnEnded b1 t1"]
    );
}

#[rt::test]
async fn only_the_agent_host_and_only_a_whole_request_reach_the_sync_track() {
    let (app, fake) = app();
    let stranger = Inject::post(daemon_routes_for_host::BOX_SYNC).json(&json!({ "op": "turnEnded", "boxId": "b1", "threadId": "t1" }));
    let stranger = app.inject(stranger).await.unwrap();
    assert_eq!(stranger.status_code, 401);
    assert_eq!(stranger.json().unwrap()["code"], "UNAUTHORIZED");

    let scope = |agent: &str, roots: Value, thread: Value| {
        let scope = json!({ "agent": agent, "configRoots": roots, "threadId": thread });
        json!({ "op": "ensureSynced", "boxId": "b1", "scope": scope })
    };
    let mut no_thread = scope("claude", json!([]), Value::Null);
    no_thread["scope"].as_object_mut().unwrap().remove("threadId");
    for body in [
        json!([]),
        json!({ "op": "turnEnded", "boxId": "../b1", "threadId": "t1" }),
        json!({ "op": "turnEnded", "boxId": "b1\n", "threadId": "t1" }),
        json!({ "op": "turnEnded", "boxId": "b1", "threadId": null }),
        json!({ "op": "turnEnded", "boxId": "b1", "threadId": "t".repeat(257) }),
        json!({ "op": "later", "boxId": "b1", "threadId": "t1" }),
        json!({ "op": "pushForResume", "boxId": "b1", "transcript": { "agent": "codex", "configRoot": "/c", "cwd": "w", "sessionRef": null } }),
        scope("cursor", json!([]), Value::Null),
        scope("claude", json!(["relative"]), Value::Null),
        scope("claude", json!(["/a\0b"]), Value::Null),
        scope("claude", json!(vec!["/a"; 17]), Value::Null),
        scope("claude", json!([]), json!("")),
        no_thread,
    ] {
        let answer = post(&app, &body).await;
        assert_eq!(answer.status_code, 400, "{body}");
        assert_eq!(answer.json().unwrap(), json!({ "code": "INVALID_ARGUMENT", "message": "Not a box sync request." }));
    }
    assert!(fake.calls.borrow().is_empty());
}

#[rt::test]
async fn a_failure_keeps_its_code_and_only_a_box_that_is_not_ready_is_409() {
    let (app, fake) = app();
    let body = json!({ "op": "turnStarted", "boxId": "b1", "threadId": "t1" });
    let cases = [
        (Error::new("still booting").with_code("BOX_NOT_READY"), 409, "BOX_NOT_READY", "still booting"),
        (Error::new("no link").with_code("BOX_GONE"), 500, "BOX_GONE", "no link"),
        (Error::new("boom"), 500, "BOX_SYNC_FAILED", "boom"),
    ];
    for (error, status, code, message) in cases {
        *fake.failure.borrow_mut() = Some(error);
        let answer = post(&app, &body).await;
        assert_eq!(answer.status_code, status);
        assert_eq!(answer.json().unwrap(), json!({ "code": code, "message": message }));
        assert_eq!(fake.logs.borrow().last().unwrap(), &format!("boxes: the agent host's turnStarted for b1 failed {message}"));
    }
}
