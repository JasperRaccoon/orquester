//! Port of apps/daemon/src/agent-host/boxes/grok-box.test.ts
use crate::support::{
    account, assert_matches_re, box_connection, connector, frames_of, grant, launch_box, methods_of, mkdirs, model, write_executable, write_json,
    write_login_shell,
};
use orq_adapter_codex_7::agent_host::adapters::codex::testing::{EventCollector, FakeContext, create_fake_context};
use orq_adapter_grok_3::agent_host::adapters::grok::box_launch::{GrokBoxMcpServersInput, grok_box_mcp_servers};
use orq_agent_host_boxes_1::agent_host::adapter::{SendTurnInput, StartSessionInput};
use orq_agent_host_boxes_1::agent_host::adapter_testing::Quiet;
use orq_agent_host_boxes_1::agent_host::boxes::{AgentHostBoxesOptions, BoxLaunch, BoxLaunchAgent, BoxLaunchInput, create_agent_host_boxes};
use orq_agent_host_index_1::agent_host::boxes::testing::{ReplayPeerExtras, recording_sync, recording_tokens, write_replay_peer};
use orq_agent_host_orchestration_1::agent_host::boxes::mcp_bridge_registry::read_mcp_bridge_entry;
use orq_api_agent_chat_13::api_pkg::agent_chat::{InteractionMode, RuntimeEventType, RuntimeMode};
use orq_boxes_1::boxes::contracts::BoxConnection;
use orq_boxes_client_1::boxes::testing::LocalBoxConnection;
use orq_config_3::config_pkg::box_mcp::with_run_in_box;
use orq_config_3::config_pkg::box_mcp_settings_path;
use orq_html_preview_1::agent_host::adapters::grok::create_grok_adapter;
use rt::fs::{RmOptions, sync};
use rt::path::{dirname, join};
use rt::testing::{TempDir, fixture_path, temp_dir};
use rt::{Env, json};
use serde_json::json;
use std::rc::Rc;

/// Grok in a box: signed in through grok.com's auth provider, its config overlay in the box, host servers bridged (fixture 02 replayed)
#[rt::test]
async fn grok_in_a_box() {
    let home = temp_dir("grok-box-home-");
    write_login_shell(&home);
    let appdir = temp_dir("grok-box-appdir-");
    // The account's own Claude-compat config, which Grok loads its servers from (host copy).
    let claude_json = appdir.join("claude.json");
    let servers = json!({
        "mcpServers": {
            "github": { "command": "gh-mcp", "args": ["${HOME}"], "env": { "GITHUB_TOKEN": "${GITHUB_TOKEN}" } },
            "local-db": { "command": "db-mcp", "args": ["${HOME}"], "env": { "DB_PASSWORD": "db-host-secret" } }
        }
    });
    write_json(&claude_json, &servers);
    // `local-db` is switched to "Run in box".
    let settings = box_mcp_settings_path(&appdir);
    mkdirs(&dirname(&settings));
    write_json(&settings, &with_run_in_box(&json!({}), "grok", "local-db", true));
    let inspect = json!({
        "mcpServers": [
            { "name": "github", "transport": "stdio", "target": "gh-mcp", "source": { "type": "claudeJson", "path": claude_json } },
            { "name": "local-db", "transport": "stdio", "target": "db-mcp", "source": { "type": "claudeJson", "path": claude_json } }
        ]
    });
    let extras = ReplayPeerExtras { inspect: Some(inspect), ..Default::default() };
    let peer = write_replay_peer(&fixture_path("grok/02-prompt-plain-text.ndjson"), extras).unwrap();
    sync::symlink(&peer.bin, &join(&[&home, ".local", "bin", "grok"])).unwrap();

    let connection = box_connection(&home);
    let boxes = create_agent_host_boxes(AgentHostBoxesOptions::new(
        appdir.path(),
        connector(connection.clone()),
        recording_tokens(grant("unused", None)),
        recording_sync(),
        Rc::new(Quiet),
    ));
    let grok_home = appdir.join("grok-home");
    let fake = create_fake_context(|context| {
        context.boxes = Some(boxes);
        let tmp = appdir.join("tmp");
        context.tmp_dir = Rc::new(move || tmp.clone());
        let grok_home = grok_home.clone();
        context.build_env = Rc::new(move |_| {
            let env = [
                ("PATH", "/host/bin"),
                ("HOME", "/var/lib/orquester"),
                ("XAI_API_KEY", "xai-host"),
                ("GITHUB_TOKEN", "ghp_host_secret"),
                ("GROK_HOME", &grok_home),
            ];
            Ok(env.into_iter().map(|(name, value)| (name.to_owned(), value.to_owned())).collect::<Env>())
        });
    });
    let adapter = create_grok_adapter(fake.context.clone()).await.unwrap();
    let events = EventCollector::new(adapter.events(), None);
    let cwd = temp_dir("grok-box-project-");
    adapter
        .start_session(StartSessionInput {
            project_path: Some(cwd.to_string()),
            box_: Some(launch_box(&*connection)),
            ..StartSessionInput::new("t1", cwd.path(), account("acct-7", &grok_home), model("grok-4.6"), RuntimeMode::ApprovalRequired)
        })
        .await
        .unwrap();
    adapter
        .send_turn(SendTurnInput {
            thread_id: "t1".to_owned(),
            input: "Say hi.".to_owned(),
            attachments: vec![],
            model_selection: None,
            interaction_mode: InteractionMode::Default,
            continuation: None,
        })
        .await
        .unwrap();
    events.wait_for_type(RuntimeEventType::TurnCompleted).await.unwrap();

    let received = frames_of(&peer.log_path);
    // `authenticate` with `grok.com` runs the auth provider before `session/new`.
    assert_eq!(methods_of(&received)[..3], ["initialize", "authenticate", "session/new"]);
    assert_eq!(received[1]["params"], json!({ "methodId": "grok.com" }));
    let servers = received[2]["params"]["mcpServers"].as_array().unwrap();
    assert_eq!(servers.len(), 2);
    // The "Run in box" server replaces the box copy's (its env blanked there) with the host's definition: it runs in the box, its secret handed over in
    // `session/new`, never a file.
    assert_eq!(
        servers[1],
        json!({ "name": "local-db", "command": "db-mcp", "args": [home.path()], "env": [{ "name": "DB_PASSWORD", "value": "db-host-secret" }] })
    );
    assert_eq!(servers[0]["name"], "github");
    assert_eq!(servers[0]["command"], "/opt/orq-agent");
    assert_eq!(servers[0]["env"], json!([]));
    let entry = read_mcp_bridge_entry(&appdir, connection.box_id(), servers[0]["args"][1].as_str().unwrap()).await.unwrap();
    // References resolve where the server runs: this one here, the "Run in box" one there.
    assert_eq!(
        json::to_value(&entry.target),
        json!({ "transport": "stdio", "command": "gh-mcp", "args": ["/var/lib/orquester"], "env": { "GITHUB_TOKEN": "ghp_host_secret" } })
    );
    // The overlay the box's Grok reads carries the login command.
    let overlay = sync::read_file_to_string(&join(&[&fake.context.tmp_dir(), "grok-config", "t1", "orquester-grok.toml"])).unwrap();
    assert_matches_re!(
        &overlay,
        r#"\[auth\]\nauth_provider_command = '\/opt\/orq-agent' token grok --account acct-7|auth_provider_command = "'\/opt\/orq-agent' token grok --account acct-7""#
    );
    // This `grok inspect` lists no skills: the composer has none, and the log says why.
    assert!(adapter.session_catalog("t1").await.unwrap().expect("a catalog").skills.is_empty());
    let logs = fake.logs.borrow().clone();
    let unread: Vec<_> = logs.iter().filter(|log| log.message == "grok: could not list the skills").map(|log| log.detail.clone()).collect();
    assert_eq!(unread, [Some(json!({ "error": "grok inspect --json in the box printed no report that reads" }))]);
    adapter.stop_all().await.unwrap();
    sync::rm(&peer.dir, RmOptions::RECURSIVE_FORCE).unwrap();
}

/// A Grok launch in a box whose home `home` is, with a `grok` whose `inspect` runs `inspect` (shell).
async fn inspected_launch(home: &TempDir, inspect: &str) -> (Rc<BoxLaunch>, FakeContext, Rc<LocalBoxConnection>) {
    write_login_shell(home);
    let script = format!("#!/bin/sh\n[ \"$1\" = inspect ] || exit 0\n{inspect}\n");
    write_executable(&join(&[home, ".local", "bin", "grok"]), &script);
    let connection = box_connection(home);
    let fake = create_fake_context(|_| {});
    let logger = fake.context.logger.clone();
    let boxes = create_agent_host_boxes(AgentHostBoxesOptions::new(
        home.path(),
        connector(connection.clone()),
        recording_tokens(grant("unused", None)),
        recording_sync(),
        logger,
    ));
    let grok_home = account("acct-7", &home.join("grok-home"));
    let launch = boxes.launch(BoxLaunchInput::new("t1", BoxLaunchAgent::Grok, launch_box(&*connection), grok_home, home.path())).await.unwrap();
    (launch, fake, connection)
}

/// a bridged Grok server gets the token of its bearer_token_file, in place of any other Authorization
#[rt::test]
async fn a_bridged_grok_server_gets_the_token_of_its_bearer_token_file() {
    let home = temp_dir("grok-box-home-");
    let config = home.join("config.toml");
    home.write("token", " from-file\n");
    home.write(
        "config.toml",
        r#"[mcp_servers.tools]
url = "https://mcp.example.com/mcp"
headers = { authorization = "Bearer stale", X = "1" }
bearer_token_file = "~/token"
[mcp_servers.lost]
url = "http://localhost:7/mcp"
bearer_token_file = "${HOME}/missing"
[mcp_servers.later]
url = "https://later.example.com/mcp"
bearer_token_file = "${HOME}/later"
"#,
    );
    let listed = ["tools", "lost", "later"].map(|name| json!({ "name": name, "source": { "type": "config", "path": config } }));
    let (launch, fake, connection) = inspected_launch(&home, &format!("echo '{}'", json!({ "mcpServers": listed }))).await;
    let input = GrokBoxMcpServersInput {
        launch: launch.clone(),
        env: Env::default(),
        host_env: [("HOME".to_owned(), home.to_string())].into_iter().collect(),
        env_unset: vec![],
        cwd: home.to_string(),
        logger: fake.context.logger.clone(),
    };
    let mut headers = json!({});
    for server in json::to_value(&grok_box_mcp_servers(input).await.unwrap()).as_array().unwrap() {
        let entry = read_mcp_bridge_entry(&home, connection.box_id(), server["args"][1].as_str().unwrap()).await.unwrap();
        let target = json::to_value(&entry.target);
        headers[server["name"].as_str().unwrap()] = json!([target["headers"], target["bearerTokenFile"]]);
    }
    // The bridge reads the file again at each request, so one that holds no token yet is bridged too.
    let expected = json!({
        "tools": [{ "X": "1", "Authorization": "Bearer from-file" }, home.join("token")],
        "lost": [{}, home.join("missing")],
        "later": [{}, home.join("later")]
    });
    assert_eq!(headers, expected);
    let logs = fake.logs.borrow().clone();
    let warnings: Vec<_> = logs.iter().filter(|log| log.level == "warn").map(|log| (log.message.as_str(), log.detail.clone())).collect();
    let missing = |file: &str| Some(json!({ "path": home.join(file), "problem": "ENOENT" }));
    let expected = [
        ("grok: MCP server \"lost\" gets no token from its bearer_token_file", missing("missing")),
        ("grok: MCP server \"later\" gets no token from its bearer_token_file", missing("later")),
    ];
    assert_eq!(warnings, expected);
    launch.close().await;
}

/// a `grok inspect` that fails in the box is logged with how it ended, and no server is bridged
#[rt::test]
async fn a_grok_inspect_that_fails_in_the_box_is_logged() {
    let home = temp_dir("grok-box-home-");
    let (launch, fake, _) = inspected_launch(&home, "echo \"bad config, Bearer abc.def\" >&2\nexit 3").await;
    let logger = fake.context.logger.clone();
    let (env, host_env) = (Env::default(), Env::default());
    let input = GrokBoxMcpServersInput { launch: launch.clone(), env, host_env, env_unset: vec![], cwd: home.to_string(), logger };
    assert_eq!(json::to_value(&grok_box_mcp_servers(input).await.unwrap()), json!([]));
    let logs = fake.logs.borrow().clone();
    let warnings: Vec<_> = logs.iter().filter(|log| log.level == "warn").collect();
    assert_eq!(warnings.len(), 1, "{logs:?}");
    assert!(warnings[0].message.contains("could not list the box's MCP servers"));
    let detail = warnings[0].detail.as_ref().unwrap().as_str().unwrap();
    assert!(detail.contains("grok inspect --json in the box exited with code 3: bad config, Bearer [redacted]"), "{detail}");
    launch.close().await;
}
