//! Port of apps/daemon/src/push.test.ts
//!
//! Agent pushes: `notify_user`'s payload and rate limits (a fake clock), the
//! approval-card push, and `POST /api/push/notify` keyed on the request's principal, never on its body. Here, above `orq-root-5`'s push
//! service, because its route test goes through `InjectDaemonApi`.
use crate::mcp::daemon_api::{DaemonApi, DaemonMethod, DaemonRequestOptions, DaemonResponse, InjectDaemonApi, InjectDaemonApiOptions, with_principal};
use crate::mcp::principal::register_principal_hook;
use fastify::{Fastify, FastifyOptions};
use orq_api_5::api_pkg::{PushNotificationEvent, PushNotifyRequest, PushSubscribeRequest, PushSubscriptionKeys, SessionSummary};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentPrincipal, CallerPrincipal};
use orq_mcp_3::mcp::fixtures::chat_summary;
use orq_root_3::broadcaster::Broadcaster;
use orq_root_5::push::{
    AGENT_PUSH_CREDENTIAL_INTERVAL_MS, AGENT_PUSH_THREAD_INTERVAL_MS, AgentPushOutcome, PushRate, PushService, PushServiceOptions,
    SIGN_IN_ALERT_INTERVAL_MS, StructuralPushType, is_valid_push_endpoint, push_rate_key, register_push_notify_route,
};
use orq_workflows_1::workflows::notifier::{WorkflowGatePushPayload, WorkflowPushPayload};
use orq_root_5::repo_identities::safe_fetch::LookupAll;
use rt::console::Logger;
use rt::dns::LookupAddress;
use rt::events::Subscription;
use rt::testing::{TempDir, temp_dir};
use rt::{Error, Result, json, str16};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use web_push_js::{SendResult, mock_send_notification};

const DEVICE: &str = "https://push.example.com/device-1";

#[derive(Default)]
struct Errors(RefCell<Vec<String>>);
impl Logger for Errors {
    fn error(&self, line: &str) {
        self.0.borrow_mut().push(line.into());
    }
}

/// A [`PushService`] over a temp push.json with one subscription, a fake clock, and every payload it sends.
struct Rig {
    push: Rc<PushService>,
    sent: Rc<RefCell<Vec<Value>>>,
    /// What each host of a push resolves to: an address of a push service, unless a test names another.
    addresses: Rc<RefCell<HashMap<String, &'static str>>>,
    clock: Rc<Cell<i64>>,
    errors: Rc<Errors>,
    mock: Subscription,
    _dir: TempDir,
}
impl Drop for Rig {
    fn drop(&mut self) {
        self.mock.off();
    }
}
type Observer = Rc<dyn Fn(&PushNotificationEvent) -> Result<()>>;

async fn rig_with(on_notification: Option<Observer>) -> Rig {
    let dir = temp_dir("orq-push-");
    let sent = Rc::new(RefCell::new(Vec::new()));
    let payloads = sent.clone();
    let mock = mock_send_notification(move |_, payload, options| {
        assert!(options.agent.is_some(), "the connection is pinned to the checked addresses");
        payloads.borrow_mut().push(json::parse(payload.as_str().unwrap()).unwrap());
        async { Ok(SendResult { status_code: 201, body: String::new(), headers: Default::default() }) }
    });
    let clock = Rc::new(Cell::new(rt::date::parse("2026-10-15T12:00:00.000Z") as i64));
    let now = clock.clone();
    let errors = Rc::new(Errors::default());
    let addresses: Rc<RefCell<HashMap<String, &'static str>>> = Rc::default();
    let named = addresses.clone();
    let lookup: LookupAll = Rc::new(move |hostname| {
        let address = named.borrow().get(&hostname).copied().unwrap_or("8.8.8.8");
        Box::pin(async move { Ok(vec![LookupAddress { address: address.into(), family: if address.contains(':') { 6 } else { 4 } }]) })
    });
    let options = PushServiceOptions { now: Some(Rc::new(move || now.get())), on_notification, lookup: Some(lookup) };
    let push = PushService::new(dir.join("push.json"), Some(errors.clone()), options);
    let keys = PushSubscriptionKeys { p256dh: "p".into(), auth: "a".into() };
    push.subscribe(PushSubscribeRequest { endpoint: DEVICE.into(), keys, user_agent: None }).await.unwrap();
    Rig { push, sent, addresses, clock, errors, mock, _dir: dir }
}
async fn rig() -> Rig {
    rig_with(None).await
}
/// A rig, and what its observer was told.
async fn observed() -> (Rig, Rc<RefCell<Vec<Value>>>) {
    let seen = Rc::new(RefCell::new(Vec::new()));
    let told = seen.clone();
    let observer: Observer = Rc::new(move |event| {
        told.borrow_mut().push(json::to_value(event));
        Ok(())
    });
    (rig_with(Some(observer)).await, seen)
}

fn agent(thread_id: &str) -> CallerPrincipal {
    AgentPrincipal { thread_id: thread_id.into(), project_path: "/w/acme/api".into(), ..Default::default() }.into()
}
fn external(credential_id: &str) -> CallerPrincipal {
    CallerPrincipal::External { credential_id: Some(credential_id.into()) }
}
fn thread(thread_id: &str) -> Option<PushRate> {
    push_rate_key(Some(&agent(thread_id)))
}
fn titled(title: &str) -> PushNotifyRequest {
    PushNotifyRequest { title: title.into(), ..Default::default() }
}
fn session(id: &str, title: &str, project_path: &str) -> SessionSummary {
    SessionSummary { id: id.into(), title: title.into(), project_path: project_path.into(), ..chat_summary() }
}
fn units(value: &Value) -> usize {
    str16::len(value.as_str().unwrap())
}
const fn sent_to(sent: i64) -> AgentPushOutcome {
    AgentPushOutcome::Sent { sent }
}
fn is_sent(outcome: AgentPushOutcome) -> bool {
    matches!(outcome, AgentPushOutcome::Sent { .. })
}

/// notify_user's push: flattened, capped text, deep-linked to the chat, and never an action button
#[rt::test]
async fn notify_users_push_is_flattened_capped_and_deep_linked() {
    let Rig { push, sent, .. } = &rig().await;
    let request = PushNotifyRequest {
        title: "Build\nfinished \u{202e}evil\u{7}".into(),
        body: Some("All 412 tests pass.\nReady for review.".into()),
        session_id: Some("c1".into()),
    };
    assert_eq!(push.notify_agent(request, thread("c1")).await, sent_to(1));
    // Whole payloads: no `actions` in any.
    let first = json!({ "title": "Build finished evil", "body": "All 412 tests pass.\nReady for review.", "tag": "session-c1", "sessionId": "c1" });
    assert_eq!(*sent.borrow(), [first]);
    // An external client's push names no chat: a generic tag, no deep link.
    push.notify_agent(titled(&"x".repeat(500)), None).await;
    let mut second = sent.borrow()[1].clone();
    second["title"] = units(&second["title"]).into();
    assert_eq!(second, json!({ "title": 120, "body": "", "tag": "orquester-agent", "sessionId": "" }));
}

/// rate limits: one push per chat per 5 minutes, one per external credential per minute, none for a person; every accepted call takes its
/// slot
#[rt::test]
async fn rate_limits_per_chat_and_per_credential_none_for_a_person() {
    let Rig { push, sent, clock, .. } = &rig().await;
    let advance = |ms: i64| clock.set(clock.get() + ms);
    let notify = async |title: &str, rate: Option<PushRate>| push.notify_agent(titled(title), rate).await;
    assert!(is_sent(notify("a", thread("c1")).await));
    assert_eq!(notify("b", thread("c1")).await, AgentPushOutcome::Limited { retry_after_ms: AGENT_PUSH_THREAD_INTERVAL_MS });
    assert!(is_sent(notify("other chat", thread("c2")).await), "chats are limited separately");
    advance(AGENT_PUSH_THREAD_INTERVAL_MS - 1);
    assert_eq!(notify("c", thread("c1")).await, AgentPushOutcome::Limited { retry_after_ms: 1 });
    advance(1);
    assert!(is_sent(notify("d", thread("c1")).await));

    let credential = push_rate_key(Some(&external("cred_1")));
    assert_eq!(credential, Some(PushRate { key: "credential:cred_1".into(), interval_ms: AGENT_PUSH_CREDENTIAL_INTERVAL_MS }));
    assert!(is_sent(notify("e", credential.clone()).await));
    assert!(!is_sent(notify("f", credential.clone()).await));
    advance(AGENT_PUSH_CREDENTIAL_INTERVAL_MS);
    assert!(is_sent(notify("g", credential).await));

    assert_eq!(push_rate_key(Some(&CallerPrincipal::User)), None);
    for title in ["h", "i", "j"] {
        assert!(is_sent(notify(title, None).await), "a person's own pushes are not limited");
    }
    let titles: Vec<_> = sent.borrow().iter().map(|payload| payload["title"].as_str().unwrap().to_owned()).collect();
    assert_eq!(titles, ["a", "other chat", "d", "e", "g", "h", "i", "j"]);
}

/// a rate-limited slot is taken even when nobody is subscribed, so the limit cannot be probed around
#[rt::test]
async fn a_slot_is_taken_even_when_nobody_is_subscribed() {
    let Rig { push, sent, .. } = &rig().await;
    push.unsubscribe(DEVICE).await.unwrap();
    assert_eq!(push.notify_agent(titled("a"), thread("c1")).await, sent_to(0));
    assert!(!is_sent(push.notify_agent(titled("b"), thread("c1")).await));
    assert!(sent.borrow().is_empty());
}

/// an approval card pushes "Approval needed: <title>" for its chat, with no action button, debounced per chat
#[rt::test]
async fn an_approval_card_pushes_for_its_chat_debounced() {
    let Rig { push, sent, clock, .. } = &rig().await;
    let session = session("c7", "Implement auth", "/w/acme/api");
    push.notify_approval_needed(&session, "Claude wants to create the workflow \"Nightly\"").await;
    let title = "Approval needed: Claude wants to create the workflow \"Nightly\"";
    assert_eq!(*sent.borrow(), [json!({ "title": title, "body": "Implement auth in api", "tag": "session-c7", "sessionId": "c7" })]);
    push.notify_approval_needed(&session, "Another card").await;
    assert_eq!(sent.borrow().len(), 1, "a second card within the debounce window does not push again");
    clock.set(clock.get() + 30_000);
    push.notify_approval_needed(&session, &"x".repeat(400)).await;
    assert_eq!(units(&sent.borrow()[1]["title"]), 120);
    assert!(sent.borrow().iter().all(|payload| payload.get("actions").is_none()));
}

/// POST /api/push/notify: validated body, the agent's push always deep-links to its own chat, 429 RATE_LIMITED past the limit
#[rt::test]
async fn the_notify_route_validates_deep_links_and_limits() {
    let Rig { push, sent, .. } = &rig().await;
    let app = Fastify::new(FastifyOptions::default());
    register_principal_hook(&app);
    register_push_notify_route(&app, push.clone());
    let api = InjectDaemonApi::new(InjectDaemonApiOptions::new(&app, Rc::new(Broadcaster::new()), "/w", "/w"));
    async fn notify(api: &dyn DaemonApi, body: Value) -> DaemonResponse {
        api.request(DaemonMethod::Post, "/api/push/notify", DaemonRequestOptions { body: Some(body), ..Default::default() }).await.unwrap()
    }
    let as_agent = with_principal(api.clone(), agent("c1"));

    for body in [
        json!({}),
        json!({ "title": "  " }),
        json!({ "title": "x".repeat(121) }),
        json!({ "title": "ok", "body": "y".repeat(301) }),
        json!({ "title": "ok", "body": 7 }),
        json!({ "title": "ok", "sessionId": 7 }),
    ] {
        let res = notify(&*as_agent, body.clone()).await;
        assert_eq!(res.status, 400, "{body}");
        assert_eq!(res.body["code"], "INVALID_ARGUMENT");
    }
    // A title with nothing visible once flattened is refused like an empty one.
    assert_eq!(notify(&*as_agent, json!({ "title": "\u{202e}\u{200b}\u{7}" })).await.status, 400);
    // A refused body takes no slot.
    let first = notify(&*as_agent, json!({ "title": "Done", "body": "PR is up", "sessionId": "someone-else" })).await;
    assert_eq!(first, DaemonResponse { status: 200, body: json!({ "sent": 1 }) });
    assert_eq!(sent.borrow()[0], json!({ "title": "Done", "body": "PR is up", "tag": "session-c1", "sessionId": "c1" }));
    let again = notify(&*as_agent, json!({ "title": "Again" })).await;
    assert_eq!((again.status, &again.body["code"], &again.body["retryAfterSeconds"]), (429, &json!("RATE_LIMITED"), &json!(300)));
    // The user (no principal token) is not limited and may name a chat to open.
    assert_eq!(notify(&*api, json!({ "title": "From me", "sessionId": "c9" })).await.status, 200);
    assert_eq!(*sent.borrow().last().unwrap(), json!({ "title": "From me", "body": "", "tag": "session-c9", "sessionId": "c9" }));
    // An external credential is limited per credential.
    let as_external = with_principal(api.clone(), external("cred_x"));
    assert_eq!(notify(&*as_external, json!({ "title": "1" })).await.status, 200);
    assert_eq!(notify(&*as_external, json!({ "title": "2" })).await.status, 429);
    app.close().await.unwrap();
}

/// every push past its debounce or limit reaches the observer with its kind and deep link, subscribers or not; a test push does not
#[rt::test]
async fn every_push_past_its_limit_reaches_the_observer() {
    let (rig, seen) = observed().await;
    let Rig { push, sent, .. } = &rig;
    let session_c7 = session("c7", "Implement auth", "/w/acme/api");
    push.notify_structural(&session_c7, StructuralPushType::Finished).await;
    push.notify_structural(&session_c7, StructuralPushType::Finished).await;
    push.notify_structural(&session_c7, StructuralPushType::PlanReady).await;
    push.notify_attention(&session_c7).await;
    push.notify_approval_needed(&session_c7, "Run the migration").await;
    push.notify_agent(PushNotifyRequest { title: "Deployed".into(), body: Some("v2 is live".into()), session_id: Some("c7".into()) }, thread("c7")).await;
    push.notify_agent(titled("Refused"), thread("c7")).await;
    push.notify_agent(titled("From a script"), None).await;
    push.notify_workflow_run(WorkflowPushPayload {
        title: "Workflow failed: Nightly".into(),
        body: "A block failed.".into(),
        tag: "workflow-w1".into(),
        workflow_id: "w1".into(),
        run_id: "r1".into(),
    })
    .await;
    push.send_test().await.unwrap();
    assert_eq!(
        *seen.borrow(),
        [
            json!({ "kind": "finished", "title": "Implement auth in api finished", "body": "", "tag": "session-c7", "sessionId": "c7" }),
            json!({ "kind": "plan-ready", "title": "Implement auth in api has a plan ready", "body": "", "tag": "session-c7", "sessionId": "c7" }),
            json!({ "kind": "attention", "title": "Implement auth in api needs your attention", "body": "", "tag": "session-c7", "sessionId": "c7" }),
            json!({ "kind": "approval", "title": "Approval needed: Run the migration", "body": "Implement auth in api", "tag": "session-c7", "sessionId": "c7" }),
            json!({ "kind": "agent", "title": "Deployed", "body": "v2 is live", "tag": "session-c7", "sessionId": "c7" }),
            json!({ "kind": "agent", "title": "From a script", "body": "", "tag": "orquester-agent" }),
            json!({ "kind": "workflow", "title": "Workflow failed: Nightly", "body": "A block failed.", "tag": "workflow-w1", "workflowId": "w1", "runId": "r1" }),
        ]
    );
    // The Web Push payloads are unchanged: no kind, and `sessionId` always present.
    {
        let sent = sent.borrow();
        let workflow = json!({ "title": "Workflow failed: Nightly", "body": "A block failed.", "tag": "workflow-w1", "workflowId": "w1", "runId": "r1", "sessionId": "" });
        assert_eq!(sent[sent.len() - 2], workflow);
        assert_eq!(sent[5], json!({ "title": "From a script", "body": "", "tag": "orquester-agent", "sessionId": "" }));
        assert!(sent.iter().all(|payload| payload.get("kind").is_none()));
    }

    // Nobody subscribed: the observer still hears it.
    push.unsubscribe(DEVICE).await.unwrap();
    push.notify_structural(&session("c8", "Docs", ""), StructuralPushType::NeedsInput).await;
    let last = json!({ "kind": "needs-input", "title": "Docs needs your input", "body": "", "tag": "session-c8", "sessionId": "c8" });
    assert_eq!(*seen.borrow().last().unwrap(), last);
}

/// an observer that throws is logged and never stops the push
#[rt::test]
async fn an_observer_that_throws_never_stops_the_push() {
    let Rig { push, sent, errors, .. } = &rig_with(Some(Rc::new(|_| Err(Error::new("bus down"))))).await;
    push.notify_structural(&SessionSummary { id: "c9".into(), ..chat_summary() }, StructuralPushType::Finished).await;
    assert_eq!(sent.borrow().len(), 1);
    assert_eq!(errors.0.borrow().len(), 1);
}

/// a workflow gate's push carries the gate for its deep link (kind workflow)
#[rt::test]
async fn a_workflow_gates_push_carries_the_gate() {
    let (rig, seen) = observed().await;
    let push = WorkflowPushPayload {
        title: "Needs you: Deploy".into(),
        body: "Ship?".into(),
        tag: "workflow-gate-r1-g1".into(),
        workflow_id: "w1".into(),
        run_id: "r1".into(),
    };
    rig.push.notify_workflow_gate(WorkflowGatePushPayload { push, gate_id: "g1".into() }).await;
    let mut event = json!({ "title": "Needs you: Deploy", "body": "Ship?", "tag": "workflow-gate-r1-g1", "workflowId": "w1", "runId": "r1", "gateId": "g1" });
    let mut payload = event.clone();
    event["kind"] = "workflow".into();
    payload["sessionId"] = "".into();
    assert_eq!(*seen.borrow(), [event]);
    assert_eq!(*rig.sent.borrow().last().unwrap(), payload);
}

/// sign-in alerts push at most once per 15 minutes and open no chat
#[rt::test]
async fn sign_in_alerts_push_at_most_once_per_15_minutes() {
    let Rig { push, sent, clock, .. } = &rig().await;
    let text = "Someone entered your Orquester password from 203.0.113.1 but not a valid code.";
    push.notify_sign_in_alert(text).await;
    push.notify_sign_in_alert("Sign-in with a code is locked.").await;
    assert_eq!(*sent.borrow(), [json!({ "title": "Orquester sign-in alert", "body": text, "tag": "orquester-sign-in", "sessionId": "" })]);
    clock.set(clock.get() + SIGN_IN_ALERT_INTERVAL_MS);
    push.notify_sign_in_alert("Sign-in with a code is locked.").await;
    assert_eq!(sent.borrow().len(), 2);
}

fn saved(subscriptions: Value) -> String {
    let vapid = json!({ "publicKey": "public", "privateKey": "private", "subject": "mailto:a@example.com" });
    json!({ "version": 1, "vapid": vapid, "subscriptions": subscriptions }).to_string()
}
fn device(name: &str) -> Value {
    json!({ "endpoint": format!("https://push.example.com/{name}"), "keys": { "p256dh": "p", "auth": "a" }, "createdAt": "2026-10-15T12:00:00.000Z" })
}
fn service(file: &str, logger: Rc<dyn Logger>) -> Rc<PushService> {
    PushService::new(file, Some(logger), PushServiceOptions::default())
}

/// a subscription in push.json that does not read is dropped alone; a corrupt push.json is moved aside, never written over
#[rt::test]
async fn a_bad_subscription_is_dropped_alone_and_a_corrupt_file_is_moved_aside() {
    let dir = temp_dir("orq-push-");
    let errors = Rc::new(Errors::default());
    let mut bad = device("bad");
    bad["keys"]["p256dh"] = 7.into();
    let file = dir.write("push.json", saved(json!([bad, device("good")])));
    let info = service(&file, errors.clone()).info().await.unwrap();
    assert_eq!((info.vapid_public_key.as_str(), info.subscription_count), ("public", 1));
    assert_eq!(errors.0.borrow().len(), 0);

    let corrupt = r#"{"version":1,"vapid":{"privateKey":"private""#;
    dir.write("push.json", corrupt);
    let info = service(&file, errors.clone()).info().await.unwrap();
    let written = json::parse(&rt::fs::read_file_to_string(&file).await.unwrap()).unwrap();
    assert_eq!(written["vapid"]["publicKey"], info.vapid_public_key.as_str());
    let mut aside = rt::fs::readdir(dir.path()).await.unwrap();
    aside.retain(|name| name.starts_with("push.json.corrupt-"));
    assert_eq!(aside.len(), 1);
    assert_eq!(rt::fs::read_file_to_string(&dir.join(&aside[0])).await.unwrap(), corrupt);
    assert_eq!(errors.0.borrow().len(), 1);
    assert!(!errors.0.borrow()[0].contains("private"), "the log does not quote the file");
}

/// a push.json that cannot be read fails the call and is read again at the next one
#[rt::test]
async fn an_unreadable_file_fails_the_call_and_is_read_again() {
    let dir = temp_dir("orq-push-");
    let file = dir.join("push.json");
    rt::fs::mkdir(&file, Default::default()).await.unwrap();
    let push = service(&file, rt::console::silent());
    assert_eq!(push.info().await.unwrap_err().code(), Some("EISDIR"));
    rt::fs::rmdir(&file).await.unwrap();
    dir.write("push.json", saved(json!([device("one")])));
    let info = push.info().await.unwrap();
    assert_eq!((info.vapid_public_key.as_str(), info.subscription_count), ("public", 1));
}

/// devices that subscribe at the same moment are all saved
#[rt::test]
async fn devices_that_subscribe_at_the_same_moment_are_all_saved() {
    let dir = temp_dir("orq-push-");
    let file = dir.join("push.json");
    let push = service(&file, rt::console::silent());
    let subscribing = (0..8).map(|i| {
        let push = push.clone();
        async move { push.subscribe(json::from_value(device(&format!("device-{i}"))).unwrap()).await }
    });
    for subscribed in rt::promise::all_settled(subscribing).await {
        subscribed.unwrap();
    }
    assert_eq!(service(&file, rt::console::silent()).info().await.unwrap().subscription_count, 8);
}

/// a push is not sent to a host that resolves to a non-public address, whatever its name; the other devices get it
#[rt::test]
async fn a_push_is_not_sent_to_a_host_that_resolves_to_a_non_public_address() {
    let Rig { push, sent, addresses, errors, .. } = &rig().await;
    for (host, address) in [("rebind.example.com", "127.0.0.1"), ("ula.example.com", "fd00::1")] {
        addresses.borrow_mut().insert(host.into(), address);
        let keys = PushSubscriptionKeys { p256dh: "p".into(), auth: "a".into() };
        push.subscribe(PushSubscribeRequest { endpoint: format!("https://{host}/x"), keys, user_agent: None }).await.unwrap();
    }
    assert_eq!(push.notify_agent(titled("a"), None).await, sent_to(1));
    assert_eq!(sent.borrow().len(), 1);
    let logged = errors.0.borrow().join("\n");
    assert!(logged.contains("rebind.example.com resolves to a non-public address"), "{logged}");
    assert!(logged.contains("ula.example.com resolves to a non-public address"), "{logged}");
    assert_eq!(push.info().await.unwrap().subscription_count, 3);
}

/// a push service that never answers is given up on; the other devices get the push
#[rt::test(paused)]
async fn a_push_service_that_never_answers_is_given_up_on() {
    let Rig { push, errors, .. } = &rig().await;
    let keys = PushSubscriptionKeys { p256dh: "p".into(), auth: "a".into() };
    push.subscribe(PushSubscribeRequest { endpoint: "https://silent.example.com/x".into(), keys, user_agent: None }).await.unwrap();
    // The rig ends the mocking.
    let _ = mock_send_notification(|subscription, _, _| async move {
        if subscription.endpoint.contains("silent") {
            std::future::pending::<()>().await;
        }
        Ok(SendResult { status_code: 201, body: String::new(), headers: Default::default() })
    });
    assert_eq!(push.notify_agent(titled("a"), None).await, sent_to(1));
    let logged = errors.0.borrow().join("\n");
    assert!(logged.contains("silent.example.com did not answer in time"), "{logged}");
}

/// a push endpoint is a public https URL, whatever the spelling of a local name
#[test]
fn a_push_endpoint_is_a_public_https_url() {
    assert!(is_valid_push_endpoint("https://fcm.googleapis.com/fcm/send/x"));
    let local =
        ["localhost:8443", "localhost.:8443", "foo.localhost", "Foo.Localhost.", "printer.local.", "metadata.google.internal.", "127.0.0.1", "[::1]"];
    for host in local {
        assert!(!is_valid_push_endpoint(&format!("https://{host}/x")), "{host}");
    }
    assert!(!is_valid_push_endpoint("http://push.example.com/x"));
}
