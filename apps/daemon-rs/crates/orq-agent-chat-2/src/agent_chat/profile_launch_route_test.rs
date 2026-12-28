//! Beyond the TS test of this route (service-profiles.test.ts, ported in orq-agent-chat-5 service_profiles_test.rs): the field limits,
//! what is logged, and that a refused request resolves nothing.
use super::*;
use fastify::{FastifyOptions, Inject, InjectResponse};
use rt::Error;
use std::cell::RefCell;

/// What was asked of `resolve`, and what it answers.
#[derive(Default)]
struct Fake {
    asked: RefCell<Vec<(String, String, Option<String>)>>,
    failure: RefCell<Option<Error>>,
    logs: RefCell<Vec<String>>,
}
impl Logger for Fake {
    fn warn(&self, line: &str) {
        self.logs.borrow_mut().push(line.to_owned());
    }
}

fn app() -> (Fastify, Rc<Fake>) {
    let fake = Rc::new(Fake::default());
    let app = Fastify::new(FastifyOptions::default());
    let resolve = fake.clone();
    register_thread_launch_profile_route(
        &app,
        ThreadLaunchProfileRouteDeps {
            authorize_host: Rc::new(|header| header == Some("Bearer host")),
            resolve: Rc::new(move |thread_id, profile_id, account_id| {
                resolve.asked.borrow_mut().push((thread_id, profile_id, account_id));
                let answer = resolve.failure.borrow().clone().map_or_else(|| Ok(ThreadLaunchProfileResponse::default()), Err);
                Box::pin(async { answer })
            }),
            logger: Some(fake.clone()),
        },
    );
    (app, fake)
}
async fn post(app: &Fastify, body: &Value) -> InjectResponse {
    let post = Inject::post(daemon_routes_for_host::THREAD_LAUNCH_PROFILE).header("authorization", "Bearer host");
    app.inject(post.json(body)).await.unwrap()
}

#[rt::test]
async fn answers_the_resolved_launch_to_the_agent_host_only() {
    let (app, fake) = app();
    let body = json!({ "threadId": "t1", "profileId": "p1", "accountId": "" });
    let stranger = app.inject(Inject::post(daemon_routes_for_host::THREAD_LAUNCH_PROFILE).json(&body)).await.unwrap();
    assert_eq!(stranger.status_code, 401);
    assert_eq!(stranger.json().unwrap()["code"], "UNAUTHORIZED");
    assert!(fake.asked.borrow().is_empty());

    let launch = post(&app, &body).await;
    assert_eq!((launch.status_code, launch.json().unwrap()), (200, json!({ "profile": null })));
    post(&app, &json!({ "threadId": "t1", "profileId": "p1" })).await;
    let asked = |account: Option<&str>| ("t1".to_owned(), "p1".to_owned(), account.map(str::to_owned));
    assert_eq!(*fake.asked.borrow(), [asked(Some("")), asked(None)], "the account only when sent");
}

#[rt::test]
async fn a_malformed_request_is_400_and_resolves_nothing() {
    let (app, fake) = app();
    for body in [
        json!([]),
        json!({ "threadId": "t1" }),
        json!({ "threadId": "", "profileId": "p1" }),
        json!({ "threadId": "t".repeat(257), "profileId": "p1" }),
        json!({ "threadId": "t1", "profileId": "p".repeat(129) }),
        json!({ "threadId": "t1", "profileId": "p1", "accountId": null }),
        json!({ "threadId": "t1", "profileId": "p1", "accountId": 7 }),
    ] {
        let answer = post(&app, &body).await;
        assert_eq!(answer.status_code, 400, "{body}");
        assert_eq!(answer.json().unwrap(), json!({ "code": "INVALID_ARGUMENT", "message": "threadId and profileId are required." }));
    }
    assert!(fake.asked.borrow().is_empty());
}

/// 503 lets the host launch from its persisted profile; every other refusal fails the start.
#[rt::test]
async fn a_refusal_keeps_its_code_and_what_is_no_refusal_is_503() {
    let (app, fake) = app();
    let cases = [
        (Some("THREAD_NOT_FOUND"), 404, "THREAD_NOT_FOUND"),
        (Some("PROFILE_NOT_READY"), 409, "PROFILE_NOT_READY"),
        (Some("PROFILES_UNAVAILABLE"), 503, "UNAVAILABLE"),
        (None, 503, "UNAVAILABLE"),
    ];
    for (thrown, status, code) in cases {
        let error = Error::new("why");
        *fake.failure.borrow_mut() = Some(thrown.map_or(error.clone(), |code| error.with_code(code)));
        let answer = post(&app, &json!({ "threadId": "t1", "profileId": "p1" })).await;
        assert_eq!(answer.status_code, status);
        assert_eq!(answer.json().unwrap(), json!({ "code": code, "message": "why" }));
        assert_eq!(fake.logs.borrow().len(), usize::from(thrown.is_none()), "only an unexpected failure is logged");
    }
}
