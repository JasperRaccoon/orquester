//! Port of apps/daemon/src/agent-host/session-tools/manifest-client.test.ts
//!
//! The host's manifest read (unified MCP design 2026-10-15 §9.4, §14.1) over a real unix socket: the daemon's manifest; a daemon without
//! the route (its generic route-miss 404) → the legacy definitions; a thread it has no tab for → none; anything else → unavailable (the
//! fallback list).
use super::*;
use rt::http::{Server, ServerResponse, create_server};
use rt::testing::{TempDir, temp_dir};
use serde_json::json;

/// `(url, authorization, body)` of a request.
type Asked = (String, Option<String>, String);

struct Daemon {
    socket_path: String,
    server: Server,
    _dir: TempDir,
}
impl Daemon {
    async fn start(handle: impl Fn(Asked, &ServerResponse) + 'static) -> Self {
        let dir = temp_dir("umcp-manifest-");
        let socket_path = dir.join("daemon.sock");
        let handle = Rc::new(handle);
        let server = create_server(move |req, res| {
            let (handle, req, res) = (handle.clone(), req.clone(), res.clone());
            rt::spawn(async move {
                let mut body = Vec::new();
                let mut chunks = req.as_readable().iter();
                while let Some(chunk) = chunks.next().await {
                    body.extend_from_slice(&chunk.unwrap());
                }
                handle((req.url(), req.header("authorization"), buffer::into_utf8(body)), &res);
            })
            .detach();
        });
        server.listen(socket_path.as_str()).await.unwrap();
        Self { socket_path, server, _dir: dir }
    }
    fn client(&self, token: &str, timeout_ms: Option<i64>) -> FetchSessionToolsManifest {
        client_at(&self.socket_path, token, timeout_ms)
    }
    async fn stop(self) {
        let closed = self.server.close();
        self.server.close_all_connections();
        let _ = closed.await;
    }
}

fn client_at(socket_path: &str, token: &str, timeout_ms: Option<i64>) -> FetchSessionToolsManifest {
    let socket_path = socket_path.to_owned();
    create_daemon_manifest_client(DaemonForwarderOptions { socket_path: Rc::new(move || socket_path.clone()), token: token.to_owned() }, timeout_ms)
}

fn answer(res: &ServerResponse, status: i64, body: &Value) {
    res.write_head(status, HttpHeaders::from([("content-type", "application/json")])).unwrap();
    res.end_with(json::stringify(body));
}

/// the daemon's manifest, asked with the host's bearer for a launch
#[rt::test]
async fn the_daemons_manifest_is_asked_with_the_hosts_bearer_for_a_launch() {
    let seen: Rc<RefCell<Vec<Asked>>> = Rc::default();
    let seeing = seen.clone();
    let daemon = Daemon::start(move |asked, res| {
        seeing.borrow_mut().push(asked);
        answer(res, 200, &json!({ "tools": ["list_sessions"], "instructions": "## Orquester", "deny": ["remote"], "toolsets": ["core"] }));
    })
    .await;
    let expected = SessionToolsManifest {
        tools: vec!["list_sessions".into()],
        instructions: "## Orquester".into(),
        deny: vec!["remote".into()],
        toolsets: Some(vec!["core".into()]),
        ..Default::default()
    };
    assert_eq!(daemon.client("host-token", None)("thread-1").await, expected.into());
    assert_eq!(
        *seen.borrow(),
        [(
            daemon_routes_for_host::SESSION_TOOLS_MANIFEST.to_owned(),
            Some("Bearer host-token".to_owned()),
            r#"{"threadId":"thread-1","purpose":"launch"}"#.to_owned()
        )]
    );
    daemon.stop().await;
}

/// 404: the route-miss of an older daemon is legacy; our own THREAD_NOT_FOUND is no thread
#[rt::test]
async fn a_404_is_legacy_unless_it_is_our_own_thread_not_found() {
    let body = Rc::new(RefCell::new(
        json!({ "message": "Route POST:/api/agent-host/session-tools/manifest not found", "error": "Not Found", "statusCode": 404 }),
    ));
    let answering = body.clone();
    let daemon = Daemon::start(move |_, res| answer(res, 404, &answering.borrow())).await;
    let fetch_manifest = daemon.client("t", None);
    assert_eq!(fetch_manifest("thread-1").await, ManifestAnswer::Legacy);
    body.replace(json!({ "code": "THREAD_NOT_FOUND", "message": "No chat thread with that id." }));
    assert_eq!(fetch_manifest("thread-1").await, ManifestAnswer::NoThread);
    daemon.stop().await;
}

/// a refusal, a malformed manifest, a dead socket or a silent daemon: unavailable
#[rt::test]
async fn a_refusal_a_malformed_manifest_a_dead_socket_or_a_silent_daemon_is_unavailable() {
    // `None`: silent.
    let reply = Rc::new(RefCell::new(Some((401, json!({ "code": "UNAUTHORIZED" })))));
    let answering = reply.clone();
    let daemon = Daemon::start(move |_, res| {
        if let Some((status, body)) = &*answering.borrow() {
            answer(res, *status, body);
        }
    })
    .await;
    let fetch_manifest = daemon.client("t", Some(200));
    assert_eq!(fetch_manifest("x").await, ManifestAnswer::Unavailable);
    reply.replace(Some((200, json!({ "tools": "nope" }))));
    assert_eq!(fetch_manifest("x").await, ManifestAnswer::Unavailable);
    let nowhere = temp_dir("umcp-manifest-");
    assert_eq!(client_at(&nowhere.join("no-such-orquester.sock"), "t", None)("x").await, ManifestAnswer::Unavailable);
    reply.replace(None);
    assert_eq!(fetch_manifest("x").await, ManifestAnswer::Unavailable, "bounded: a session start never hangs on it");
    daemon.stop().await;
}

/// an answer from a socket the host no longer names (the daemon moved during the read) is marked not current
#[rt::test]
async fn an_answer_from_a_socket_the_host_no_longer_names_is_marked_not_current() {
    let current: Rc<RefCell<String>> = Rc::default();
    let moving = current.clone();
    let daemon = Daemon::start(move |_, res| {
        // The host moves to another daemon while this one answers.
        moving.replace("/elsewhere/daemon.sock".into());
        answer(res, 200, &json!({ "tools": [], "instructions": "", "deny": [], "seq": 3, "epoch": "old" }));
    })
    .await;
    current.replace(daemon.socket_path.clone());
    let named = current.clone();
    let fetch_manifest =
        create_daemon_manifest_client(DaemonForwarderOptions { socket_path: Rc::new(move || named.borrow().clone()), token: "t".into() }, None);
    let manifest = SessionToolsManifest { seq: Some(3), epoch: Some("old".into()), ..Default::default() };
    assert_eq!(fetch_manifest("x").await, ManifestAnswer::Manifest { manifest, current: false });
    daemon.stop().await;
}
