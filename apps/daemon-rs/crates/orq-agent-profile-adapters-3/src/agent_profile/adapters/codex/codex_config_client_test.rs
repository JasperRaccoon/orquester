//! Port of apps/daemon/src/agent-profile/adapters/codex/codex-config-client.test.ts
use super::codex_config_methods::{ConfigBatchWrite, ConfigRead, HooksList};
use super::*;
use crate::agent_profile::adapters::codex::test_support::{MockTimers, fake_app_server};
use orq_api_5::api_pkg::AgentProfileErrorCode;
use rt::testing::{TempDir, temp_dir};

struct Fixture {
    dir: TempDir,
    codex_home: String,
    log: String,
    timers: MockTimers,
}

#[derive(Clone, Debug, serde::Deserialize)]
struct Request {
    pid: i64,
    method: String,
}

impl Fixture {
    fn new() -> Self {
        let dir = temp_dir("codex-config-client-");
        dir.write("codex/config.toml", "model = \"gpt-5.5\"\n");
        Self { codex_home: dir.join("codex"), log: dir.join("requests.ndjson"), dir, timers: MockTimers::enable() }
    }

    fn options(&self) -> CodexAppServerClientOptions {
        let fake = fake_app_server(&self.codex_home, self.dir.path(), &self.log);
        CodexAppServerClientOptions { idle_ms: Some(30_000), call_timeout_ms: Some(10_000), ..fake }
    }

    /// One whose app-server never answers `hooks/list`.
    fn hanging(&self) -> Rc<CodexAppServerClient> {
        let mut options = self.options();
        options.extra_env.get_or_insert_default().insert("FAKE_CODEX_HANG".to_owned(), "hooks/list".to_owned());
        CodexAppServerClient::new(options)
    }

    fn requests(&self) -> Vec<Request> {
        let text = rt::fs::sync::read_file_to_string(&self.log).unwrap_or_default();
        text.split('\n').filter(|line| !line.is_empty()).map(|line| json::parse_as(line).unwrap()).collect()
    }

    fn last_pid(&self) -> i64 {
        self.requests().last().unwrap().pid
    }
}

/// `client.call("config/read", params)` with the client's own deadline.
async fn read(client: &CodexAppServerClient) -> CodexConfigReadResult {
    client.call::<ConfigRead>(CodexConfigReadParams::default(), CodexConfigCallOptions::default()).await.unwrap()
}

fn first_layer(read: &CodexConfigReadResult) -> &CodexConfigLayer {
    &read.layers.as_ref().unwrap()[0]
}

#[track_caller]
fn assert_gone(pid: i64) {
    assert_eq!(rt::process::kill(pid, 0).unwrap_err().code(), Some("ESRCH"));
}

fn profile_error(error: &Error) -> &AgentProfileError {
    error.downcast_ref().unwrap_or_else(|| panic!("no AgentProfileError: {error:?}"))
}

/// spawns on demand with CODEX_HOME, handshakes once and reuses the child
#[rt::test(paused)]
async fn spawns_on_demand_handshakes_once_and_reuses_the_child() {
    let t = Fixture::new();
    let client = CodexAppServerClient::new(t.options());
    let params = CodexConfigReadParams { include_layers: Some(true), ..Default::default() };
    let first = client.call::<ConfigRead>(params, CodexConfigCallOptions::default()).await.unwrap();
    assert_eq!(first_layer(&first).name.type_, "user");
    assert_eq!(first_layer(&first).name.file, Some(rt::path::join(&[&t.codex_home, "config.toml"])));
    let pid = t.last_pid();
    read(&client).await;
    assert_eq!(t.last_pid(), pid, "the same app-server serves both calls");
    assert_eq!(t.requests().iter().filter(|request| request.method == "initialize").count(), 1);
    client.close().await.unwrap();
    assert_gone(pid);
}

/// closes after the idle window and respawns on the next call
#[rt::test(paused)]
async fn closes_after_the_idle_window_and_respawns() {
    let t = Fixture::new();
    let client = CodexAppServerClient::new(t.options());
    read(&client).await;
    let pid = t.last_pid();
    t.timers.tick(29_999).await;
    read(&client).await;
    assert_eq!(t.last_pid(), pid, "still inside the idle window");
    t.timers.tick(30_000).await;
    read(&client).await;
    assert_ne!(t.last_pid(), pid, "an idle child is replaced");
    client.close().await.unwrap();
    assert_gone(pid);
}

/// does not close for idleness while a call is pending
#[rt::test(paused)]
async fn does_not_close_for_idleness_while_a_call_is_pending() {
    let t = Fixture::new();
    let client = t.hanging();
    let params = CodexHooksListParams { cwds: Some(vec![t.dir.path().to_owned()]) };
    let pending = client.call::<HooksList>(params, CodexConfigCallOptions { timeout_ms: Some(60_000) });
    read(&client).await;
    let pid = t.last_pid();
    t.timers.tick(30_000).await;
    read(&client).await;
    assert_eq!(t.last_pid(), pid, "pending calls keep their child alive");
    t.timers.tick(30_000).await;
    profile_error(&pending.await.unwrap_err());
    client.close().await.unwrap();
}

/// fails a call that misses its deadline with AGENT_CLI_FAILED and kills the child
#[rt::test(paused)]
async fn a_missed_deadline_fails_the_call_and_kills_the_child() {
    let t = Fixture::new();
    let client = t.hanging();
    read(&client).await;
    let pid = t.last_pid();
    let hung = client.call::<HooksList>(CodexHooksListParams::default(), CodexConfigCallOptions::default());
    t.timers.tick(9_999).await;
    assert!(!hung.is_settled());
    rt::process::kill(pid, 0).unwrap();
    t.timers.tick(1).await;
    let error = hung.await.unwrap_err();
    assert_eq!(profile_error(&error).code, AgentProfileErrorCode::AgentCliFailed);
    assert!(error.message().contains("hooks/list"), "{}", error.message());
    assert_eq!(first_layer(&read(&client).await).name.type_, "user", "the next call starts afresh");
    assert_ne!(t.last_pid(), pid);
    client.close().await.unwrap();
    assert_gone(pid);
}

/// hands an answered error back as CodexRpcError, mapped by toProfileError
#[rt::test(paused)]
async fn an_answered_error_is_a_codex_rpc_error() {
    let t = Fixture::new();
    let client = CodexAppServerClient::new(t.options());
    let write = async |edit: CodexConfigEdit, expected_version: Option<&str>| {
        let expected_version = expected_version.map(str::to_owned);
        let params = CodexConfigBatchWriteParams { edits: vec![edit], expected_version, ..Default::default() };
        client.call::<ConfigBatchWrite>(params, CodexConfigCallOptions::default()).await.unwrap_err()
    };
    let error = write(CodexConfigEdit::replace("model", "x"), Some("sha256:stale")).await;
    assert!(error.is::<CodexRpcError>());
    let mapped = to_profile_error("config/batchWrite", error, &Default::default());
    assert_eq!((profile_error(&mapped).status, profile_error(&mapped).code), (409, AgentProfileErrorCode::ProfileConflict));

    let both = json!({ "url": "https://x.invalid", "command": "y" });
    let invalid = to_profile_error("config/batchWrite", write(CodexConfigEdit::replace("mcp_servers.x", both), None).await, &Default::default());
    assert_eq!(profile_error(&invalid).code, AgentProfileErrorCode::InvalidItem);
    client.close().await.unwrap();
}

/// reports a binary that does not start as AGENT_CLI_FAILED
#[rt::test(paused)]
async fn a_binary_that_does_not_start_is_a_cli_failure() {
    let t = Fixture::new();
    let options = CodexAppServerClientOptions { bin: t.dir.join("no-such-codex"), args: Some(vec!["app-server".to_owned()]), ..t.options() };
    let client = CodexAppServerClient::new(options);
    let error = client.call::<ConfigRead>(CodexConfigReadParams::default(), CodexConfigCallOptions::default()).await.unwrap_err();
    assert_eq!(profile_error(&error).code, AgentProfileErrorCode::AgentCliFailed);
}

/// quotes key path segments the way the config API reads them
#[test]
fn quotes_key_path_segments() {
    assert_eq!(key_path(&["mcp_servers", "jira-cloud"]), "mcp_servers.jira-cloud");
    assert_eq!(key_path(&["plugins", "superpowers@openai-curated", "enabled"]), r#"plugins."superpowers@openai-curated".enabled"#);
    assert_eq!(key_path(&["hooks", "state", "/h/.codex/hooks.json:stop:0:0"]), r#"hooks.state."/h/.codex/hooks.json:stop:0:0""#);
    assert_eq!(key_path(&["a", "q\"b\\"]), r#"a."q\"b\\""#);
}
