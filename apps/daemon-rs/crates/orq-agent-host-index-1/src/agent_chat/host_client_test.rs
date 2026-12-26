//! Port of apps/daemon/src/agent-chat/host-client.test.ts
use crate::agent_host::server::extra_routes::agent_host_extra_routes;
use async_trait::async_trait;
use orq_agent_chat_2::agent_chat::host_client::{
    AgentHostClient, AgentHostClientOptions, HostBody, HostClient, HostJsonInit, HostJsonResponse, HostOpenInit, HostStream, HostUnavailableError,
    RoutingHostClient,
};
use orq_agent_chat_2::agent_chat::host_directory::{HostDirectory, HostEndpoint, HostRole};
use orq_agent_host_support_1::agent_host::host_protocol::agent_host_routes;
use orq_root_5::upload_stream::{UploadTooLargeError, is_upload_too_large};
use rt::http::create_server;
use rt::stream::Readable;
use rt::testing::temp_dir;
use rt::{Error, Result, json};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

// The host client reports every failed request as HOST_UNAVAILABLE. The one failure that is the CALLER's rather than the host's (a chat
// upload's body passing the daemon's cap, §6.3) must still be tellable from a host that is gone, so it rides the wrapper as its `cause`, and
// `is_upload_too_large` reads it there.

/// a body that fails before the host answers rejects as HOST_UNAVAILABLE, carrying the body's own error as its cause
#[rt::test]
async fn a_body_that_fails_before_the_host_answers_rejects_as_host_unavailable_carrying_its_cause() {
    let dir = temp_dir("orq-host-client-");
    let socket_path = dir.join("host.sock");
    // Like the agent host's attachment route, this host answers only once the whole body is in, so the body fails while `open()` still waits
    // for headers.
    let host = create_server(|req, res| {
        req.resume();
        let res = res.clone();
        req.on_end(move || res.end_with("{}"));
    });
    host.listen(socket_path.as_str()).await.unwrap();

    let client = AgentHostClient::new(AgentHostClientOptions { socket_path, token: Rc::new(|| Some("token".into())) });
    let body = Readable::manual();
    let init = HostOpenInit { body: Some(body.clone().into()), timeout_ms: Some(0), ..HostOpenInit::default() };
    let opened = rt::spawn(async move { client.open("POST", "/threads/t1/attachments", init).await });
    body.push("the first bytes");
    let too_large = Error::from(UploadTooLargeError::new());
    body.destroy_with(too_large.clone());

    let error = opened.await.err().expect("open() resolved for a body that failed");
    assert!(error.is::<HostUnavailableError>(), "expected HostUnavailableError, got {error}");
    assert_eq!(error.code(), Some("HOST_UNAVAILABLE"));
    assert!(error.cause().is_some_and(|cause| cause.same(&too_large)), "the body's own error, kept whole");
    assert!(is_upload_too_large(&error));

    host.close_all_connections();
    host.close().await.unwrap();
}

/// upload cap classification does not mistake timeouts, cancellation or message text for a size refusal
#[rt::test]
async fn upload_cap_classification_does_not_mistake_timeouts_cancellation_or_message_text_for_a_size_refusal() {
    assert!(!is_upload_too_large(&HostUnavailableError::new("agent host request timed out").into()));
    assert!(!is_upload_too_large(&Error::new("aborted")));
    let refusal = Error::from(UploadTooLargeError::new());
    assert!(!is_upload_too_large(&Error::new(refusal.message())), "its message alone is not the refusal");
}

// Host updates (spec 2026-11-01 P2.4 R24): the routing client over several hosts.

/// `{ method, path, body }`; a stream's body is `<stream>`.
type Sent = (String, String, Value);

fn sent(method: &str, path: impl Into<String>, body: Value) -> Sent {
    (method.into(), path.into(), body)
}

#[derive(Clone, Default)]
struct FakeAnswer {
    status: i64,
    body: Option<Value>,
    /// Sent as-is instead of `body` as JSON (an NDJSON stream).
    raw: Option<String>,
}
fn answer(status: i64, body: Value) -> FakeAnswer {
    FakeAnswer { status, body: Some(body), raw: None }
}

type Answering = Rc<dyn Fn(&str) -> FakeAnswer>;

/// One host's socket, faked at the [`HostClient`] seam: it records what it is sent.
struct FakeHost {
    sent: RefCell<Vec<Sent>>,
    aborted: Rc<Cell<usize>>,
    /// By path.
    answer: RefCell<Answering>,
}
impl FakeHost {
    fn new(answer: impl Fn(&str) -> FakeAnswer + 'static) -> Rc<Self> {
        Rc::new(Self { sent: RefCell::default(), aborted: Rc::default(), answer: RefCell::new(Rc::new(answer)) })
    }
    fn answering(answer: FakeAnswer) -> Rc<Self> {
        Self::new(move |_| answer.clone())
    }
    fn record(&self, method: &str, path: &str, body: Value) -> FakeAnswer {
        self.sent.borrow_mut().push(sent(method, path, body));
        let answer = self.answer.borrow().clone();
        answer(path)
    }
    fn count(&self) -> usize {
        self.sent.borrow().len()
    }
    fn paths(&self) -> Vec<String> {
        self.sent.borrow().iter().map(|(_, path, _)| path.clone()).collect()
    }
}
#[async_trait(?Send)]
impl HostClient for FakeHost {
    async fn json(&self, method: &str, path: &str, body: Option<Value>, _init: HostJsonInit) -> Result<HostJsonResponse> {
        let FakeAnswer { status, body, raw } = self.record(method, path, body.unwrap_or_default());
        let raw = raw.unwrap_or_else(|| body.as_ref().map(json::stringify).unwrap_or_default());
        Ok(HostJsonResponse { status, value: body, raw })
    }
    async fn open(&self, method: &str, path: &str, init: HostOpenInit) -> Result<HostStream> {
        let body = match init.body {
            Some(HostBody::Stream(_)) => "<stream>".into(),
            Some(HostBody::Text(text)) => text.into(),
            Some(HostBody::Bytes(bytes)) => rt::stream::text(&bytes).into(),
            None => Value::Null,
        };
        let FakeAnswer { status, body, raw } = self.record(method, path, body);
        let raw = raw.unwrap_or_else(|| json::stringify(&body));
        let aborted = self.aborted.clone();
        Ok(HostStream { status, body: Readable::from_chunks([raw]), abort: Rc::new(move || aborted.set(aborted.get() + 1)) })
    }
}

fn endpoint(generation: i64, role: HostRole, client: &Rc<FakeHost>) -> HostEndpoint {
    HostEndpoint { generation, role, client: client.clone() }
}

type Owners = RefCell<HashMap<String, i64>>;

/// A directory over fixed hosts: `owners` maps a thread to the generation that owns it (else the primary). `on_stale` is what the
/// supervisor's re-read finds: an adoption, say.
struct FakeDirectory {
    list: RefCell<Vec<HostEndpoint>>,
    owners: Owners,
    stale: RefCell<Vec<(String, i64)>>,
    on_stale: Box<dyn Fn(&Owners, &str, i64)>,
}
fn fake_directory(hosts: Vec<HostEndpoint>, owners: &[(&str, i64)], on_stale: impl Fn(&Owners, &str, i64) + 'static) -> Rc<FakeDirectory> {
    Rc::new(FakeDirectory {
        list: RefCell::new(hosts),
        owners: RefCell::new(owners.iter().map(|(id, generation)| ((*id).to_owned(), *generation)).collect()),
        stale: RefCell::default(),
        on_stale: Box::new(on_stale),
    })
}
/// The refresh finds the release and completes the adoption: the primary owns the thread now.
fn adopted(owners: &Owners, thread_id: &str, _generation: i64) {
    owners.borrow_mut().remove(thread_id);
}
fn unmoved(_owners: &Owners, _thread_id: &str, _generation: i64) {}
#[async_trait(?Send)]
impl HostDirectory for FakeDirectory {
    fn primary(&self) -> Option<HostEndpoint> {
        self.list.borrow().iter().find(|host| host.role == HostRole::Primary).cloned()
    }
    fn hosts(&self) -> Vec<HostEndpoint> {
        self.list.borrow().clone()
    }
    async fn host_for_thread(&self, thread_id: &str) -> Result<Option<HostEndpoint>> {
        let owner = self.owners.borrow().get(thread_id).copied();
        let owning = self.list.borrow().iter().find(|host| Some(host.generation) == owner).cloned();
        Ok(owning.or_else(|| self.primary()))
    }
    async fn ownership_stale(&self, thread_id: &str, generation: i64) -> Result<()> {
        self.stale.borrow_mut().push((thread_id.to_owned(), generation));
        (self.on_stale)(&self.owners, thread_id, generation);
        Ok(())
    }
}
impl FakeDirectory {
    fn stale(&self) -> Vec<(String, i64)> {
        self.stale.borrow().clone()
    }
}

fn not_owned() -> FakeAnswer {
    answer(409, json!({ "error": { "code": "THREAD_NOT_OWNED", "message": "Thread 't1' belongs to another agent host." } }))
}
fn retiring_refusal() -> FakeAnswer {
    answer(409, json!({ "error": { "code": "HOST_RETIRING", "message": "This agent host is retiring." } }))
}

async fn text_of(stream: &HostStream) -> String {
    stream.body.collect_text().await.unwrap()
}

/// The requests of these tests, over a [`RoutingHostClient`].
struct Routed(RoutingHostClient);
fn routed(directory: &Rc<FakeDirectory>) -> Routed {
    Routed(RoutingHostClient::new(directory.clone()))
}
impl Routed {
    async fn get(&self, path: &str) -> Result<HostJsonResponse> {
        self.0.json("GET", path, None, HostJsonInit::default()).await
    }
    async fn post(&self, path: &str, body: Value) -> Result<HostJsonResponse> {
        self.0.json("POST", path, Some(body), HostJsonInit::default()).await
    }
    async fn stream(&self, path: &str) -> Result<HostStream> {
        self.0.open("GET", path, HostOpenInit::default()).await
    }
}

/// `assert.rejects(…, HostUnavailableError)`.
#[track_caller]
fn unavailable<T>(answer: Result<T>) {
    let error = answer.err().expect("a misrouted request resolved");
    assert!(error.is::<HostUnavailableError>(), "expected HostUnavailableError, got {error}");
}

/// a thread's requests reach the host that owns it (its id decoded), and every other request the primary
#[rt::test]
async fn a_threads_requests_reach_the_host_that_owns_it_and_every_other_request_the_primary() {
    let id = "a/b c?";
    let retiring = FakeHost::answering(answer(200, json!({ "from": 1 })));
    let primary = FakeHost::answering(answer(200, json!({ "from": 2 })));
    let hosts = vec![endpoint(2, HostRole::Primary, &primary), endpoint(1, HostRole::Retiring, &retiring)];
    let client = routed(&fake_directory(hosts, &[(id, 1)], unmoved));

    let read_after = format!("{}?after=3", agent_host_routes::read(id));
    let search = format!("{}?q=x", agent_host_routes::SEARCH);
    assert_eq!(client.get(&agent_host_extra_routes::summary(id)).await.unwrap().value, Some(json!({ "from": 1 })));
    client.post(&agent_host_routes::turn(id), json!({ "commandId": "c1" })).await.unwrap();
    client.get(&read_after).await.unwrap();
    assert_eq!(text_of(&client.stream(&agent_host_routes::events(id)).await.unwrap()).await, r#"{"from":1}"#);
    client.get(&agent_host_routes::read("someone-else")).await.unwrap();
    client.post(agent_host_routes::CREATE_THREAD, json!({ "title": "new" })).await.unwrap();
    client.get(agent_host_routes::PROVIDERS).await.unwrap();
    client.get(&search).await.unwrap();

    assert_eq!(
        retiring.paths(),
        [agent_host_extra_routes::summary(id), agent_host_routes::turn(id), read_after, agent_host_routes::events(id)]
    );
    assert_eq!(
        primary.paths(),
        [&agent_host_routes::read("someone-else"), agent_host_routes::CREATE_THREAD, agent_host_routes::PROVIDERS, &search]
    );
}

/// THREAD_NOT_OWNED refreshes ownership, then sends the same request once more to the thread's new owner
#[rt::test]
async fn thread_not_owned_refreshes_ownership_then_sends_the_same_request_once_more_to_the_new_owner() {
    let retiring = FakeHost::answering(not_owned());
    let primary = FakeHost::answering(answer(200, json!({ "accepted": true })));
    let hosts = vec![endpoint(2, HostRole::Primary, &primary), endpoint(1, HostRole::Retiring, &retiring)];
    let directory = fake_directory(hosts, &[("t1", 1)], adopted);

    let turn = json!({ "commandId": "c1", "text": "go on" });
    let response = routed(&directory).post(&agent_host_routes::turn("t1"), turn.clone()).await.unwrap();

    assert_eq!(response.status, 200);
    assert_eq!(response.value, Some(json!({ "accepted": true })));
    assert_eq!(directory.stale(), [("t1".to_owned(), 1)]);
    assert_eq!(retiring.count(), 1);
    assert_eq!(*primary.sent.borrow(), [sent("POST", agent_host_routes::turn("t1"), turn)]);
}

/// a second misroute answers HOST_UNAVAILABLE: one retry, never a loop, and never the host's own code
#[rt::test]
async fn a_second_misroute_answers_host_unavailable_one_retry_never_a_loop() {
    let retiring = FakeHost::answering(not_owned());
    let primary = FakeHost::answering(not_owned());
    let hosts = vec![endpoint(2, HostRole::Primary, &primary), endpoint(1, HostRole::Retiring, &retiring)];
    // Each refresh names the other host: a loop would bounce forever.
    let directory = fake_directory(hosts, &[("t1", 1)], |owners, id, generation| {
        owners.borrow_mut().insert(id.to_owned(), if generation == 1 { 2 } else { 1 });
    });

    unavailable(routed(&directory).post(&agent_host_routes::turn("t1"), json!({ "commandId": "c1" })).await);
    assert_eq!(retiring.count() + primary.count(), 2, "the first send and one retry");
    assert_eq!(directory.stale(), [("t1".to_owned(), 1), ("t1".to_owned(), 2)], "the last misroute still marks ownership stale");

    // A global route has no thread to re-resolve: no retry at all.
    let only = FakeHost::answering(not_owned());
    let global = routed(&fake_directory(vec![endpoint(3, HostRole::Primary, &only)], &[], unmoved));
    unavailable(global.post(agent_host_routes::RECYCLE_IDLE_OPEN_CODE, json!({})).await);
    assert_eq!(only.count(), 1);
}

/// THREAD_NOT_OWNED about another thread than the path's answers HOST_UNAVAILABLE, and moves nothing
#[rt::test]
async fn thread_not_owned_about_another_thread_than_the_paths_answers_host_unavailable_and_moves_nothing() {
    // Forking t1 touches t-src, which another host owns: t1's own owner is not in question.
    let primary = FakeHost::answering(answer(
        409,
        json!({
            "error": { "code": "THREAD_NOT_OWNED", "message": "Thread 't-src' belongs to another agent host.", "detail": { "threadId": "t-src" } }
        }),
    ));
    let directory = fake_directory(vec![endpoint(2, HostRole::Primary, &primary)], &[], unmoved);
    let client = routed(&directory);

    unavailable(client.post(&agent_host_routes::turn("t1"), json!({ "commandId": "c1" })).await);
    unavailable(client.stream(&agent_host_routes::events("t1")).await);
    assert_eq!(primary.count(), 2, "not retried");
    assert_eq!(directory.stale(), [], "t1's ownership is not marked stale, so nothing is released or adopted");
}

/// HOST_RETIRING sends a create or a fork once more, to the primary
#[rt::test]
async fn host_retiring_sends_a_create_or_a_fork_once_more_to_the_primary() {
    let old = FakeHost::answering(retiring_refusal());
    let fresh = FakeHost::new(|path| answer(200, json!({ "createdBy": 2, "path": path })));
    let directory = fake_directory(vec![endpoint(1, HostRole::Primary, &old)], &[("parent", 1)], unmoved);
    // The switch completes while the create is in flight: the old primary retired, a new one leads.
    let (switched, leading, retired) = (directory.clone(), fresh.clone(), Rc::downgrade(&old));
    old.answer.replace(Rc::new(move |_| {
        let retired = retired.upgrade().unwrap();
        switched.list.replace(vec![endpoint(2, HostRole::Primary, &leading), endpoint(1, HostRole::Retiring, &retired)]);
        retiring_refusal()
    }));
    let client = routed(&directory);

    let created = client.post(agent_host_routes::CREATE_THREAD, json!({ "title": "t" })).await.unwrap();
    assert_eq!(created.value, Some(json!({ "createdBy": 2, "path": agent_host_routes::CREATE_THREAD })));
    // A fork of a thread the retiring host still owns: it refuses the new thread, the primary forks.
    let fork = agent_host_routes::fork_thread("parent");
    assert_eq!(client.post(&fork, json!({ "commandId": "f1" })).await.unwrap().status, 200);
    assert_eq!(old.paths(), [agent_host_routes::CREATE_THREAD, &fork]);
    assert_eq!(fresh.paths(), [agent_host_routes::CREATE_THREAD, &fork]);

    // The primary itself retiring has no one else to ask.
    let alone = FakeHost::answering(retiring_refusal());
    let single = routed(&fake_directory(vec![endpoint(4, HostRole::Primary, &alone)], &[], unmoved));
    unavailable(single.post(agent_host_routes::CREATE_THREAD, json!({})).await);
    assert_eq!(alone.count(), 1);
}

/// open() re-routes a misrouted stream before the caller reads it, and hands any other 409 over intact
#[rt::test]
async fn open_re_routes_a_misrouted_stream_before_the_caller_reads_it_and_hands_any_other_409_over_intact() {
    let retiring = FakeHost::answering(not_owned());
    let snapshot = "{\"kind\":\"snapshot\",\"thread\":{\"seq\":4}}\n";
    let primary = FakeHost::answering(FakeAnswer { status: 200, body: None, raw: Some(snapshot.into()) });
    let hosts = vec![endpoint(2, HostRole::Primary, &primary), endpoint(1, HostRole::Retiring, &retiring)];
    let client = routed(&fake_directory(hosts, &[("t1", 1)], adopted));

    let events = agent_host_routes::events("t1");
    let headers = [("accept".to_owned(), "application/x-ndjson".to_owned())].into_iter().collect();
    let stream = client.0.open("GET", &events, HostOpenInit { headers, ..HostOpenInit::default() }).await.unwrap();
    assert_eq!(stream.status, 200);
    assert_eq!(text_of(&stream).await, snapshot);
    assert_eq!(retiring.aborted.get(), 1, "the misrouted upstream is torn down");

    let conflict = json!({ "error": { "code": "COMMAND_REJECTED", "message": "not now" } });
    let refusal = answer(409, conflict.clone());
    primary.answer.replace(Rc::new(move |_| refusal.clone()));
    let refused = client.stream(&events).await.unwrap();
    assert_eq!(refused.status, 409);
    assert_eq!(json::parse(&text_of(&refused).await).unwrap(), conflict);
    assert_eq!(primary.count(), 2, "a conflict of the caller's is not retried");
}

/// a streamed upload is never resent: a misroute answers HOST_UNAVAILABLE and marks the thread's ownership stale
#[rt::test]
async fn a_streamed_upload_is_never_resent_a_misroute_answers_host_unavailable_and_marks_ownership_stale() {
    let retiring = FakeHost::answering(not_owned());
    let primary = FakeHost::answering(answer(200, json!({ "id": "att-1" })));
    let hosts = vec![endpoint(2, HostRole::Primary, &primary), endpoint(1, HostRole::Retiring, &retiring)];
    let directory = fake_directory(hosts, &[("t1", 1)], adopted);
    let client = routed(&directory);

    let upload = |timeout_ms| HostOpenInit { body: Some(Readable::from_chunks(["bytes"]).into()), timeout_ms, ..HostOpenInit::default() };
    let path = agent_host_extra_routes::put_attachment("t1");
    unavailable(client.0.open("POST", &path, upload(Some(0))).await);
    assert_eq!(primary.count(), 0, "the body was half-sent once; it is not replayed");
    assert_eq!(retiring.aborted.get(), 1);
    assert_eq!(directory.stale(), [("t1".to_owned(), 1)], "so the client's retry reaches the new owner");
    assert_eq!(client.0.open("POST", &path, upload(None)).await.unwrap().status, 200);
}

/// with no primary, every request it would serve answers HOST_UNAVAILABLE, and a retiring host still serves its own
#[rt::test]
async fn with_no_primary_every_request_it_would_serve_answers_host_unavailable_and_a_retiring_host_still_serves_its_own() {
    let retiring = FakeHost::answering(answer(200, json!({})));
    let client = routed(&fake_directory(vec![endpoint(1, HostRole::Retiring, &retiring)], &[("t1", 1)], unmoved));

    unavailable(client.get(agent_host_routes::PROVIDERS).await);
    unavailable(client.get(&agent_host_routes::read("t2")).await);
    unavailable(client.stream(&agent_host_routes::events("t2")).await);
    assert_eq!(client.get(&agent_host_routes::read("t1")).await.unwrap().status, 200);
    assert_eq!(retiring.paths(), [agent_host_routes::read("t1")]);
}
