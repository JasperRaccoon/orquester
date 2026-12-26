use super::*;
use crate::boxes::broker::broker::AgentTokenErrorCode;
use crate::boxes::broker::testing::stored_box;
use async_trait::async_trait;
use fastify::{FastifyOptions, Inject};
use orq_api_5::api_pkg::{BoxChannelKind, BoxForwardSpec};
use orq_boxes_1::boxes::contracts::*;
use orq_config_3::config_pkg::StoredBox;
use rt::net::{ConnectOptions, ListenOptions, connect};
use rt::{Deferred, Error};
use rt::events::Subscription;
use std::cell::RefCell;

type Answer = Box<dyn Fn(&AgentTokenRequest) -> Result<AgentTokenGrant>>;

struct RecordingBroker {
    answer: Answer,
    seen: RefCell<Vec<(AgentTokenRequest, AbortSignal)>>,
}
#[async_trait(?Send)]
impl AgentTokenBroker for RecordingBroker {
    async fn get_token(&self, request: AgentTokenRequest, signal: AbortSignal) -> Result<AgentTokenGrant> {
        let answer = (self.answer)(&request);
        self.seen.borrow_mut().push((request, signal));
        answer
    }
    async fn get_lent_token(&self, _request: LentTokenRequest, _signal: AbortSignal) -> Result<AgentTokenGrant> {
        Err(Error::new("the entry points never ask for a lent token"))
    }
}

fn recording_broker(answer: impl Fn(&AgentTokenRequest) -> Result<AgentTokenGrant> + 'static) -> Rc<RecordingBroker> {
    Rc::new(RecordingBroker { answer: Box::new(answer), seen: RefCell::default() })
}
fn grant(access_token: &str) -> AgentTokenGrant {
    AgentTokenGrant { access_token: access_token.into(), ..Default::default() }
}

/// A hub that keeps the handlers registered on it.
#[derive(Default)]
struct FakeHub(RefCell<Vec<(String, BoxRawRequestHandler)>>);
#[async_trait(?Send)]
impl BoxHub for FakeHub {
    fn get(&self, _box_id: &str) -> Option<Rc<dyn BoxConnection>> {
        None
    }
    async fn wait_connected(&self, _box_id: &str, _options: BoxWaitConnectedOptions) -> Result<Rc<dyn BoxConnection>> {
        Err(Error::new("not connected"))
    }
    async fn issue_bootstrap_token(&self, _box_id: &str, _ttl_ms: i64) -> Result<String> {
        Err(Error::new("no tokens here"))
    }
    async fn revoke(&self, _box_id: &str) -> Result<()> {
        Ok(())
    }
    async fn set_forwards(&self, _box_id: &str, _forwards: Vec<BoxForwardSpec>, _options: BoxSetForwardsOptions) -> Result<Vec<BoxForwardOutcome>> {
        Ok(Vec::new())
    }
    fn handle_raw(&self, method: &str, handler: BoxRawRequestHandler) {
        self.0.borrow_mut().push((method.to_owned(), handler));
    }
    fn handle_channel(&self, _kind: BoxChannelKind, _handler: BoxChannelHandler) {}
    fn on_connection_change(&self, _listener: Rc<dyn Fn(&str, bool)>) -> Subscription {
        Subscription::new(|| {})
    }
}

/// The handler `register_token_broker` puts on a hub: the only one, for `token.get`.
fn token_handler(broker: &Rc<RecordingBroker>) -> BoxRawRequestHandler {
    let hub = FakeHub::default();
    register_token_broker(&hub, broker.clone());
    let mut handlers = hub.0.take();
    assert_eq!(handlers.iter().map(|(method, _)| method.as_str()).collect::<Vec<_>>(), ["token.get"]);
    handlers.remove(0).1
}

fn context(box_id: &str) -> BoxRequestContext {
    BoxRequestContext { box_id: box_id.into(), record: Rc::new(StoredBox { id: box_id.into(), ..stored_box() }) }
}

/// token.get: the box id is the authenticated link's, never a request field
#[rt::test]
async fn token_get_takes_the_box_id_from_the_link() {
    let broker = recording_broker(|_| Ok(grant("a")));
    let handler = token_handler(&broker);
    let params = json!({ "agent": "claude", "accountId": "acc", "boxId": "box-other", "rejectedAccessToken": "refused" });
    let answer = handler(context("box-linked"), params.clone(), AbortSignal::never()).await.unwrap();
    assert_eq!(answer, json!({ "accessToken": "a", "expiresAt": null }));
    {
        let seen = broker.seen.borrow();
        assert_eq!(seen[0].0.box_id, "box-linked");
        assert_eq!(seen[0].0.rejected_access_token.as_deref(), Some("refused"), "the refused token reaches the broker");
    }

    // The link's own signal still ends the wait.
    let link = AbortController::new();
    handler(context("box-linked"), params, link.signal()).await.unwrap();
    link.abort();
    assert!(broker.seen.borrow()[1].1.aborted());
}

/// token.get: a box asks for at most an hour of life; the agent host's socket route is not lowered
#[rt::test]
async fn a_box_asks_for_at_most_an_hour_of_life() {
    let broker = recording_broker(|_| Ok(grant("a")));
    let handler = token_handler(&broker);
    for min_valid_seconds in [24 * 60 * 60, 2 * 60 * 60, 30 * 60] {
        let params = json!({ "agent": "claude", "accountId": "acc", "minValidSeconds": min_valid_seconds });
        handler(context("box-1"), params, AbortSignal::never()).await.unwrap();
    }
    let asked: Vec<_> = broker.seen.borrow().iter().map(|(request, _)| request.min_valid_seconds).collect();
    let most = BOX_MAX_MIN_VALID_SECONDS as f64;
    assert_eq!(asked, [Some(most), Some(most), Some(30.0 * 60.0)]);
    // A malformed value still reaches the parser (and is refused there), never "fixed".
    let params = json!({ "agent": "claude", "accountId": "acc", "minValidSeconds": "lots" });
    let error = handler(context("box-1"), params, AbortSignal::never()).await.unwrap_err();
    assert_eq!(error.downcast_ref::<AgentTokenError>().unwrap().code, AgentTokenErrorCode::InvalidRequest);

    let app = Fastify::new(FastifyOptions::default());
    let route = recording_broker(|_| Ok(grant("a")));
    register_token_broker_routes(&app, route.clone());
    let payload = json!({ "boxId": "b", "agent": "claude", "accountId": "a", "minValidSeconds": 2 * 60 * 60 });
    app.inject(Inject::post(box_routes::INTERNAL_TOKEN).json(&payload)).await.unwrap();
    assert_eq!(route.seen.borrow()[0].0.min_valid_seconds, Some(2.0 * 60.0 * 60.0));
    app.close().await.unwrap();
}

/// the socket route answers grants, refusals as { code, message }, and no-store
#[rt::test]
async fn the_socket_route_answers_grants_and_refusals() {
    let app = Fastify::new(FastifyOptions::default());
    let broker = recording_broker(|request| match request.account_id.as_str() {
        "reauth" => Err(AgentTokenError::new(409, AgentTokenErrorCode::NeedsReauth, "Sign in again.").into()),
        "boom" => Err(Error::new("ENOENT /appdir/daemon/agent-accounts/claude/x/home/.credentials.json")),
        _ => {
            let extra = indexmap::IndexMap::from([("chatgptAccountId".to_owned(), "ws".to_owned())]);
            Ok(AgentTokenGrant { access_token: "tok".into(), expires_at: Some(5), extra: Some(extra) })
        }
    });
    register_token_broker_routes(&app, broker.clone());
    let ask = |agent: &str, account_id: &str| {
        app.inject(Inject::post(box_routes::INTERNAL_TOKEN).json(&json!({ "boxId": "b", "agent": agent, "accountId": account_id })))
    };

    let ok = ask("codex", "a").await.unwrap();
    assert_eq!(ok.status_code, 200);
    assert_eq!(ok.json().unwrap(), json!({ "accessToken": "tok", "expiresAt": 5, "extra": { "chatgptAccountId": "ws" } }));
    assert_eq!(ok.header("cache-control"), Some("no-store"));
    assert_eq!(broker.seen.borrow()[0].0.min_valid_seconds, Some(45.0 * 60.0), "the default reaches the broker");

    let invalid = ask("opencode", "a").await.unwrap();
    assert_eq!(invalid.status_code, 400);
    assert_eq!(invalid.json().unwrap()["code"], "TOKEN_INVALID_REQUEST");
    assert_eq!(broker.seen.borrow().len(), 1, "an invalid body never reaches the broker");

    let reauth = ask("claude", "reauth").await.unwrap();
    assert_eq!(reauth.status_code, 409);
    assert_eq!(reauth.json().unwrap(), json!({ "code": "TOKEN_NEEDS_REAUTH", "message": "Sign in again." }));

    let boom = ask("claude", "boom").await.unwrap();
    assert_eq!(boom.status_code, 500);
    assert!(!boom.body().contains("appdir") && !boom.body().contains("credentials"), "no file-system detail leaks");
    app.close().await.unwrap();
}

/// Tells when a request arrived, then when (and with what) its signal ended.
struct WaitingBroker {
    arrived: Deferred<()>,
    ended: Deferred<String>,
}
#[async_trait(?Send)]
impl AgentTokenBroker for WaitingBroker {
    async fn get_token(&self, _request: AgentTokenRequest, signal: AbortSignal) -> Result<AgentTokenGrant> {
        self.arrived.resolve(());
        let reason = signal.wait().await;
        self.ended.resolve(reason.name().to_string());
        Err(reason)
    }
    async fn get_lent_token(&self, _request: LentTokenRequest, _signal: AbortSignal) -> Result<AgentTokenGrant> {
        Err(Error::new("the entry points never ask for a lent token"))
    }
}

/// Not in TS: the caller of the socket route going away ends its wait
#[rt::test]
async fn a_caller_that_goes_away_ends_the_wait() {
    let app = Fastify::new(FastifyOptions::default());
    let broker = Rc::new(WaitingBroker { arrived: Deferred::new(), ended: Deferred::new() });
    register_token_broker_routes(&app, broker.clone());
    let dir = rt::testing::temp_dir("orq-token-route-");
    let path = dir.join("s");
    app.listen(ListenOptions { path: Some(path.clone()), ..Default::default() }).await.unwrap();
    let client = connect(ConnectOptions { path: Some(path), ..Default::default() });
    let body = r#"{"boxId":"b","agent":"claude","accountId":"a"}"#;
    let head = format!("Host: localhost\r\nContent-Type: application/json\r\nContent-Length: {}", body.len());
    client.write(format!("POST {} HTTP/1.1\r\n{head}\r\n\r\n{body}", box_routes::INTERNAL_TOKEN));
    broker.arrived.promise().await;
    assert!(!broker.ended.promise().is_settled(), "the body read to its end is not the caller leaving");
    client.destroy();
    assert_eq!(broker.ended.promise().await, "AbortError");
    app.close().await.unwrap();
}
