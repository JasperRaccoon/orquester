//! Port of apps/daemon/src/agent-host/adapters/opencode/fork-session-tools.test.ts
//!
//! Thread lineage × session tools (spec 2026-10-14 §1.2, §6), at the adapter: a fork's child thread runs under its OWN per-thread `orquester-<key>`
//! registration and its own grant, and its ruleset allows only its own server, never the parent's, whose ruleset OpenCode's fork may have copied.
//!
//! The REAL adapter and server pool against a real peer process (`testing/peer.rs`) forwarding to an in-process OpenCode fake, as `recycle_test.rs`
//! does. Nothing sleeps: every wait is on a recorded request or a completed response.
use crate::support::{FixedClock, Recorded, adapter_context, model, path_env, system_home, text};
use indexmap::IndexMap;
use orq_adapter_opencode_1::agent_host::adapters::opencode::session_tools::open_code_session_tools_server_name;
use orq_adapter_opencode_2::agent_host::adapters::opencode::testing::peer::{Peer, make_peer};
use orq_adapter_opencode_5::agent_host::adapters::opencode::create_open_code_adapter;
use orq_agent_host_2::agent_host::session_tools::testing::{RecordingSessionTools, RecordingSessionToolsOptions, recording_session_tools};
use orq_agent_host_boxes_1::agent_host::adapter::{AdapterContext, AgentAdapter, ForkConversationInput, ForkCut, StartSessionInput};
use orq_api_agent_chat_13::api_pkg::agent_chat::{ProviderSession, RuntimeMode};
use rt::abort::AbortController;
use rt::http::{IncomingMessage, Server, ServerResponse, create_server};
use rt::testing::{TempDir, temp_dir};
use rt::url::Url;
use rt::{Env, Error, Promise, json};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{Mutex, MutexGuard, PoisonError};

struct RecordedRequest {
    method: String,
    path: String,
    body: Value,
}

/// The session routes a start, a fork and a stop use; every session holds one exchange.
#[derive(Default)]
struct FakeOpenCode {
    requests: RefCell<Vec<RecordedRequest>>,
    sessions: RefCell<IndexMap<String, Value>>,
    next: Cell<i64>,
    streams: RefCell<Vec<ServerResponse>>,
}

fn answer(response: &ServerResponse, status: i64, body: &Value) {
    response.write_head(status, [("content-type", "application/json")]).unwrap();
    response.end_with(json::stringify(body));
}

impl FakeOpenCode {
    async fn handle(self: Rc<Self>, request: IncomingMessage, response: ServerResponse) {
        // A peer killed mid-request leaves one that never ends.
        let Ok(sent) = request.collect_text().await else { return };
        let url = Url::parse_with_base(&request.url(), "http://upstream.invalid").unwrap();
        let (method, path) = (request.method(), url.pathname().to_owned());
        if path == "/__peer/up" {
            return answer(&response, 200, &json!({}));
        }
        let body = if sent.is_empty() { Value::Null } else { json::parse(&sent).unwrap() };
        self.requests.borrow_mut().push(RecordedRequest { method: method.clone(), path: path.clone(), body: body.clone() });
        let directory = url.search_params().get("directory").unwrap_or("/repo").to_owned();
        match path.as_str() {
            "/event" => {
                response.write_head(200, [("content-type", "text/event-stream")]).unwrap();
                response.flush_headers();
                self.streams.borrow_mut().push(response);
                return;
            }
            "/mcp" | "/session/status" => return answer(&response, 200, &json!({})),
            "/session" if method == "POST" => return answer(&response, 200, &self.create(&directory, body.get("permission"))),
            _ if rt::re!(r"^\/mcp\/[^/]+\/disconnect$").test(&path) => return answer(&response, 200, &json!({})),
            _ => {}
        }
        let Some(rest) = path.strip_prefix("/session/") else { return answer(&response, 404, &json!({})) };
        let (id, tail) = rest.split_once('/').unwrap_or((rest, ""));
        let record = self.sessions.borrow().get(id).cloned();
        let Some(record) = record else {
            return answer(&response, 404, &json!({ "name": "NotFoundError", "data": { "message": "gone" } }));
        };
        match (method.as_str(), tail) {
            ("GET", "") => answer(&response, 200, &record),
            ("PATCH", "") => {
                let mut record = record;
                if let Some(permission) = body.get("permission") {
                    record["permission"] = permission.clone();
                }
                self.sessions.borrow_mut().insert(id.to_owned(), record.clone());
                answer(&response, 200, &record);
            }
            // OpenCode's fork copies the source's settings, its ruleset included.
            ("POST", "fork") => answer(&response, 200, &self.create(&directory, record.get("permission"))),
            (_, "message") => {
                let message = |kind: &str, role: &str| json!({ "info": { "id": format!("msg_{kind}_{id}"), "role": role }, "parts": [] });
                answer(&response, 200, &json!([message("u", "user"), message("a", "assistant")]));
            }
            (_, "children") => answer(&response, 200, &json!([])),
            (_, "abort") => answer(&response, 200, &json!(true)),
            _ => answer(&response, 404, &json!({})),
        }
    }

    fn create(&self, directory: &str, permission: Option<&Value>) -> Value {
        self.next.set(self.next.get() + 1);
        let id = format!("ses_{}", self.next.get());
        let mut record = json!({ "id": id, "directory": directory });
        if let Some(permission) = permission {
            record["permission"] = permission.clone();
        }
        self.sessions.borrow_mut().insert(id, record.clone());
        record
    }

    /// `{ name, authorization }` of each MCP server registered, in order.
    fn registrations(&self) -> Value {
        let requests = self.requests.borrow();
        let registered = requests.iter().filter(|request| request.method == "POST" && request.path == "/mcp");
        registered.map(|r| json!({ "name": r.body["name"], "authorization": r.body["config"]["headers"]["Authorization"] })).collect()
    }

    /// The action of the last rule matching `permission`, as OpenCode's own `disabled` reads a ruleset.
    fn decides(&self, session_id: &str, permission: &str) -> Option<String> {
        let sessions = self.sessions.borrow();
        let rules = sessions.get(session_id).and_then(|record| record["permission"].as_array()).cloned().unwrap_or_default();
        let matching = rules.iter().rfind(|rule| matches(text(&rule["permission"]), permission));
        matching.map(|rule| text(&rule["action"]).to_owned())
    }
}

/// OpenCode's wildcards: `*` any run, `?` any one character.
fn matches(pattern: &str, permission: &str) -> bool {
    match (pattern.chars().next(), permission.chars().next()) {
        (None, rest) => rest.is_none(),
        (Some('*'), _) => (0..=permission.len()).any(|at| permission.is_char_boundary(at) && matches(&pattern[1..], &permission[at..])),
        (Some(wanted), Some(found)) => (wanted == '?' || wanted == found) && matches(&pattern[wanted.len_utf8()..], &permission[found.len_utf8()..]),
        (Some(_), None) => false,
    }
}

/// Each test starts real servers on ports the pool picked free just before: one at a time.
static SERVERS: Mutex<()> = Mutex::new(());

struct Rig {
    adapter: Rc<dyn AgentAdapter>,
    fake: Rc<FakeOpenCode>,
    tools: Rc<RecordingSessionTools>,
    http: Server,
    peer: Peer,
    project: TempDir,
    abort: AbortController,
    consumed: Promise<()>,
    _turn: MutexGuard<'static, ()>,
}

impl Rig {
    async fn new(tools: Rc<RecordingSessionTools>) -> Self {
        let _turn = SERVERS.lock().unwrap_or_else(PoisonError::into_inner);
        let fake = Rc::new(FakeOpenCode::default());
        let answering = fake.clone();
        let http = create_server(move |request, response| {
            rt::spawn(answering.clone().handle(request.clone(), response.clone())).detach();
        });
        http.listen((0, "127.0.0.1")).await.unwrap();
        let (peer, abort) = (make_peer(), AbortController::new());
        let env = Env::from([
            ("PATH".to_owned(), path_env()),
            ("HOME".to_owned(), peer.dir.clone()),
            ("TMPDIR".to_owned(), peer.dir.clone()),
            ("MOCK_VERSION".to_owned(), "1.18.32".to_owned()),
            ("MOCK_UPSTREAM".to_owned(), format!("http://127.0.0.1:{}", http.port())),
        ]);
        let context = AdapterContext {
            clock: Rc::new(FixedClock("2026-10-14T00:00:00.000Z")),
            session_path: Rc::new(|| "/usr/bin".to_owned()),
            session_tools: Some(tools.clone()),
            ..adapter_context(&peer.dir, Some(peer.bin.clone()), env, abort.signal())
        };
        let adapter = create_open_code_adapter(context).await.unwrap();
        // The host's one consumer of the adapter's stream.
        let consumed = Rc::<Recorded>::default().consume(&adapter);
        Self { adapter, fake, tools, http, peer, project: temp_dir("orq-opencode-fork-tools-"), abort, consumed, _turn }
    }

    async fn start(&self, thread_id: &str, runtime_mode: RuntimeMode, resume_cursor: Option<Value>) -> ProviderSession {
        let (project, home) = (self.project.path(), system_home(&self.peer.dir));
        let input = StartSessionInput {
            project_path: Some(project.to_owned()),
            resume_cursor,
            ..StartSessionInput::new(thread_id, project, home, model("openrouter/google/gemini-3.1-flash-lite"), runtime_mode)
        };
        self.adapter.start_session(input).await.unwrap()
    }

    async fn dispose(self) {
        self.adapter.stop_all().await.unwrap();
        self.abort.abort();
        self.consumed.await;
        self.http.close_all_connections();
        self.http.close().await.unwrap();
        self.peer.cleanup();
    }
}

fn session_of(cursor: Option<&Value>) -> String {
    text(&cursor.expect("a resume cursor")["sessionId"]).to_owned()
}

/// a fork's child registers its own server under its own grant, and its ruleset allows only that server
#[rt::test]
async fn a_forks_child_registers_its_own_server_under_its_own_grant() {
    let r = Rig::new(recording_session_tools(None, RecordingSessionToolsOptions::default())).await;
    let (fake, tools) = (&r.fake, &r.tools);
    let parent_name = open_code_session_tools_server_name("parent");
    let child_name = open_code_session_tools_server_name("child");
    assert_ne!(parent_name, child_name);
    let (parent_echo, child_echo) = (format!("{parent_name}_echo"), format!("{child_name}_echo"));

    let parent = r.start("parent", RuntimeMode::ApprovalRequired, None).await;
    let parent_session = session_of(parent.resume_cursor.as_ref());
    assert_eq!(fake.decides(&parent_session, &parent_echo).as_deref(), Some("allow"));

    let fork = ForkConversationInput {
        source_thread_id: "parent".to_owned(),
        source_resume_cursor: parent.resume_cursor.clone().unwrap(),
        thread_id: "child".to_owned(),
        project_path: r.project.path().to_owned(),
        cwd: r.project.path().to_owned(),
        home: system_home(&r.peer.dir),
        server_pool: None,
        profile: None,
        box_: None,
        cut: ForkCut { first_removed_turn_id: None, retained_turn_ids: vec!["msg_u_x".to_owned()] },
    };
    let forked = r.adapter.fork_conversation(fork).await.unwrap();
    let child_session = session_of(Some(&forked.resume_cursor));
    assert_ne!(child_session, parent_session);
    assert_eq!(tools.grants.borrow().len(), 1, "a fork issues nothing");
    // What OpenCode copied: the parent's ruleset, which allows the parent's server.
    assert_eq!(fake.decides(&child_session, &parent_echo).as_deref(), Some("allow"));

    r.start("child", RuntimeMode::ApprovalRequired, Some(forked.resume_cursor)).await;
    let grants = tools.grants.borrow().clone();
    assert_eq!(grants.iter().map(|grant| grant.thread_id.as_str()).collect::<Vec<_>>(), ["parent", "child"]);
    let [parent_grant, child_grant] = &grants[..] else { unreachable!() };
    assert_ne!(child_grant.token, parent_grant.token);
    assert_eq!(
        fake.registrations(),
        json!([
            { "name": parent_name, "authorization": parent_grant.authorization },
            { "name": child_name, "authorization": child_grant.authorization }
        ])
    );
    // The child's resume re-asserted its own ruleset: its server only.
    assert_eq!(fake.decides(&child_session, &child_echo).as_deref(), Some("allow"));
    assert_eq!(fake.decides(&child_session, &parent_echo).as_deref(), Some("deny"), "never the parent's tools");
    // …and the parent's stays as it was.
    assert_eq!(fake.decides(&parent_session, &child_echo).as_deref(), Some("deny"));
    assert!(!parent_grant.revoked());
    r.dispose().await;
}

/// the thread's denied MCP servers are disconnected and ruled out — also without a grant (§12.1)
#[rt::test]
async fn denied_mcp_servers_are_disconnected_and_ruled_out() {
    for fail_grant in [false, true] {
        let tools = recording_session_tools(None, RecordingSessionToolsOptions { deny: vec!["remote".to_owned()], ..Default::default() });
        if fail_grant {
            tools.issue.set(Rc::new(|_, _| Promise::resolved(Err(Error::new("the endpoint could not bind")))));
        }
        let r = Rig::new(tools).await;
        let started = r.start("thread-d", RuntimeMode::FullAccess, None).await;
        let session = session_of(started.resume_cursor.as_ref());
        assert_eq!(r.fake.decides(&session, "remote_list").as_deref(), Some("deny"), "the denied server's tools (grant {})", !fail_grant);
        let disconnected = r.fake.requests.borrow().iter().any(|request| request.method == "POST" && request.path == "/mcp/remote/disconnect");
        assert!(disconnected, "disconnected on the instance");
        r.dispose().await;
    }
}
