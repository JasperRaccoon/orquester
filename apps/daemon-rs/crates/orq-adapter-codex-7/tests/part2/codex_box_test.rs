//! Port of apps/daemon/src/agent-host/boxes/codex-box.test.ts
use crate::support::{account, box_connection, connector, frames_of, launch_box, methods_of, mkdirs, model, write_json, write_login_shell};
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_adapter_codex_6::agent_host::adapters::codex::create_codex_adapter;
use orq_adapter_codex_7::agent_host::adapters::codex::testing::{EventCollector, create_fake_context};
use orq_agent_host_boxes_1::agent_host::adapter::{SendTurnInput, StartSessionInput};
use orq_agent_host_boxes_1::agent_host::adapter_testing::Quiet;
use orq_agent_host_boxes_1::agent_host::boxes::daemon_client::BoxTokenSource;
use orq_agent_host_boxes_1::agent_host::boxes::{AgentHostBoxesOptions, create_agent_host_boxes};
use orq_agent_host_index_1::agent_host::boxes::testing::{ReplayPeerExtras, recording_sync, write_replay_peer};
use orq_agent_host_orchestration_1::agent_host::boxes::mcp_bridge_registry::read_mcp_bridge_entry;
use orq_agent_host_support_1::agent_host::host_protocol::BoxTokenRequest;
use orq_agent_host_support_1::agent_host::store::raw_log::{RawFrameLog, RawLogOptions};
use orq_api_agent_chat_13::api_pkg::agent_chat::{InteractionMode, RuntimeEventType, RuntimeMode};
use orq_boxes_1::boxes::contracts::{AgentTokenGrant, BoxConnection};
use orq_config_3::config_pkg::box_mcp::with_run_in_box;
use orq_config_3::config_pkg::box_mcp_settings_path;
use rt::abort::AbortSignal;
use rt::fs::{RmOptions, sync};
use rt::path::{dirname, join};
use rt::testing::{fixture_path, temp_dir};
use rt::{Deferred, Env, Result, json};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

/// A broker that answers `grants` in turn, and writes down who asked.
struct Broker {
    grants: RefCell<VecDeque<AgentTokenGrant>>,
    asked: RefCell<Vec<String>>,
}
#[async_trait(?Send)]
impl BoxTokenSource for Broker {
    async fn get_token(&self, request: &BoxTokenRequest, _signal: Option<&AbortSignal>) -> Result<AgentTokenGrant> {
        let rejected = request.rejected_access_token.as_deref().unwrap_or("-");
        self.asked.borrow_mut().push(format!("{}:{}:{rejected}", request.agent.as_str(), request.account_id));
        Ok(self.grants.borrow_mut().pop_front().unwrap_or_else(|| workspace_grant("access-n")))
    }
}
fn workspace_grant(access_token: &str) -> AgentTokenGrant {
    let extra = IndexMap::from([("chatgptAccountId".to_owned(), "ws-1".to_owned())]);
    AgentTokenGrant { access_token: access_token.to_owned(), expires_at: None, extra: Some(extra) }
}

/// The peer's answer to the refresh request it raised (its id is 1000).
fn is_refresh_answer(frame: &Value) -> bool {
    frame["id"] == 1000 && frame.get("method").is_none()
}
fn is_method(frame: &Value, method: &str) -> bool {
    frame["method"] == method
}

/// Codex in a box: app-server spawned there, logged in with chatgptAuthTokens, refresh answered by the broker, MCP bridged (fixture 01 replayed)
#[rt::test]
async fn codex_in_a_box() {
    let home = temp_dir("codex-box-home-");
    write_login_shell(&home);
    let appdir = temp_dir("codex-box-appdir-");
    // The box's `codex`: a peer answering every request with fixture 01's recorded frames; the login and the refresh request it raises right after are
    // as recorded live (`{type: "chatgptAuthTokens"}`, then `{reason: "unauthorized", previousAccountId}`).
    let results = IndexMap::from([
        ("account/login/start".to_owned(), json!({ "type": "chatgptAuthTokens" })),
        ("thread/turns/list".to_owned(), json!({ "data": [], "nextCursor": null })),
        // The box's effective config: its copy of the account's `config.toml`, every secret blanked by the sync (boxes/sync/codecs.rs).
        (
            "config/read".to_owned(),
            json!({
                "config": {
                    "mcp_servers": {
                        "github": { "command": "gh-mcp", "args": ["--stdio"], "env": { "GITHUB_TOKEN": "" } },
                        "local-db": { "command": "db-mcp", "args": [], "env": { "DB_PASSWORD": "" }, "env_vars": ["GH_TOKEN"] },
                        "tracker": { "command": "tracker-mcp", "args": [], "env_vars": ["GITHUB_TOKEN"] }
                    }
                },
                "origins": {},
                "layers": null
            }),
        ),
    ]);
    let refresh = json!({ "id": "next", "method": "account/chatgptAuthTokens/refresh", "params": { "reason": "unauthorized", "previousAccountId": "ws-1" } });
    let extras = ReplayPeerExtras {
        version: Some("codex-cli 0.159.0".to_owned()),
        results: Some(results),
        after: Some(IndexMap::from([("account/login/start".to_owned(), vec![refresh])])),
        inspect: None,
    };
    let peer = write_replay_peer(&fixture_path("codex/01-initialize-thread-start-text-turn.ndjson"), extras).unwrap();
    let peer_dir = peer.dir.clone();
    sync::symlink(&peer.bin, &join(&[&home, ".local", "bin", "codex"])).unwrap();

    // The host's `config.toml` (the source of truth) holds the real values; `local-db` is switched to "Run in box".
    let account_home = appdir.join("accounts/codex/acct-1/home");
    appdir.write(
        "accounts/codex/acct-1/home/config.toml",
        "[mcp_servers.github]\ncommand = \"gh-mcp\"\nargs = [\"--stdio\"]\nenv = { GITHUB_TOKEN = \"ghp_host_secret\" }\n\n[mcp_servers.local-db]\ncommand = \"db-mcp\"\nenv = { DB_PASSWORD = \"db-host-secret\" }\nenv_vars = [\"GH_TOKEN\"]\n\n[mcp_servers.tracker]\ncommand = \"tracker-mcp\"\nenv_vars = [\"GITHUB_TOKEN\"]\n",
    );
    let settings = box_mcp_settings_path(&appdir);
    mkdirs(&dirname(&settings));
    write_json(&settings, &with_run_in_box(&json!({}), "codex", "local-db", true));
    let connection = box_connection(&home);
    let broker = Rc::new(Broker { grants: RefCell::new([workspace_grant("access-1"), workspace_grant("access-2")].into()), asked: RefCell::default() });
    let sync_calls = recording_sync();
    let boxes = create_agent_host_boxes(AgentHostBoxesOptions::new(
        appdir.path(),
        connector(connection.clone()),
        broker.clone(),
        sync_calls.clone(),
        Rc::new(Quiet),
    ));
    let mut fake = create_fake_context(|context| {
        context.boxes = Some(boxes);
        let tmp = appdir.join("tmp");
        context.tmp_dir = Rc::new(move || tmp.clone());
        context.build_env = Rc::new(|_| {
            let env = [
                ("PATH", "/host/bin"),
                ("HOME", "/var/lib/orquester"),
                ("OPENAI_API_KEY", "sk-host"),
                ("ORQUESTER_SESSION_ID", "t1"),
                ("GITHUB_TOKEN", "ghp_from_env"),
                ("GH_TOKEN", "gh_from_env"),
            ];
            Ok(env.into_iter().map(|(name, value)| (name.to_owned(), value.to_owned())).collect::<Env>())
        });
    });
    let refresh_sent = Deferred::new();
    let (log_raw_frame, sent) = (fake.context.log_raw_frame.clone(), refresh_sent.clone());
    fake.context.log_raw_frame = Rc::new(move |thread_id, raw| {
        log_raw_frame(thread_id, raw);
        if raw["direction"] == "send" && is_refresh_answer(&raw["frame"]) {
            sent.resolve(());
        }
    });
    let adapter = create_codex_adapter(fake.context.clone()).await.unwrap();
    let events = EventCollector::new(adapter.events(), None);
    let cwd = temp_dir("codex-box-project-");
    adapter
        .start_session(StartSessionInput {
            project_path: Some(cwd.to_string()),
            box_: Some(launch_box(&*connection)),
            ..StartSessionInput::new("t1", cwd.path(), account("acct-1", &account_home), model("gpt-5.5"), RuntimeMode::ApprovalRequired)
        })
        .await
        .unwrap();
    adapter
        .send_turn(SendTurnInput {
            thread_id: "t1".to_owned(),
            input: "What is 17*23? Reply with just the number.".to_owned(),
            attachments: vec![],
            model_selection: None,
            interaction_mode: InteractionMode::Default,
            continuation: None,
        })
        .await
        .unwrap();
    events.wait_for_type(RuntimeEventType::TurnCompleted).await.unwrap();

    let received = frames_of(&peer.log_path);
    assert_eq!(methods_of(&received)[..5], ["initialize", "initialized", "account/login/start", "config/read", "thread/start"]);
    let login = received.iter().find(|frame| is_method(frame, "account/login/start")).unwrap();
    assert_eq!(login["params"], json!({ "type": "chatgptAuthTokens", "accessToken": "access-1", "chatgptAccountId": "ws-1", "chatgptPlanType": null }));
    // The refresh request was answered with the broker's NEXT token, as the binding shapes it.
    refresh_sent.promise().await;
    // The next native reply proves the peer consumed the refresh answer before its log is read.
    adapter.read_thread("t1").await.unwrap();
    let refresh_answer = frames_of(&peer.log_path).into_iter().find(is_refresh_answer).unwrap();
    assert_eq!(refresh_answer["result"], json!({ "accessToken": "access-2", "chatgptAccountId": "ws-1", "chatgptPlanType": null }));
    // Neither brokered token reaches the raw frame log: the login and the refresh answer are logged with their credential replaced.
    let logged: Vec<Value> = fake.raw_frames.borrow().iter().map(|entry| entry.frame.clone()).collect();
    let logged_login = logged.iter().find(|entry| is_method(&entry["frame"], "account/login/start")).unwrap();
    assert_eq!(
        logged_login["frame"]["params"],
        json!({ "type": "chatgptAuthTokens", "accessToken": "[redacted]", "chatgptAccountId": "ws-1", "chatgptPlanType": null })
    );
    let logged_answer = logged.iter().find(|entry| entry["direction"] == "send" && is_refresh_answer(&entry["frame"])).unwrap();
    assert_eq!(logged_answer["frame"]["result"], json!({ "accessToken": "[redacted]", "chatgptAccountId": "ws-1", "chatgptPlanType": null }));
    assert!(!rt::re!("access-[12n]").test(&json::stringify(&logged)));
    // The refresh names the token the app-server was logged in with, so the broker renews it.
    assert_eq!(*broker.asked.borrow(), ["codex:acct-1:-", "codex:acct-1:access-1"]);
    // The user's stdio server is replaced, under its own name, by the bridge; its secret stays here.
    let start = received.iter().find(|frame| is_method(frame, "thread/start")).unwrap();
    let config = &start["params"]["config"];
    let github = &config["mcp_servers.github"];
    assert_eq!(github["command"], "/opt/orq-agent");
    assert_eq!(github["args"][0], "mcp-bridge");
    assert_eq!(github["env"], json!({ "GITHUB_TOKEN": "" }));
    assert!(!json::stringify(start).contains("ghp_host_secret"));
    // Its definition is the HOST's: the box's blanked copy would start it without its secret.
    let entry = read_mcp_bridge_entry(&appdir, connection.box_id(), github["args"][1].as_str().unwrap()).await.unwrap();
    assert_eq!(
        json::to_value(&entry.target),
        json!({ "transport": "stdio", "command": "gh-mcp", "args": ["--stdio"], "env": { "GITHUB_TOKEN": "ghp_host_secret" } })
    );
    // A host definition's variables are the host's, which the box env leaves out.
    let tracker = config["mcp_servers.tracker"]["args"][1].as_str().unwrap();
    let tracker = read_mcp_bridge_entry(&appdir, connection.box_id(), tracker).await.unwrap();
    assert_eq!(
        json::to_value(&tracker.target),
        json!({ "transport": "stdio", "command": "tracker-mcp", "args": [], "env": { "GITHUB_TOKEN": "ghp_from_env" } })
    );
    assert!(!rt::re!("ghp_from_env|gh_from_env").test(&json::stringify(start)));
    // The "Run in box" server keeps running in the box, and reads its variables there; its blanked env value is merged back from the host's definition
    // through the thread's config (stdio), never a box file.
    assert_eq!(config["mcp_servers.local-db"], json!({ "env": { "DB_PASSWORD": "db-host-secret" } }));
    // …and the raw frame log keeps none of it (the session's frames through the real writer).
    let raw_path = appdir.join("raw.ndjson");
    let raw_log = RawFrameLog::new(RawLogOptions { file_path: raw_path.clone(), ..Default::default() });
    for frame in fake.raw_frames.borrow().iter() {
        raw_log.write(&frame.frame);
    }
    raw_log.close();
    let raw_text = sync::read_file_to_string(&raw_path).unwrap();
    assert!(raw_text.contains("mcp_servers.local-db"));
    assert!(!rt::re!("db-host-secret|access-[12n]").test(&raw_text));
    // The launch synced the account home first.
    assert_eq!(sync_calls.calls.borrow()[0].op, "ensureSynced");
    adapter.stop_all().await.unwrap();
    sync::rm(&peer_dir, RmOptions::RECURSIVE_FORCE).unwrap();
}
