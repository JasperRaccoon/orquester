//! Port of apps/daemon/src/agent-host/boxes/daemon-client.test.ts
use super::*;
use orq_agent_host_support_1::agent_host::host_protocol::agent_host_auth_value;
use orq_boxes_1::boxes::contracts::{BoxAgentId, BoxSyncAgent};
use rt::http::{Server, ServerResponse, create_server};
use rt::path;
use rt::testing::{TempDir, temp_dir};
use serde_json::json;
use std::cell::RefCell;

#[derive(Clone)]
struct Seen {
    path: String,
    authorization: Option<String>,
    body: Value,
}

struct FakeDaemon {
    socket_path: String,
    seen: Rc<RefCell<Vec<Seen>>>,
    server: Server,
    _dir: TempDir,
}
impl FakeDaemon {
    async fn start(answer: impl Fn(&Seen, &ServerResponse) + 'static) -> Self {
        let dir = temp_dir("box-daemon-");
        let socket_path = path::join(&[dir.path(), "daemon.sock"]);
        let seen: Rc<RefCell<Vec<Seen>>> = Rc::default();
        let (log, answer) = (seen.clone(), Rc::new(answer));
        let server = create_server(move |request, response| {
            let (request, response, log, answer) = (request.clone(), response.clone(), log.clone(), answer.clone());
            rt::spawn(async move {
                let Ok(body) = request.collect_text().await else { return };
                let entry = Seen {
                    path: request.url(),
                    authorization: request.headers().get("authorization").map(str::to_owned),
                    body: json::parse(&body).unwrap(),
                };
                log.borrow_mut().push(entry.clone());
                answer(&entry, &response);
            })
            .detach();
        });
        server.listen(socket_path.as_str()).await.unwrap();
        Self { socket_path, seen, server, _dir: dir }
    }
    fn options(&self, token: &str) -> DaemonCallOptions {
        let socket_path = self.socket_path.clone();
        DaemonCallOptions { socket_path: Rc::new(move || socket_path.clone()), token: token.to_owned() }
    }
    async fn close(&self) {
        self.server.close().await.unwrap();
    }
}

fn answer_json(response: &ServerResponse, status: i64, body: Value) {
    response.write_head(status, [("content-type", "application/json")]).unwrap();
    response.end_with(body.to_string());
}

fn token_request(box_id: &str, agent: BoxAgentId, account_id: &str, min_valid_seconds: Option<i64>) -> BoxTokenRequest {
    BoxTokenRequest { box_id: box_id.into(), agent, account_id: account_id.into(), min_valid_seconds, rejected_access_token: None }
}

fn refusal(error: rt::Error) -> BoxDaemonCallError {
    error.downcast_ref::<BoxDaemonCallError>().expect("a BoxDaemonCallError").clone()
}

/// "a box token is asked on the broker's socket route with the host's bearer, and read field-wise"
#[rt::test]
async fn a_box_token_is_asked_on_the_brokers_route() {
    let fake = FakeDaemon::start(|_, response| {
        let extra = json!({ "chatgptAccountId": "ws-1", "junk": 3 });
        answer_json(response, 200, json!({ "accessToken": "access", "expiresAt": 1_800_000_000_000_i64, "extra": extra }));
    })
    .await;
    let tokens = create_daemon_box_token_source(fake.options("host-token"));
    let grant = tokens.get_token(&token_request("box-1", BoxAgentId::Codex, "acct-1", Some(2700)), None).await.unwrap();
    let extra = IndexMap::from([("chatgptAccountId".to_owned(), "ws-1".to_owned())]);
    assert_eq!(grant.access_token, "access");
    assert_eq!(grant.expires_at, Some(1_800_000_000_000));
    assert_eq!(grant.extra, Some(extra));
    let seen = fake.seen.borrow().clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].path, daemon_routes_for_host::BOX_TOKEN);
    assert_eq!(seen[0].authorization, Some(agent_host_auth_value("host-token")));
    assert_eq!(seen[0].body, json!({ "boxId": "box-1", "agent": "codex", "accountId": "acct-1", "minValidSeconds": 2700 }));
    fake.close().await;
}

/// "a refusal keeps the broker's code and message; a daemon without the route says it cannot"
#[rt::test]
async fn a_refusal_keeps_the_brokers_code_and_message() {
    let fake = FakeDaemon::start(|seen, response| {
        if seen.body["accountId"] == "gone" {
            answer_json(response, 404, json!({ "code": "ACCOUNT_NOT_FOUND", "message": "That account is gone." }));
            return;
        }
        response.set_status_code(404);
        response.end();
    })
    .await;
    let tokens = create_daemon_box_token_source(fake.options("t"));
    let gone = refusal(tokens.get_token(&token_request("b", BoxAgentId::Claude, "gone", None), None).await.unwrap_err());
    assert_eq!((gone.code.as_str(), gone.message.as_str()), ("ACCOUNT_NOT_FOUND", "That account is gone."));
    let other = refusal(tokens.get_token(&token_request("b", BoxAgentId::Claude, "other", None), None).await.unwrap_err());
    assert_eq!(other.code, "NOT_SUPPORTED");
    fake.close().await;
}

/// "the sync seams are one socket route, one op each; an unreachable daemon is a clear failure"
#[rt::test]
async fn the_sync_seams_are_one_route_one_op_each() {
    let fake = FakeDaemon::start(|_, response| {
        response.set_status_code(204);
        response.end();
    })
    .await;
    let transcript = |session_ref: Option<&str>| BoxTranscriptRequest {
        agent: BoxSyncAgent::Grok,
        config_root: "/home/a".into(),
        cwd: "/w/p".into(),
        session_ref: session_ref.map(str::to_owned),
    };
    let sync = create_daemon_box_sync_client(fake.options("t").into());
    let scope = BoxSyncScope { agent: BoxSyncAgent::Grok, config_roots: vec!["/home/a".into()], thread_id: Some("t1".into()) };
    sync.ensure_synced("box-1", &scope, None).await.unwrap();
    sync.push_for_resume("box-1", &transcript(Some("s1")), None).await.unwrap();
    sync.pull_after_turn("box-1", &transcript(None), None).await.unwrap();
    sync.turn_ended("box-1", "t1", None).await.unwrap();
    sync.turn_started("box-1", "t2", None).await.unwrap();
    let seen = fake.seen.borrow().clone();
    let ops: Vec<_> = seen.iter().map(|entry| (entry.path.as_str(), entry.body["op"].as_str().unwrap())).collect();
    let expected = ["ensureSynced", "pushForResume", "pullAfterTurn", "turnEnded", "turnStarted"];
    assert_eq!(ops, expected.map(|op| (daemon_routes_for_host::BOX_SYNC, op)));
    assert_eq!(seen[4].body, json!({ "op": "turnStarted", "boxId": "box-1", "threadId": "t2" }));
    fake.close().await;

    let nowhere = DaemonCallOptions { socket_path: Rc::new(|| "/nonexistent/daemon.sock".into()), token: "t".into() };
    let gone = create_daemon_box_sync_client(nowhere.into());
    assert_eq!(refusal(gone.turn_ended("box-1", "t1", None).await.unwrap_err()).code, "UNAVAILABLE");
}

/// "a turn's start mark is bounded: an older daemon's 400 and a daemon that never answers both fail the call"
#[rt::test]
async fn a_turns_start_mark_is_bounded() {
    let fake = FakeDaemon::start(|seen, response| {
        if seen.body["threadId"] == "old" {
            answer_json(response, 400, json!({ "code": "INVALID_ARGUMENT", "message": "Not a box sync request." }));
        }
        // Any other thread: never answered; the client's deadline ends the wait and drops the request.
    })
    .await;
    let sync = create_daemon_box_sync_client(fake.options("t").into());
    let old = refusal(sync.turn_started("box-1", "old", None).await.unwrap_err());
    assert_eq!((old.code.as_str(), old.status), ("INVALID_ARGUMENT", Some(400)));
    let hasty = create_daemon_box_sync_client(DaemonBoxSyncClientOptions { turn_start_timeout_ms: Some(50), ..fake.options("t").into() });
    assert_eq!(refusal(hasty.turn_started("box-1", "stuck", None).await.unwrap_err()).code, "TIMEOUT");
    fake.close().await;
}

/// Not in the TS suite: an answer over the limit, one that breaks off, and a caller that stops waiting.
#[rt::test]
async fn a_call_that_cannot_be_answered_says_why() {
    let fake = FakeDaemon::start(|seen, response| match seen.body["accountId"].as_str() {
        Some("large") => answer_json(response, 200, json!({ "accessToken": "x".repeat(MAX_RESPONSE_BYTES) })),
        Some("broken") => {
            response.write_head(200, [("content-length", "100")]).unwrap();
            let far = response.clone();
            response.write_cb("{", move |_| far.destroy());
        }
        Some("odd") => answer_json(response, 200, json!(["no grant"])),
        // Never answered.
        _ => {}
    })
    .await;
    let tokens = create_daemon_box_token_source(fake.options("t"));
    let failed = async |account: &str| {
        let error = tokens.get_token(&token_request("b", BoxAgentId::Grok, account, None), None).await.unwrap_err();
        let BoxDaemonCallError { code, message, status } = refusal(error);
        (code, message, status)
    };
    let what = "issue a grok login token";
    assert_eq!(failed("large").await, ("UNAVAILABLE".into(), format!("Orquester's answer to {what} was too large."), None));
    assert_eq!(failed("broken").await, ("UNAVAILABLE".into(), format!("Orquester's answer to {what} was cut off."), None));
    assert_eq!(failed("odd").await, ("UNAVAILABLE".into(), "Orquester's login token answer did not read.".into(), Some(200)));

    let abort = rt::abort::AbortController::new();
    let (tokens, waiting) = (tokens.clone(), abort.signal());
    let waited = rt::spawn(async move { tokens.get_token(&token_request("b", BoxAgentId::Grok, "stuck", None), Some(&waiting)).await });
    abort.abort();
    let stopped = refusal(waited.await.unwrap_err());
    assert_eq!((stopped.code.as_str(), stopped.message), ("ABORTED", format!("Stopped waiting for Orquester to {what}.")));
    fake.close().await;
}

/// "a call made with an already-aborted signal asks nothing and fails as aborted"
#[rt::test]
async fn a_call_made_with_an_already_aborted_signal_asks_nothing() {
    let fake = FakeDaemon::start(|_, response| {
        response.set_status_code(204);
        response.end();
    })
    .await;
    let abort = rt::abort::AbortController::new();
    abort.abort();
    let sync = create_daemon_box_sync_client(fake.options("t").into());
    assert_eq!(refusal(sync.turn_started("box-1", "t1", Some(&abort.signal())).await.unwrap_err()).code, "ABORTED");
    fake.close().await;
    assert!(fake.seen.borrow().is_empty());
}

/// Not in the TS suite: a grant is read field by field, and never holds what is not text.
#[rt::test]
async fn a_grant_is_read_field_by_field() {
    let read = |value: Value| parse_agent_token_grant(&value);
    assert_eq!(read(json!({ "accessToken": "" })), None);
    assert_eq!(read(json!(null)), None);
    let bare = AgentTokenGrant { access_token: "a".into(), expires_at: None, extra: None };
    assert_eq!(read(json!({ "accessToken": "a", "expiresAt": "soon", "extra": { "n": 1 } })), Some(bare));
}
