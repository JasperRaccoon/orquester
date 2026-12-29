//! The session on a child whose streams are in memory, mostly what the TS suite does not hold; the lifecycle tests that drive the scripted mock
//! (`session.test.ts` and others) are in `orq-adapter-codex-7`.
use super::*;
use orq_agent_host_boxes_1::agent_host::adapter::IdGen;
use orq_agent_host_boxes_1::agent_host::adapter_testing::adapter_context;
use orq_agent_host_session_tools_1::agent_host::support::spawn::ChildExitReason;
use orq_api_agent_chat_13::api_pkg::agent_chat::RuntimeEventBody;
use rt::abort::AbortSignal;
use rt::json;
use rt::stream::{PassThrough, Writable};
use rt::testing::temp_dir;

/// Ids a test can name: an approval's request id is made of the `uuid`.
struct Fixed;
impl IdGen for Fixed {
    fn event_id(&self) -> String {
        "ev".to_owned()
    }
    fn message_id(&self, prefix: &str) -> String {
        prefix.to_owned()
    }
    fn uuid(&self) -> String {
        "uuid".to_owned()
    }
}

/// What the scripted server does with one request: answer it, or die (`None`).
type Answer = Rc<dyn Fn(&str, &Value) -> Option<Value>>;

/// A box whose `codex app-server` is a script.
struct Server {
    answer: Answer,
    stdout: PassThrough,
    /// Every frame the session wrote.
    sent: Rc<RefCell<Vec<Value>>>,
    exited: Deferred<ChildExitReason>,
    /// The MCP servers planned for the box.
    planned: RefCell<Vec<McpServerSpec>>,
}
impl Server {
    fn new(answer: impl Fn(&str, &Value) -> Option<Value> + 'static) -> Rc<Self> {
        Rc::new(Self {
            answer: Rc::new(answer),
            stdout: PassThrough::new(),
            sent: Rc::default(),
            exited: Deferred::new(),
            planned: RefCell::default(),
        })
    }
    fn deliver(&self, frame: Value) {
        self.stdout.write(format!("{}\n", json::stringify(&frame)));
    }
    fn child(&self) -> Rc<ProviderChild> {
        let (answer, sent, stdout, exited) = (self.answer.clone(), self.sent.clone(), self.stdout.clone(), self.exited.clone());
        let stdin = Writable::sink(move |chunk| {
            for line in rt::stream::text(chunk).lines() {
                let frame = json::parse(line).unwrap();
                sent.borrow_mut().push(frame.clone());
                let Some(method) = frame.get("method").and_then(Value::as_str).filter(|_| frame.get("id").is_some()) else { continue };
                let answered = answer(method, &frame["params"]);
                let (stdout, exited) = (stdout.clone(), exited.clone());
                rt::spawn(async move {
                    rt::promise::after_microtasks(1).await;
                    match answered {
                        Some(result) => {
                            stdout.write(format!("{}\n", json::stringify(&json!({ "id": frame["id"], "result": result }))));
                        }
                        None => {
                            exited.resolve(ChildExitReason::Exit { code: 3 });
                        }
                    }
                })
                .detach();
            }
        });
        let (gone, reason, killed) = (self.exited.promise(), self.exited.promise(), self.exited.clone());
        Rc::new(ProviderChild {
            pid: None,
            stdin,
            stdout: self.stdout.clone().into(),
            stderr: PassThrough::new().into(),
            box_: None,
            exited: self.exited.promise(),
            has_exited: Rc::new(move || gone.is_settled()),
            exit_reason: Rc::new(move || reason.is_settled().then_some(ChildExitReason::Exit { code: 0 })),
            kill: Rc::new(move |_| {
                // A signal's effect is seen later, never in the call.
                let killed = killed.clone();
                rt::spawn(async move {
                    rt::promise::after_microtasks(1).await;
                    killed.resolve(ChildExitReason::Exit { code: 0 });
                    killed.promise().await
                })
            }),
        })
    }
    /// The params of the newest request of `method`.
    fn params_of(&self, method: &str) -> Value {
        self.sent.borrow().iter().rfind(|frame| frame["method"] == method).unwrap_or_else(|| panic!("no {method}"))["params"].clone()
    }
}
#[async_trait(?Send)]
impl CodexBoxHost for Server {
    fn spawn(&self, _: BoxSpawnInput) -> Rc<ProviderChild> {
        self.child()
    }
    async fn token(&self, _: Option<&str>) -> Result<AgentTokenGrant> {
        let extra = [("chatgptAccountId".to_owned(), "workspace".to_owned())].into_iter().collect();
        Ok(AgentTokenGrant { access_token: "the-token".to_owned(), expires_at: None, extra: Some(extra) })
    }
    async fn bridge_mcp_servers(&self, servers: &[McpServerSpec]) -> Result<McpBridgePlan> {
        self.planned.replace(servers.to_vec());
        Ok(McpBridgePlan { in_box: servers.to_vec(), ..Default::default() })
    }
}

/// The server's usual answers.
fn usual(method: &str) -> Value {
    match method {
        "initialize" => json!({ "codexHome": "/box/codex" }),
        "thread/start" | "thread/resume" => json!({ "thread": { "id": "thread-1", "historyMode": "paginated" } }),
        "turn/start" => json!({ "turn": { "id": "turn-1" } }),
        _ => json!({}),
    }
}

struct World {
    session: Rc<CodexSession>,
    events: Rc<RefCell<Vec<RuntimeEventBody>>>,
    raw_frames: Rc<RefCell<Vec<Value>>>,
}
fn world(server: &Rc<Server>, change: impl FnOnce(&mut CodexSessionOptions)) -> World {
    let (events, raw_frames): (Rc<RefCell<Vec<_>>>, Rc<RefCell<Vec<_>>>) = Default::default();
    let (emitted, logged) = (events.clone(), raw_frames.clone());
    let context = AdapterContext {
        ids: Rc::new(Fixed),
        resolve_attachment_path: Rc::new(|_, id| {
            let path = format!("/attachments/{id}");
            Box::pin(async move { Ok(path) })
        }),
        log_raw_frame: Rc::new(move |_, frame| logged.borrow_mut().push(frame.clone())),
        ..adapter_context("", None, Env::new(), AbortSignal::never())
    };
    let mut options = CodexSessionOptions {
        context,
        thread_id: "t1".to_owned(),
        cwd: "/box/repo".to_owned(),
        codex_home: Some("/box/codex".to_owned()),
        bin: "codex".to_owned(),
        env: Env::new(),
        runtime_mode: RuntimeMode::ApprovalRequired,
        model_selection: ModelSelection { model: "gpt-5.5".to_owned(), ..Default::default() },
        auto_compact: None,
        resume_cursor: None,
        require_resume: false,
        known_goal: None,
        carry_goal: false,
        emit: Rc::new(move |draft| emitted.borrow_mut().push(draft.body)),
        on_closed: Rc::new(|_| {}),
        session_tools: None,
        denied_mcp_servers: Vec::new(),
        app_context: None,
        mcp_app_snapshots: None,
        profile: None,
        box_: Some(CodexBoxLaunch { launch: server.clone(), env_unset: Vec::new(), host_env: Env::new(), host_codex_home: None }),
    };
    change(&mut options);
    World { session: CodexSession::new(options), events, raw_frames }
}

/// A child that dies during the resume fails the start with how it ended, as the request on the closed transport does.
#[rt::test]
async fn child_gone_during_the_resume_is_named_by_the_start() {
    let server = Server::new(|method, _| (method != "thread/resume").then(|| usual(method)));
    let world = world(&server, |options| options.resume_cursor = Some(json!({ "threadId": "thread-0" })));
    let refused = world.session.start().await.unwrap_err();
    assert!(refused.message().starts_with("codex app-server transport closed: "), "{refused:?}");
    assert_eq!(world.session.summary().status, ProviderSessionStatus::Error);
}

/// So does a turn whose child dies while its MCP servers are reloaded.
#[rt::test]
async fn child_gone_before_the_turn_is_named_by_the_turn() {
    let server = Server::new(|method, _| (method != "config/mcpServer/reload").then(|| usual(method)));
    let world = world(&server, |_| {});
    world.session.start().await.unwrap();
    server.deliver(json!({ "method": "mcpServer/startupStatus/updated", "params": { "name": "docs", "status": "ready" } }));
    let refused = world.session.send_turn(CodexSendTurnInput::text("hi")).await.unwrap_err();
    assert!(refused.message().starts_with("codex app-server transport closed: "), "{refused:?}");
}

/// A `skills/list` answer without its lists fails a profile thread's start: read as "no skills", the thread would load the global ones.
#[rt::test]
async fn profile_start_fails_without_a_skill_list() {
    for answer in [json!({}), json!({ "data": [{ "cwd": "/box/repo" }] })] {
        let server = Server::new(move |method, _| Some(if method == "skills/list" { answer.clone() } else { usual(method) }));
        let profile = CodexProfileLaunch { codex_home: "/box/codex".to_owned(), ..Default::default() };
        let world = world(&server, |options| options.profile = Some(profile));
        let refused = world.session.start().await.unwrap_err();
        assert!(refused.message().contains("Codex did not list its skills"), "{refused:?}");
        assert!(!server.sent.borrow().iter().any(|frame| frame["method"] == "thread/start"));
        world.session.stop().await;
    }
}

/// A skill with fields this build does not expect is still listed, and switched off by its path.
#[rt::test]
async fn profile_switches_off_oddly_listed_skills() {
    let skills = json!([
        { "path": "/home/u/.agents/skills/a/SKILL.md", "name": "a", "description": null, "scope": "elsewhere" },
        { "path": "/box/codex/skills/b/SKILL.md", "name": "b", "scope": "user", "enabled": true },
        { "path": "/opt/skills/c/SKILL.md", "name": "c", "scope": "user" },
        { "name": "pathless", "scope": "user" },
    ]);
    let listed = json!({ "data": [{ "cwd": "/box/repo", "skills": skills }] });
    let server = Server::new(move |method, _| Some(if method == "skills/list" { listed.clone() } else { usual(method) }));
    let profile = CodexProfileLaunch {
        codex_home: "/box/codex".to_owned(),
        codex_home_real: None,
        user_skill_roots: vec!["/home/u/.agents/skills/".to_owned()],
    };
    let world = world(&server, |options| options.profile = Some(profile));
    world.session.start().await.unwrap();
    let off = json!([
        { "path": "/home/u/.agents/skills/a/SKILL.md", "enabled": false },
        { "path": "/opt/skills/c/SKILL.md", "enabled": false },
    ]);
    assert_eq!(server.params_of("thread/start")["config"]["skills"], json!({ "config": off }));
    let names: Vec<_> = world.session.catalog().unwrap().skills.into_iter().map(|skill| skill.name).collect();
    assert_eq!(names, ["b", "pathless"]);
    world.session.stop().await;
    assert!(world.session.catalog().is_none());
}

/// An amendment is answered as the server proposed it, whatever its shape; a box login's token never reaches the raw log.
#[rt::test]
async fn proposed_amendment_goes_back_as_it_came() {
    let server = Server::new(|method, _| Some(usual(method)));
    let world = world(&server, |_| {});
    world.session.start().await.unwrap();
    assert_eq!(server.params_of("account/login/start")["accessToken"], "the-token");
    assert!(!json::stringify(&*world.raw_frames.borrow()).contains("the-token"));

    world.session.send_turn(CodexSendTurnInput::text("hi")).await.unwrap();
    for (id, amendment) in [(0, json!(["cargo", "test"])), (1, json!({ "prefix": ["cargo"], "scope": "repo" }))] {
        let params = json!({
            "threadId": "thread-1", "turnId": "turn-1", "itemId": format!("item-{id}"), "command": "cargo test",
            "proposedExecpolicyAmendment": amendment,
        });
        server.deliver(json!({ "id": id, "method": "item/commandExecution/requestApproval", "params": params }));
        world.session.respond_to_approval(&format!("codex-t1-uuid-{}", id + 1), ApprovalDecision::AcceptAlways);
        rt::promise::after_microtasks(20).await;
        let answer = server.sent.borrow().last().cloned();
        let decision = json!({ "acceptWithExecpolicyAmendment": { "execpolicy_amendment": amendment } });
        assert_eq!(answer, Some(json!({ "id": id, "result": { "decision": decision } })));
    }
    world.session.stop().await;
    assert!(matches!(world.events.borrow().last(), Some(RuntimeEventBody::SessionExited(_))));
}

/// a cut line and an answer nobody waits for are warned about without the secrets they hold
#[rt::test]
async fn unread_lines_are_warned_about_without_their_secrets() {
    let server = Server::new(|method, _| Some(usual(method)));
    let world = world(&server, |_| {});
    world.session.start().await.unwrap();
    world.events.borrow_mut().clear();
    let answer = |key: &str| json!({ "id": 99, "result": { "config": { "mcp_servers": { "docs": { "command": "docs", "env": { "API_KEY": key } } } } } });
    server.deliver(answer("a-secret"));
    server.stdout.write("{\"env\":{\"API_KEY\":\"a-secr\n");
    rt::promise::after_microtasks(20).await;
    let warnings: Vec<_> = world.events.borrow().iter().filter_map(|event| match event {
        RuntimeEventBody::RuntimeWarning(warning) => Some((warning.message.clone(), warning.detail.clone().unwrap())),
        _ => None,
    }).collect();
    assert_eq!(warnings, [
        ("codex: response for unknown request id 99".to_owned(), answer("[redacted]")),
        ("codex: unparseable line".to_owned(), json!("<string len=25>")),
    ]);
    world.session.stop().await;
}

/// The host's definition of a box's MCP server is used even when it has a field JSON cannot hold.
#[rt::test]
async fn host_mcp_definition_with_a_huge_integer_is_used() {
    let home = temp_dir("orq-codex-session-");
    home.write("config.toml", "[mcp_servers.docs]\ncommand = \"docs\"\ntool_timeout_sec = 9223372036854775807\nenv = { KEY = \"secret\" }\n");
    let read = json!({ "config": { "mcp_servers": { "docs": { "command": "docs", "env": { "KEY": "" } } } } });
    let server = Server::new(move |method, _| Some(if method == "config/read" { read.clone() } else { usual(method) }));
    let host_codex_home = Some(home.path().to_owned());
    let launch = CodexBoxLaunch { launch: server.clone(), env_unset: Vec::new(), host_env: Env::new(), host_codex_home };
    let world = world(&server, |options| options.box_ = Some(launch));
    world.session.start().await.unwrap();
    let env: IndexMap<String, String> = [("KEY".to_owned(), "secret".to_owned())].into_iter().collect();
    assert_eq!(server.planned.borrow()[0].env, Some(env));
    world.session.stop().await;
}

/// A currency sign before a skill's name is Codex's `$`, an amount stays prose, and every sticky setting is spelled out in the wire's order.
#[rt::test]
async fn turn_start_params() {
    let server = Server::new(|method, _| Some(usual(method)));
    let world = world(&server, |_| {});
    world.session.start().await.unwrap();
    world.session.send_turn(CodexSendTurnInput::text("€review £a-b:c, €50 ¥1.5k $2k x€y ₿go")).await.unwrap();
    let expected = json!({
        "threadId": "thread-1",
        "input": [{ "type": "text", "text": "$review £a-b:c, €50 ¥1.5k $2k x€y $go", "text_elements": [] }],
        "approvalPolicy": "untrusted",
        "approvalsReviewer": "user",
        "sandboxPolicy": { "type": "readOnly", "networkAccess": false },
        "model": "gpt-5.5",
        "collaborationMode": {
            "mode": "default",
            "settings": { "model": "gpt-5.5", "reasoning_effort": null, "developer_instructions": null },
        },
    });
    assert_eq!(json::stringify(&server.params_of("turn/start")), json::stringify(&expected));
    world.session.stop().await;
}
