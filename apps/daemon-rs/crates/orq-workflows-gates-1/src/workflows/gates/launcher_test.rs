//! TS has no test file for this module (the gate block's tests cover it): these pin the delivery on its own.
use super::super::test_support::{MINUTE, Quiet, START};
use super::*;
use orq_contracts_1::mcp::daemon_api_contract::{DaemonMethod, DaemonResponse};
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_workflows_agent_1::workflows::agent::testing::fake_clock::FakeClock;
use rt::json::Value;
use std::cell::RefCell;

fn answer(status: i64, body: Value) -> DaemonResponse {
    DaemonResponse { status, body }
}

/// What a delivery that may take `minutes` ends on when its posts first meet `errors` in turn, the posts it made, and the fake time it took. No session
/// is listed.
async fn deliver(errors: Vec<(i64, &'static str)>, minutes: i64) -> (LauncherDelivery, Vec<Value>, i64) {
    let errors = RefCell::new(errors.into_iter());
    let post = move |_: &_| {
        let error = errors.borrow_mut().next();
        Ok(error.map_or_else(|| answer(200, json!({ "seq": 1 })), |(status, code)| answer(status, json!({ "code": code, "message": "no" }))))
    };
    let api = FakeDaemonApi::new().on(DaemonMethod::Get, "*", answer(200, json!([]))).on_fn(DaemonMethod::Post, "*", post);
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
    let posts = api.calls.take().into_iter().filter_map(|call| call.body).collect();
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
