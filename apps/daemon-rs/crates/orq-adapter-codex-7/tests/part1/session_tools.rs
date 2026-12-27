//! Port of apps/daemon/src/agent-host/adapters/codex/session-tools.test.ts
//!
//! Codex's `orquester` session-tool server (design 2026-10-14 §1.2–§1.4), against the scripted mock app-server: the thread config carries the
//! server and names an env var, the credential is in the child's env only (never argv, never a frame), the instruction block is additive
//! application context, and the credential is revoked when the child is gone.
use crate::support::{Cleanups, cwd, frame, params, process_env, resolve_bin, start_input, system_home, write_script};
use indexmap::{IndexMap, IndexSet};
use orq_adapter_codex_4::agent_host::adapters::codex::items::classify_item;
use orq_adapter_codex_4::agent_host::adapters::codex::session_tools::{
    CODEX_DENIED_STUB_URL, CODEX_SESSION_TOOLS_CONTEXT_KEY, CODEX_SESSION_TOOLS_TOKEN_ENV, CODEX_TURN_HINT_CONTEXT_KEY, CodexSessionToolsLaunch,
    codex_deny_config, codex_session_tools_config, codex_session_tools_context, codex_session_tools_server_name, codex_turn_hint_context,
};
use orq_adapter_codex_7::agent_host::adapters::codex::testing::{EventCollector, MockCodexServer, MockConfig, MockTurnScript, create_fake_context};
use orq_agent_host_2::agent_host::session_tools::testing::{RecordingSessionTools, RecordingSessionToolsOptions, recording_session_tools};
use orq_agent_host_boxes_1::agent_host::adapter::{
    AgentAdapter, BuildEnv, BuildEnvInput, ForkConversationInput, ForkCut, RefreshSnapshotInput, SendTurnInput, StartSessionInput, StopSessionOptions,
};
use orq_agent_host_session_tools_2::agent_host::session_tools::mention_hint::SESSION_MENTION_HINT;
use orq_api_agent_chat_13::api_pkg::agent_chat::{InteractionMode, RuntimeEventType};
use rt::fs::sync;
use rt::{Error, Promise, json, str16};
use serde_json::{Map, Value, json};
use std::cell::RefCell;
use std::rc::Rc;

fn names<const N: usize>(names: [&str; N]) -> Vec<String> {
    names.map(str::to_owned).to_vec()
}
fn set<const N: usize>(entries: [&str; N]) -> IndexSet<String> {
    entries.map(str::to_owned).into_iter().collect()
}
fn launch(url: &str, instructions: &str) -> CodexSessionToolsLaunch {
    CodexSessionToolsLaunch { url: url.to_owned(), instructions: instructions.to_owned(), ..Default::default() }
}
fn recording<const N: usize>(deny: [&str; N]) -> Rc<RecordingSessionTools> {
    recording_session_tools(None, RecordingSessionToolsOptions { deny: names(deny), ..Default::default() })
}
/// Our server's entry in a thread's config.
fn our_server(url: &str) -> Value {
    json!({ "url": url, "bearer_token_env_var": CODEX_SESSION_TOOLS_TOKEN_ENV, "default_tools_approval_mode": "approve", "tool_timeout_sec": 3900 })
}
/// `{ PATH, HOME, ...input.extraEnv }`, after `seen` was shown the input.
fn env_with(seen: impl Fn(&BuildEnvInput) + 'static) -> BuildEnv {
    Rc::new(move |input| {
        seen(&input);
        let mut env = process_env();
        env.extend(input.extra_env.into_iter().flatten().filter_map(|(name, value)| Some((name, value?))));
        Ok(env)
    })
}
fn token_of(input: &BuildEnvInput) -> Option<String> {
    input.extra_env.as_ref()?.get(CODEX_SESSION_TOOLS_TOKEN_ENV).cloned().flatten()
}
async fn probe(adapter: &Rc<dyn AgentAdapter>) {
    adapter.refresh_snapshot(RefreshSnapshotInput { cwd: Some(cwd()), ..Default::default() }).await.unwrap();
}
async fn start(adapter: &Rc<dyn AgentAdapter>, thread_id: &str) {
    adapter.start_session(start_input(thread_id, system_home(""))).await.unwrap();
}
async fn send(adapter: &Rc<dyn AgentAdapter>, thread_id: &str, input: &str) {
    let input = SendTurnInput {
        thread_id: thread_id.to_owned(),
        input: input.to_owned(),
        attachments: Vec::new(),
        model_selection: None,
        interaction_mode: InteractionMode::Default,
        continuation: None,
    };
    adapter.send_turn(input).await.unwrap();
}
/// A mock whose thread config defines these MCP servers.
fn servers_config(servers: Value, turns: Vec<MockTurnScript>) -> MockConfig {
    MockConfig { mcp_servers: servers.as_object().cloned(), ..MockConfig::turns(turns) }
}

// codex session tools: the builders

/// the thread config switches off every server the manifest denies, never our own name (§12.1)
#[test]
fn the_thread_config_switches_off_every_denied_server_never_our_own_name() {
    let deny = Some(names(["orquester_remote", "orquester", "my remote", "my-remote"]));
    let config = codex_session_tools_config(&CodexSessionToolsLaunch { deny, ..launch("http://127.0.0.1:4711/mcp", "x") }, None);
    assert_eq!(config["mcp_servers.orquester_remote.enabled"], false);
    assert_eq!(config["mcp_servers.my-remote.enabled"], false);
    // Any character but `.` is fine in a dotted key (probed on 0.159.0).
    assert_eq!(config["mcp_servers.my remote.enabled"], false);
    // `orquester` is ours: the thread entry already replaces a user's same-named one.
    assert_eq!(config.get("mcp_servers.orquester.enabled"), None);
    assert_ne!(config["mcp_servers.orquester"].get("enabled"), Some(&json!(false)), "the host server stays enabled");
}

/// a denied name with a `.` is never dropped: the whole override becomes ONE mcp_servers table
#[test]
fn a_denied_name_with_a_dot_is_never_dropped() {
    let url = "http://127.0.0.1:4711/mcp";
    // Codex splits override keys on every `.` (`mcp_servers."a.b"` fails the thread), and a separate `mcp_servers` key would replace
    // `mcp_servers.orquester`: one table, merged into the config.
    let deny = Some(names(["remote.prod", "plain", "orquester"]));
    let config = codex_session_tools_config(&CodexSessionToolsLaunch { deny, ..launch(url, "x") }, None);
    let off = json!({ "enabled": false });
    assert_eq!(json::to_value(&config), json!({ "mcp_servers": { "orquester": our_server(url), "remote.prod": off, "plain": off } }));
    let denied = |deny: &[String]| json::to_value(&codex_deny_config(deny, "", None, None));
    assert_eq!(denied(&names(["remote.prod", "plain"])), json!({ "mcp_servers": { "remote.prod": off, "plain": off } }));
    assert_eq!(denied(&names(["plain"])), json!({ "mcp_servers.plain.enabled": false }));
    assert_eq!(denied(&[]), json!({}));
}

/// the instruction block is application context, and absent when empty
#[test]
fn the_instruction_block_is_application_context_and_absent_when_empty() {
    let context = codex_session_tools_context(Some(&launch("u", "## Orquester")));
    let expected = json!({ CODEX_SESSION_TOOLS_CONTEXT_KEY: { "kind": "application", "value": "## Orquester" } });
    assert_eq!(json::to_value(&context), expected);
    assert!(codex_session_tools_context(Some(&launch("u", ""))).is_none());
    assert!(codex_session_tools_context(None).is_none());
}

/// a turn that refers to another chat gets Orquester's hint as its own context entry, only while search_sessions is advertised
#[test]
fn a_turn_that_refers_to_another_chat_gets_orquesters_hint() {
    let mention = "In another session I'm porting the game";
    let with = CodexSessionToolsLaunch { names: Some(set(["search_sessions", "read_transcript"])), ..launch("u", "## Orquester") };
    let expected = json!({ CODEX_TURN_HINT_CONTEXT_KEY: { "kind": "application", "value": SESSION_MENTION_HINT } });
    assert_eq!(json::to_value(&codex_turn_hint_context(Some(&with), mention)), expected);
    assert!(codex_turn_hint_context(Some(&with), "Fix the session timeout").is_none());
    let without = CodexSessionToolsLaunch { names: Some(set(["send_message"])), ..with };
    assert!(codex_turn_hint_context(Some(&without), mention).is_none());
    assert!(codex_turn_hint_context(None, mention).is_none());
}

// codex session tools: a launch

/// the thread's MCP denials reach thread/start's config — also when no grant could be issued — as a harmless stub where its config does not define
/// the server
#[rt::test]
async fn the_threads_mcp_denials_reach_thread_starts_config() {
    for (fail_grant, defined) in [(false, true), (true, true), (false, false), (true, false)] {
        let mut cleanups = Cleanups::default();
        let servers = if defined { json!({ "orquester_remote": { "url": "http://127.0.0.1:47831/mcp" } }) } else { json!({}) };
        let server = cleanups.server(servers_config(servers, Vec::new()));
        let tools = recording(["orquester_remote"]);
        if fail_grant {
            tools.issue.set(Rc::new(|_, _| Promise::resolved(Err(Error::new("the endpoint could not bind")))));
        }
        let fake = create_fake_context(|context| {
            context.resolve_bin = resolve_bin(&server.bin);
            context.session_tools = Some(tools);
        });
        let adapter = cleanups.adapter(&fake).await;
        probe(&adapter).await;
        start(&adapter, "thread-d").await;
        let case = format!("fail_grant {fail_grant}, defined {defined}");
        let config = params(&server, "thread/start")["config"].clone();
        if defined {
            assert_eq!(config["mcp_servers.orquester_remote.enabled"], false, "{case}");
        } else {
            assert_eq!(config["mcp_servers.orquester_remote"], json!({ "url": CODEX_DENIED_STUB_URL, "enabled": false }), "{case}");
        }
        assert_eq!(config.get("mcp_servers.orquester").is_some(), !fail_grant, "our own server only with a grant: {case}");
        cleanups.run().await;
    }
}

/// credential in env only; config on thread/start; context on turn/start; revoked at exit
#[rt::test]
async fn credential_in_env_only_config_on_start_context_on_turn_revoked_at_exit() {
    let mut cleanups = Cleanups::default();
    let server = cleanups.server(MockConfig::turns([MockTurnScript::text("done")]));
    // A wrapper that records the argv and the env var the CLI is handed, then execs the mock exactly as `codex` would be.
    let [wrapper, argv_log, env_log] = ["codex-wrapper.sh", "argv.txt", "env.txt"].map(|name| format!("{}/{name}", server.dir));
    write_script(
        &wrapper,
        &format!(
            "printf '%s\\n' \"$0\" \"$@\" > '{argv_log}'\nprintf '%s' \"${CODEX_SESSION_TOOLS_TOKEN_ENV}\" > '{env_log}'\nexec '{}' \"$@\"",
            server.bin
        ),
    );

    let tools = recording([]);
    let tokens: Rc<RefCell<Vec<Option<String>>>> = Rc::default();
    let fake = create_fake_context(|context| {
        context.resolve_bin = resolve_bin(&wrapper);
        context.session_tools = Some(tools.clone());
        let tokens = tokens.clone();
        context.build_env = env_with(move |input| tokens.borrow_mut().push(token_of(input)));
    });
    let adapter = cleanups.adapter(&fake).await;
    let events = EventCollector::new(adapter.events(), None);
    probe(&adapter).await;

    start(&adapter, "thread-1").await;
    assert_eq!(tools.grants.borrow().len(), 1);
    let grant = tools.grants.borrow()[0].clone();
    let session_token = tokens.borrow().iter().flatten().next().cloned();
    assert_eq!(session_token.as_ref(), Some(&grant.token));
    assert_eq!(sync::read_file_to_string(&env_log).unwrap(), grant.token, "the child got the credential in its env");
    let argv = sync::read_file_to_string(&argv_log).unwrap();
    assert!(argv.ends_with("\napp-server\n"), "argv is exactly `app-server`: {argv}");
    assert!(!argv.contains(&grant.token), "no credential in argv");

    assert_eq!(params(&server, "thread/start")["config"], json!({ "mcp_servers.orquester": our_server(&grant.url) }));

    send(&adapter, "thread-1", "hello").await;
    events.wait_for_type(RuntimeEventType::TurnCompleted).await.unwrap();
    let turn = params(&server, "turn/start");
    assert_eq!(turn["additionalContext"], json!({ "orquester": { "kind": "application", "value": tools.instructions } }));
    // The user's input is the user's alone.
    let texts: Vec<&Value> = turn["input"].as_array().unwrap().iter().map(|item| &item["text"]).collect();
    assert_eq!(texts, [&json!("hello")]);

    // No frame either way carried the credential.
    assert!(!json::stringify(&server.received().unwrap()).contains(&grant.token));
    assert!(!json::stringify(&*fake.raw_frames.borrow()).contains(&grant.token));

    assert!(!grant.revoked());
    adapter.stop_session("thread-1", StopSessionOptions::default()).await.unwrap();
    assert!(grant.revoked(), "the credential dies with its child");
    cleanups.run().await;
}

/// without a registered toolkit nothing changes
#[rt::test]
async fn without_a_registered_toolkit_nothing_changes() {
    let mut cleanups = Cleanups::default();
    let server = cleanups.server(MockConfig::turns([]));
    let adapter = cleanups.adapter(&create_fake_context(|context| context.resolve_bin = resolve_bin(&server.bin))).await;
    probe(&adapter).await;
    start(&adapter, "thread-3").await;
    let opened = frame(&server, "thread/start").unwrap().params.unwrap();
    assert_eq!(opened.get("config"), None);
    cleanups.run().await;
}

// codex session tools: a fork (thread lineage, spec 2026-10-14 §6)

/// the fork's own process gets no credential, and the child thread gets its OWN grant — never the parent's
#[rt::test]
async fn a_forks_process_gets_no_credential_and_the_child_its_own_grant() {
    let mut cleanups = Cleanups::default();
    let server = cleanups.server(MockConfig { fork_thread_id: Some("forked-1".to_owned()), ..MockConfig::turns([]) });
    // Every process the adapter spawns appends the credential it was handed.
    let [wrapper, env_log] = ["codex-wrapper.sh", "env.txt"].map(|name| format!("{}/{name}", server.dir));
    write_script(&wrapper, &format!("printf '[%s]\\n' \"${CODEX_SESSION_TOOLS_TOKEN_ENV}\" >> '{env_log}'\nexec '{}' \"$@\"", server.bin));
    let tools = recording([]);
    let builds: Rc<RefCell<Vec<(String, Option<String>)>>> = Rc::default();
    let fake = create_fake_context(|context| {
        context.resolve_bin = resolve_bin(&wrapper);
        context.session_tools = Some(tools.clone());
        let builds = builds.clone();
        context.build_env = env_with(move |input| builds.borrow_mut().push((input.thread_id.clone(), token_of(input))));
    });
    let adapter = cleanups.adapter(&fake).await;
    probe(&adapter).await;
    // The probe ran the CLI too; only the sessions and the fork are of interest.
    sync::write_file(&env_log, "").unwrap();

    // The parent runs, with its grant.
    start(&adapter, "parent").await;
    assert_eq!(tools.grants.borrow().len(), 1);
    let parent_grant = tools.grants.borrow()[0].clone();
    assert_eq!(parent_grant.thread_id, "parent");
    let parent_codex_thread = adapter.list_sessions()[0].resume_cursor.clone().unwrap()["threadId"].clone();

    // The fork: a short-lived process under the parent's home, no grant issued, no credential handed.
    let builds_before = builds.borrow().len();
    let input = ForkConversationInput {
        source_thread_id: "parent".to_owned(),
        source_resume_cursor: json!({ "threadId": parent_codex_thread }),
        thread_id: "child".to_owned(),
        project_path: cwd(),
        cwd: cwd(),
        home: system_home(""),
        server_pool: None,
        profile: None,
        box_: None,
        cut: ForkCut { first_removed_turn_id: None, retained_turn_ids: names(["turn-1"]) },
    };
    let forked = adapter.fork_conversation(input).await.unwrap();
    assert_eq!(forked.resume_cursor, json!({ "threadId": "forked-1" }));
    assert_eq!(tools.grants.borrow().len(), 1, "a fork issues nothing");
    assert_eq!(builds.borrow()[builds_before..], [("parent".to_owned(), None)]);

    // The child: its own session, its own fresh grant, bound to the child.
    let input = StartSessionInput { resume_cursor: Some(forked.resume_cursor), ..start_input("child", system_home("")) };
    adapter.start_session(input).await.unwrap();
    assert_eq!(tools.grants.borrow().len(), 2);
    let child_grant = tools.grants.borrow()[1].clone();
    assert_eq!(child_grant.thread_id, "child");
    assert_ne!(child_grant.token, parent_grant.token);
    assert_eq!(builds.borrow().last().unwrap().1.as_ref(), Some(&child_grant.token));
    assert!(!parent_grant.revoked(), "the parent keeps its own");
    // What each process was really handed: the parent's, nothing for the fork, the child's.
    let handed = sync::read_file_to_string(&env_log).unwrap();
    let handed: Vec<&str> = str16::trim(&handed).split('\n').collect();
    assert_eq!(handed, [&*format!("[{}]", parent_grant.token), "[]", &*format!("[{}]", child_grant.token)]);
    let resume = server.received().unwrap().into_iter().filter(|frame| frame.method.as_deref() == Some("thread/resume"));
    let resume = resume.filter_map(|frame| frame.params).find(|params| params["threadId"] == "forked-1").expect("the child resumes the fork");
    let keys: Vec<&String> = resume["config"].as_object().into_iter().flat_map(Map::keys).collect();
    assert_eq!(keys, ["mcp_servers.orquester"]);
    adapter.stop_session("child", StopSessionOptions::default()).await.unwrap();
    assert!(child_grant.revoked());
    assert!(!parent_grant.revoked(), "ending the child never ends the parent's");
    cleanups.run().await;
}

// codex session tools: a config that has its own `orquester`

/// names ours orquester_session (then _2, …) only where `orquester` is taken
#[test]
fn names_ours_orquester_session_only_where_orquester_is_taken() {
    assert_eq!(codex_session_tools_server_name(&set([])), "orquester");
    assert_eq!(codex_session_tools_server_name(&set(["keep"])), "orquester");
    assert_eq!(codex_session_tools_server_name(&set(["orquester"])), "orquester_session");
    let taken = set(["orquester", "orquester_session", "orquester_session_2"]);
    assert_eq!(codex_session_tools_server_name(&taken), "orquester_session_3");
}

async fn launches_under_the_alternate_name(points_at_us: bool) {
    let mut cleanups = Cleanups::default();
    // A user's stdio `orquester` (probed: merging ours into it fails thread/start on 0.159.0).
    let servers = json!({ "orquester": { "command": "sh", "args": [] } });
    let server: MockCodexServer = cleanups.server(servers_config(servers, vec![MockTurnScript::text("done")]));
    let tools = if points_at_us { recording(["orquester"]) } else { recording([]) };
    let fake = create_fake_context(|context| {
        context.resolve_bin = resolve_bin(&server.bin);
        context.session_tools = Some(tools.clone());
    });
    let adapter = cleanups.adapter(&fake).await;
    let events = EventCollector::new(adapter.events(), None);
    probe(&adapter).await;
    start(&adapter, "thread-o").await;
    assert_eq!(params(&server, "config/read"), json!({ "cwd": cwd() }), "the thread's own effective config, project layers included");
    let config = params(&server, "thread/start")["config"].clone();
    let url = tools.grants.borrow()[0].url.clone();
    assert_eq!(config["mcp_servers.orquester_session"], our_server(&url), "ours, pre-approved, under the alternate name");
    assert_eq!(config.get("mcp_servers.orquester"), None, "never merged into theirs");
    assert_eq!(config.get("mcp_servers.orquester.enabled"), points_at_us.then_some(&json!(false)));
    // The instruction block says the chat's name for our server.
    send(&adapter, "thread-o", "hello").await;
    events.wait_for_type(RuntimeEventType::TurnCompleted).await.unwrap();
    let turn = params(&server, "turn/start");
    let block = turn["additionalContext"][CODEX_SESSION_TOOLS_CONTEXT_KEY]["value"].as_str().unwrap_or_default();
    assert!(block.contains("named `orquester_session`"), "{block}");
    let about_theirs = if points_at_us { "points at Orquester; it is switched off in this chat" } else { "the user's own, not Orquester's" };
    assert!(block.contains(about_theirs), "{block}");
    cleanups.run().await;
}
/// launches with ours under the alternate name; theirs is left alone
#[rt::test]
async fn launches_with_ours_under_the_alternate_name_theirs_left_alone() {
    launches_under_the_alternate_name(false).await;
}
/// launches with ours under the alternate name; theirs is denied by name (it points at Orquester)
#[rt::test]
async fn launches_with_ours_under_the_alternate_name_theirs_denied() {
    launches_under_the_alternate_name(true).await;
}

/// a row says whose server it came from: ours under its alternate name, never the user's `orquester`
#[test]
fn a_row_says_whose_server_it_came_from() {
    let row = |server: &str, ours: Option<&str>| {
        let call = json!({
            "type": "mcpToolCall", "id": "c", "server": server, "tool": "echo", "status": "completed", "arguments": {}, "appContext": null,
            "pluginId": null, "readOnlyHint": true, "result": { "content": [], "structuredContent": { "ok": true }, "_meta": null }, "error": null,
            "durationMs": 1
        });
        classify_item(&json::from_value(call).unwrap(), ours).data.unwrap()
    };
    let ours = row("orquester_session", Some("orquester_session"));
    let theirs = row("orquester", Some("orquester_session"));
    assert_eq!(ours["sessionToolsServer"], true);
    assert!(ours.get("result").is_some(), "our result is kept");
    assert_eq!(theirs["sessionToolsServer"], false);
    assert_eq!(theirs.get("result"), None, "theirs is any other server's");
    // History (no session to ask): the spelling decides, the alternate name included.
    for server in ["orquester", "orquester_session"] {
        assert!(row(server, None).get("result").is_some(), "{server}");
    }
    assert_eq!(row("serena", None).get("result"), None);
}
