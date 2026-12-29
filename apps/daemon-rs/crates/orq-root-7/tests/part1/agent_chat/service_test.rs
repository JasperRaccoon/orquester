//! Port of apps/daemon/src/agent-chat/service.test.ts
//!
//! thread creation: the tab record first, then the host thread, and the launch environment a chat thread gets must be EXACTLY what a
//! terminal launch of the same registry entry gets today. The service runs over a fake host (`chat_fixture`).
use crate::chat_fixture::{Fixture, Options, js, launch, refused, rejects};
use crate::support::{FakeSessions, LOCAL, resolved, server, session};
use async_trait::async_trait;
use fastify::{Fastify, FastifyOptions, Inject};
use orq_agent_chat_1::agent_chat::html_render_publish::PublishHtmlRenderInput;
use orq_agent_chat_2::agent_chat::host_client::HostUnavailableError;
use orq_agent_chat_3::agent_chat::busy_switch::{BusySwitchAccountInput, SwitchState};
use orq_agent_chat_3::agent_chat::chat_sessions::{ChatSessionError, ChatSessionManager, ChatSessionManagerOptions};
use orq_agent_chat_5::agent_chat::service::{ChatLaunchEnv, FORK_CONFIRM_MAX_BACKOFF_MS, FORK_CONFIRM_MAX_REFUSALS, UploadAttachmentQuery};
use orq_agent_host_support_1::agent_host::host_protocol::AGENT_HOST_PROTOCOL_VERSION;
use orq_api_5::api_pkg::{ForkSessionResponse, RegistryEntry, SessionSummary};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AccountCommandBody, ChatBusySwitchState, ChatBusySwitchStep, CommandReceiptResponse, HTML_RENDER_COLUMN_WIDTH, HTML_RENDER_MEASURE_FONTS,
    HTML_RENDER_MEASURE_WIDTHS, HtmlRenderAppearance, HtmlRenderReference, ThreadLineage, html_render_stock_theme, html_render_theme_fragment,
};
use orq_config_3::config_pkg::{SessionRecord, parse_sessions_config};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, HtmlPreview, HtmlPreviewRequest, UploadAttachmentMeta, UploadAttachmentResponse};
use orq_html_preview_1::html_preview::browser::{HtmlCapture, HtmlCaptureInput, HtmlMeasureInput, HtmlSource};
use orq_html_preview_1::html_preview::{HtmlPageRenderer, HtmlPreviewError};
use orq_mcp_6::mcp::daemon_api::{ChatUploads, InjectDaemonApi, InjectDaemonApiOptions};
use orq_root_3::broadcaster::Broadcaster;
use orq_root_5::upload_stream::UploadTooLargeError;
use orq_root_7::daemon_index::{AgentChatRoutes, Services};
use rt::abort::AbortController;
use rt::http::{IncomingMessage, RequestOptions};
use rt::json::{Value, from_value, parse};
use rt::path::join;
use rt::stream::Readable;
use rt::testing::temp_dir;
use rt::url::Url;
use rt::{Deferred, Error, LocalBoxFuture, Promise, Result, fs, promise};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

fn claude() -> Value {
    json!({
        "id": "claude",
        "name": "Claude Code",
        "kind": "agent",
        "bin": ["claude"],
        "resolvedBin": "/usr/bin/claude",
        "enabled": true,
        "installState": "idle",
        // What the registry materialises: the static entry env merged with `<appdir>/daemon/env/claude.env`.
        "env": { "ANTHROPIC_BASE_URL": "http://127.0.0.1:8317", "ORQ_FROM_ENV_FILE": "1" },
        "chat": { "adapter": "claude" }
    })
}
fn opencode() -> Value {
    json!({
        "id": "opencode",
        "name": "OpenCode",
        "kind": "agent",
        "bin": ["opencode"],
        "resolvedBin": "/usr/bin/opencode",
        "enabled": true,
        "installState": "idle",
        // The per-launcher env file `<appdir>/daemon/env/opencode.env`, already merged by the registry: it must reach the host or
        // `OPENCODE_CONFIG_CONTENT` silently falls back to "{}".
        "env": { "OPENCODE_CONFIG_CONTENT": r#"{"provider":{}}"# },
        "chat": { "adapter": "opencode" }
    })
}
fn codex() -> Value {
    json!({
        "id": "codex",
        "name": "Codex",
        "kind": "agent",
        "bin": ["codex"],
        "resolvedBin": "/usr/bin/codex",
        "enabled": true,
        "installState": "idle",
        "env": {},
        "chat": { "adapter": "codex" }
    })
}
/// `entry` with `fields` over it.
fn over(mut entry: Value, fields: Value) -> Value {
    entry.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
    entry
}
/// A host refusal's body.
fn refusal(code: &str, message: &str) -> Value {
    json!({ "error": { "code": code, "message": message } })
}

async fn adopted(entry: Value) -> Fixture {
    Fixture::new(entry, None).await.adopt().await
}

/// the launch env is the registry entry's env UNDER the resolveExtraEnv contributors
#[rt::test]
async fn the_launch_env_is_the_registry_entrys_env_under_the_resolve_extra_env_contributors() {
    // The account + timeout contributors, exactly as they run for a terminal.
    let home = "/var/lib/orquester/daemon/agent-accounts/claude/acc-1/home";
    let env = [("CLAUDE_CONFIG_DIR", home), ("API_TIMEOUT_MS", "600000"), ("ANTHROPIC_BASE_URL", "http://127.0.0.1:9999")];
    let f = Fixture::new(claude(), Some(launch(&env, &["ANTHROPIC_API_KEY"], Some("acc-1")))).await.adopt().await;
    f.chat("claude", json!({ "cwd": "/w/p" }), 0).await.unwrap();
    assert_eq!(f.host.created.borrow().len(), 1);
    let body = f.host.last_created();
    assert_eq!(body["launchEnv"]["ORQ_FROM_ENV_FILE"], "1", "the per-launcher env file reaches the host");
    assert_eq!(body["launchEnv"]["API_TIMEOUT_MS"], "600000");
    // The contributor wins a collision with the entry env, as the terminal wrapper does.
    assert_eq!(body["launchEnv"]["ANTHROPIC_BASE_URL"], "http://127.0.0.1:9999");
    assert_eq!(body["unsetEnv"], json!(["ANTHROPIC_API_KEY"]));
    assert_eq!(body["home"], "account");
    assert_eq!(body["accountId"], "acc-1");
    assert_eq!(body["homePath"], home);
    f.cleanup().await;
}

/// Antigravity only uses the host CLI login and excludes Google credentials from persisted launches
#[rt::test]
async fn antigravity_only_uses_the_host_cli_login_and_excludes_google_credentials_from_persisted_launches() {
    let env = json!({ "GEMINI_HOME": "/alternate", "GEMINI_API_KEY": "ambient", "LANG": "es" });
    let entry = over(opencode(), json!({ "id": "agy", "name": "Antigravity", "chat": { "adapter": "antigravity" }, "env": env }));
    let f = Fixture::new(entry, Some(launch(&[("GOOGLE_APPLICATION_CREDENTIALS", "/alternate/key.json")], &[], None))).await.adopt().await;
    rejects(f.chat("agy", json!({ "accountId": "another" }), 0).await, "CLI login");
    f.chat("agy", json!({}), 0).await.unwrap();
    assert_eq!(f.host.created.borrow().len(), 1);
    let body = f.host.last_created();
    assert_eq!(body["home"], "system");
    assert!(body.get("homePath").is_none());
    assert_eq!(body["launchEnv"], json!({ "LANG": "es" }));
    f.cleanup().await;
}

/// an OpenCode thread carries its per-launcher env file and the PROJECT ROOT
#[rt::test]
async fn an_opencode_thread_carries_its_per_launcher_env_file_and_the_project_root() {
    let f = adopted(opencode()).await;
    f.chat("opencode", json!({ "cwd": "/w/p" }), 0).await.unwrap();
    let body = f.host.last_created();
    assert_eq!(body["launchEnv"]["OPENCODE_CONFIG_CONTENT"], r#"{"provider":{}}"#);
    assert_eq!(body["projectPath"], "/w/p", "the server pool keys on the project root");
    assert_eq!(body["cwd"], "/w/p");
    assert_eq!(body["home"], "system");
    assert!(body.get("homePath").is_none());
    assert!(body.get("serverPool").is_none(), "no keyed server named: the project's global one");
    f.cleanup().await;
}

/// a keyed OpenCode server named by the launch env reaches the host on create, fork and a fork's reconcile
#[rt::test]
async fn a_keyed_opencode_server_named_by_the_launch_env_reaches_the_host_on_create_fork_and_reconcile() {
    let server_pool = json!({ "key": "profile-a", "env": { "XDG_CONFIG_HOME": "/profiles/a/xdg" }, "unsetEnv": ["X"] });
    let mut keyed = launch(&[], &[], None);
    keyed.server_pool = Some(from_value(server_pool.clone()).unwrap());
    let f = Fixture::new(opencode(), Some(keyed)).await.adopt().await;
    let parent = f.chat("opencode", json!({}), 0).await.unwrap();
    let created = f.host.last_created();
    assert_eq!(created["serverPool"], server_pool);
    assert!(created["launchEnv"].get("XDG_CONFIG_HOME").is_none(), "the server's env, never the launcher env");

    f.host.drop_fork_answer.set(true);
    assert!(f.fork(&parent.id, json!({ "commandId": "k", "turnId": "t3", "role": "user" }), 1).await.is_err());
    assert_eq!(f.host.last_fork()["serverPool"], server_pool);
    f.service().reconcile_forks().await;
    let confirm = f.host.last_fork();
    assert_eq!(confirm["confirmOnly"], true);
    assert_eq!(confirm["serverPool"], server_pool);
    f.cleanup().await;
}

/// trust is granted for the validated projectPath, NEVER the request's cwd
///
/// Claude's trust dialog is a security control: an untrusted directory's hooks (arbitrary shell as the daemon user, which holds scoped passwordless
/// sudo) are ignored until it is accepted. A client naming any `cwd` on the box must not be able to enable them, host-wide and permanently, since
/// a system-home grant also applies to every future terminal `claude` tab on that path.
#[rt::test]
async fn trust_is_granted_for_the_validated_project_path_never_the_requests_cwd() {
    let dir = temp_dir("orq-claude-home-");
    let f = Fixture::new(claude(), Some(launch(&[("CLAUDE_CONFIG_DIR", dir.path())], &[], Some("acc-1")))).await.adopt().await;
    let project_path = f.path("ws/proj");
    f.chat("claude", json!({ "projectPath": project_path, "cwd": "/some/other/repo" }), 0).await.unwrap();
    let config = parse(&fs::read_file_to_string(&dir.join(".claude.json")).await.unwrap()).unwrap();
    // An arbitrary cwd is never trusted.
    let trusted: Vec<&String> = config["projects"].as_object().unwrap().keys().collect();
    assert_eq!(trusted, [&project_path]);
    f.cleanup().await;
}

/// a projectPath outside the sandbox grants NO trust, and the launch still works
#[rt::test]
async fn a_project_path_outside_the_sandbox_grants_no_trust_and_the_launch_still_works() {
    let dir = temp_dir("orq-claude-home-");
    let f = Fixture::new(claude(), Some(launch(&[("CLAUDE_CONFIG_DIR", dir.path())], &[], Some("acc-1")))).await.adopt().await;
    f.chat("claude", json!({ "projectPath": "/etc", "cwd": "/etc" }), 0).await.unwrap();
    let missing = fs::read_file_to_string(&dir.join(".claude.json")).await.unwrap_err();
    assert_eq!(missing.code(), Some("ENOENT"));
    assert_eq!(f.host.created.borrow().len(), 1, "home prep never blocks a launch");
    f.cleanup().await;
}

/// a Grok thread no longer touches any home config file
///
/// Regression: the daemon used to write `[features] support_permission` and `auto_update` into `<grokHome>/config.toml`, which on a managed account
/// home is a SYMLINK to the daemon user's own `~/.grok/config.toml`.
#[rt::test]
async fn a_grok_thread_no_longer_touches_any_home_config_file() {
    let grok_home = temp_dir("orq-grok-home-");
    let text = "[compat.claude]\nhooks = false\n";
    let shared = grok_home.write("shared.toml", text);
    fs::symlink(&shared, &grok_home.join("config.toml")).await.unwrap();
    let entry = over(opencode(), json!({ "id": "grok", "name": "Grok", "env": {}, "chat": { "adapter": "grok" } }));
    let f = Fixture::new(entry, Some(launch(&[("GROK_HOME", grok_home.path())], &[], Some("acc-1")))).await.adopt().await;
    let project_path = f.path("ws/proj");
    f.chat("grok", json!({ "projectPath": project_path, "cwd": project_path }), 0).await.unwrap();
    assert_eq!(fs::read_file_to_string(&shared).await.unwrap(), text, "the user's shared grok config is byte-identical");
    assert_eq!(f.host.created.borrow().len(), 1);
    f.cleanup().await;
}

/// the tab record is written FIRST and rolled back when the host refuses
#[rt::test]
async fn the_tab_record_is_written_first_and_rolled_back_when_the_host_refuses() {
    let f = adopted(opencode()).await;
    f.host.refuse.replace(Some((400, refusal("RESUME_UNAVAILABLE", "no resume path for that home"))));
    refused(f.chat("opencode", json!({ "cwd": "/w/p" }), 0).await, "RESUME_UNAVAILABLE");
    assert_eq!(f.host.created.borrow().len(), 1, "the host was asked");
    assert_eq!(f.service().chat.list(None), [], "a tab pointing at no thread is worse than none");
    f.cleanup().await;
}

/// a host that stops answering a create reads as not responding, not as not running
#[rt::test]
async fn a_host_that_stops_answering_a_create_reads_as_not_responding_not_as_not_running() {
    let f = adopted(opencode()).await;
    // Adopted and still healthy to the supervisor, but the request gets no answer.
    f.host.drop_create.set(true);
    let error = refused(f.chat("opencode", json!({ "cwd": "/w/p" }), 0).await, "HOST_UNAVAILABLE");
    assert_eq!(error.message(), "The agent host is not responding. Try again in a moment.");
    assert_eq!(f.service().chat.list(None), [], "the tab is rolled back");
    f.cleanup().await;
}

/// a conversation already open elsewhere is refused with the owning tab's id
#[rt::test]
async fn a_conversation_already_open_elsewhere_is_refused_with_the_owning_tabs_id() {
    let f = adopted(opencode()).await;
    let mut body = refusal("COMMAND_REJECTED", r#"That conversation is already open in "old tab"."#);
    body["error"]["detail"] = json!({ "code": "RESUME_UNAVAILABLE", "ownerThreadId": "owner-tab" });
    f.host.refuse.replace(Some((409, body)));
    let chat = json!({ "modelSelection": { "model": "" }, "resume": { "home": "system", "conversationId": "ses_1" } });
    let error = refused(f.chat("opencode", json!({ "cwd": "/w/p", "chat": chat }), 0).await, "CONVERSATION_ALREADY_OPEN");
    assert_eq!(error.downcast_ref::<ChatSessionError>().unwrap().owner_session_id.as_deref(), Some("owner-tab"));
    assert_eq!(f.service().chat.list(None), [], "the refused tab is rolled back");
    f.cleanup().await;
}

/// an agent row with no chat adapter cannot open a chat tab
#[rt::test]
async fn an_agent_row_with_no_chat_adapter_cannot_open_a_chat_tab() {
    let mut entry = opencode();
    entry.as_object_mut().unwrap().remove("chat");
    let f = adopted(entry).await;
    refused(f.chat("opencode", json!({ "cwd": "/w/p" }), 0).await, "SESSION_UNAVAILABLE");
    assert_eq!(f.host.created.borrow().len(), 0);
    f.cleanup().await;
}

/// a resume id the adapter cannot use is refused at creation, never degraded
#[rt::test]
async fn a_resume_id_the_adapter_cannot_use_is_refused_at_creation_never_degraded() {
    let f = adopted(opencode()).await;
    for conversation_id in [json!("../escape"), json!("-rf"), json!(""), json!("a/../b"), json!(42)] {
        let resume = json!({ "home": "system", "conversationId": conversation_id });
        refused(f.chat("opencode", json!({ "cwd": "/w/p", "resume": resume }), 0).await, "RESUME_UNAVAILABLE");
    }
    assert_eq!(f.host.created.borrow().len(), 0, "an unusable resume never reaches the host");
    f.cleanup().await;
}

/// the fields ride the nested `chat` block the client sends
#[rt::test]
async fn the_creations_fields_ride_the_nested_chat_block_the_client_sends() {
    let f = Fixture::new(claude(), Some(launch(&[("CLAUDE_CONFIG_DIR", "/homes/acc-1")], &[], Some("acc-1")))).await.adopt().await;
    // An empty `model` means "the provider's own default": the launcher had no catalog to pick from. It is never a refusal.
    let resume = json!({ "home": "account", "conversationId": "0199-abc.def/history" });
    let chat = json!({ "modelSelection": { "model": "" }, "runtimeMode": "auto-accept-edits", "resume": resume });
    f.chat("claude", json!({ "cwd": "/w/p", "chat": chat }), 0).await.unwrap();
    let body = f.host.last_created();
    assert_eq!(body["modelSelection"], json!({ "model": "" }));
    assert_eq!(body["runtimeMode"], "auto-accept-edits");
    assert_eq!(body["resume"], resume);
    f.cleanup().await;
}

/// a bad resume in the nested block is refused just as the flat one is
#[rt::test]
async fn a_bad_resume_in_the_nested_block_is_refused_just_as_the_flat_one_is() {
    let f = adopted(opencode()).await;
    let chat = json!({ "modelSelection": { "model": "" }, "resume": { "home": "system", "conversationId": "../x" } });
    refused(f.chat("opencode", json!({ "cwd": "/w/p", "chat": chat }), 0).await, "RESUME_UNAVAILABLE");
    assert_eq!(f.host.created.borrow().len(), 0);
    f.cleanup().await;
}

// --- workflows: the session owner ---

fn workflow_owner() -> Value {
    json!({ "kind": "workflow", "workflowId": "wf-1", "runId": "run-1", "nodeId": "node-1" })
}
/// A chat manager that adopted `records`, as after a restart.
fn reloaded(records: &[SessionRecord]) -> Rc<ChatSessionManager> {
    let manager = ChatSessionManager::new(ChatSessionManagerOptions { request_persist: Rc::new(|| ()) });
    manager.adopt(records);
    manager
}
/// The record of a tab.
fn record(records: &[SessionRecord], id: &str) -> SessionRecord {
    records.iter().find(|record| record.id == id).unwrap().clone()
}

/// a workflow owner rides create → summary → sessions.json → re-adoption after a restart
#[rt::test]
async fn a_workflow_owner_rides_create_summary_sessions_json_and_re_adoption_after_a_restart() {
    let f = adopted(opencode()).await;
    let owner = workflow_owner();
    let summary = f.chat("opencode", json!({ "cwd": "/w/p", "owner": owner }), 0).await.unwrap();
    assert_eq!(js(&summary.owner), owner);
    // A field update replaces the derived fields, never the owner.
    let fields = json!({
        "hasPendingApprovals": true,
        "hasPendingUserInput": false,
        "hasActionableProposedPlan": false,
        "backgroundLiveness": null,
        "latestTurn": null,
        "chatSessionStatus": "ready",
        "goal": null
    });
    let updated = f.service().chat.apply_fields(&summary.id, &from_value(fields).unwrap());
    assert_eq!(js(&updated.unwrap().owner), owner);
    assert!(f.host.last_created().get("owner").is_none(), "the host thread knows nothing of workflows");

    // What the index writes, read back through the tolerant parse a restart uses.
    assert_eq!(js(&f.service().chat.records()[0].owner), owner);
    let again = reloaded(&f.reread());
    assert_eq!(js(&again.get(&summary.id).unwrap().owner), owner);
    assert_eq!(js(&again.records()[0].owner), owner, "a re-write keeps it");
    f.cleanup().await;
}

/// the service refuses a malformed owner before the tab or the thread exists
#[rt::test]
async fn the_service_refuses_a_malformed_owner_before_the_tab_or_the_thread_exists() {
    let f = adopted(opencode()).await;
    let owner = json!({ "kind": "workflow", "workflowId": "", "runId": "r", "nodeId": "n" });
    refused(f.chat("opencode", json!({ "cwd": "/w/p", "owner": owner }), 0).await, "INVALID_OWNER");
    assert_eq!(f.host.created.borrow().len(), 0);
    assert_eq!(f.service().chat.list(None), []);
    f.cleanup().await;
}

// --- switching an existing thread's account ---

/// A `claude` chat tab on `acc-1`, plus a second account it can move to; its id.
async fn switchable() -> (Fixture, String) {
    let f = Fixture::new(claude(), Some(launch(&[("CLAUDE_CONFIG_DIR", "/homes/acc-1")], &[], Some("acc-1")))).await.adopt().await;
    f.set_launch(|account_id| {
        let id = account_id.filter(|id| *id != "system")?;
        Some(launch(&[("CLAUDE_CONFIG_DIR", &format!("/homes/{id}"))], &[], Some(id)))
    });
    f.set_accounts(&[("acc-1", "claude"), ("acc-2", "claude"), ("cod-1", "codex")]);
    let summary = f.chat("claude", json!({ "accountId": "acc-1", "cwd": "/w/p" }), 0).await.unwrap();
    assert_eq!(summary.account_id.as_deref(), Some("acc-1"));
    (f, summary.id)
}
async fn switch(f: &Fixture, id: &str, command_id: &str, account_id: &str) -> Result<CommandReceiptResponse> {
    let input = AccountCommandBody { command_id: command_id.into(), account_id: account_id.into(), while_busy: false };
    f.service().switch_account(id, input).await
}
/// The account on the tab's record.
fn account(f: &Fixture, id: &str) -> Option<String> {
    f.service().chat.get(id).unwrap().account_id
}

/// a switch recomputes the launch env, calls the host, THEN moves the tab record
#[rt::test]
async fn a_switch_recomputes_the_launch_env_calls_the_host_then_moves_the_tab_record() {
    let (f, id) = switchable().await;
    assert_eq!(account(&f, &id).as_deref(), Some("acc-1"));

    let receipt = switch(&f, &id, "c1", "acc-2").await.unwrap();
    assert_eq!(js(&receipt), json!({ "seq": 42 }));
    assert_eq!(f.host.identities.borrow().len(), 1);
    let (thread_id, body) = f.host.identities.borrow()[0].clone();
    assert_eq!(thread_id, id);
    assert_eq!(body["commandId"], "c1");
    assert_eq!(body["accountId"], "acc-2");
    assert_eq!(body["home"], "account");
    assert_eq!(body["homePath"], "/homes/acc-2", "the adapter's own home variable decides");
    assert_eq!(body["launchEnv"]["ORQ_FROM_ENV_FILE"], "1", "the per-launcher env file is recomposed too, exactly as at create");
    assert_eq!(account(&f, &id).as_deref(), Some("acc-2"));
    f.cleanup().await;
}

/// a switch carries the recomposed serverPool: the host replaces launch.json's with it
#[rt::test]
async fn a_switch_carries_the_recomposed_server_pool() {
    let (f, id) = switchable().await;
    let server_pool = json!({ "key": "keyed", "env": { "A": "1" } });
    let pool = server_pool.clone();
    f.set_launch(move |account_id| {
        let id = account_id.unwrap();
        let mut launch = launch(&[("CLAUDE_CONFIG_DIR", &format!("/homes/{id}"))], &[], Some(id));
        launch.server_pool = Some(from_value(pool.clone()).unwrap());
        Some(launch)
    });
    switch(&f, &id, "c1", "acc-2").await.unwrap();
    assert_eq!(f.host.identities.borrow()[0].1["serverPool"], server_pool);
    f.cleanup().await;
}

/// switching to System clears the account and never falls back to the family default
#[rt::test]
async fn switching_to_system_clears_the_account_and_never_falls_back_to_the_family_default() {
    let (f, id) = switchable().await;
    switch(&f, &id, "c1", "system").await.unwrap();
    let body = f.host.identities.borrow()[0].1.clone();
    assert_eq!(body["accountId"], "");
    assert_eq!(body["home"], "system");
    assert!(body.get("homePath").is_none());
    assert_eq!(account(&f, &id), None);
    f.cleanup().await;
}

/// a busy switch's own step asks the host to lift its goal refusals; the ordinary switch never does
#[rt::test]
async fn a_busy_switchs_own_step_asks_the_host_to_lift_its_goal_refusals_the_ordinary_switch_never_does() {
    let (f, id) = switchable().await;
    switch(&f, &id, "c1", "acc-2").await.unwrap();
    let step = BusySwitchAccountInput { command_id: "c2".into(), account_id: "acc-1".into(), busy_switch: true };
    f.service().switch_account_now(&id, step).await.unwrap();
    let asked: Vec<Option<Value>> = f.host.identities.borrow().iter().map(|(_, body)| body.get("busySwitch").cloned()).collect();
    assert_eq!(asked, [None, Some(json!(true))]);
    f.cleanup().await;
}

/// while a busy switch stands on the tab, another account switch is refused before it reaches the host
#[rt::test]
async fn while_a_busy_switch_stands_on_the_tab_another_account_switch_is_refused_before_it_reaches_the_host() {
    let (f, id) = switchable().await;
    let state = ChatBusySwitchState {
        command_id: "sw-1".into(),
        from_account_id: "acc-1".into(),
        to_account_id: "acc-2".into(),
        started_at: rt::date::now_iso(),
        step: ChatBusySwitchStep::Settling,
        goal: None,
    };
    f.service().chat.set_account_switch(&id, Some(SwitchState { state, nonce: None }));
    refused(switch(&f, &id, "c1", "acc-2").await, "COMMAND_REJECTED");
    assert_eq!(f.host.identities.borrow().len(), 0);
    f.cleanup().await;
}

/// an account of another family is refused rather than silently degraded to System
///
/// The launch env of a wrong-family id is `None`, which would launch the SYSTEM identity while the tab claimed the account.
#[rt::test]
async fn an_account_of_another_family_is_refused_rather_than_silently_degraded_to_system() {
    let (f, id) = switchable().await;
    refused(switch(&f, &id, "c1", "cod-1").await, "INVALID_COMMAND");
    assert_eq!(f.host.identities.borrow().len(), 0, "nothing reached the host");
    assert_eq!(account(&f, &id).as_deref(), Some("acc-1"));
    f.cleanup().await;
}

/// a create naming an account that is gone or of another family is refused, never run as the System login
#[rt::test]
async fn a_create_naming_an_account_that_is_gone_or_of_another_family_is_refused_never_run_as_the_system_login() {
    let (f, _) = switchable().await;
    // What `AgentAccountsService::resolve_launch_env` answers for either.
    f.set_launch(|_| None);
    for account_id in ["gone", "cod-1"] {
        let refusal = refused(f.chat("claude", json!({ "accountId": account_id }), 1).await, "INVALID_COMMAND");
        assert_eq!(refusal.message(), "That account cannot run \"Claude Code\".");
    }
    assert_eq!(f.host.created.borrow().len(), 1, "only the fixture's own chat reached the host");
    assert_eq!(f.service().chat.list(None).len(), 1, "no tab is left");
    f.cleanup().await;
}

/// an OpenCode thread cannot switch accounts
#[rt::test]
async fn an_opencode_thread_cannot_switch_accounts() {
    let f = adopted(opencode()).await;
    let summary = f.chat("opencode", json!({ "cwd": "/w/p" }), 0).await.unwrap();
    refused(switch(&f, &summary.id, "c1", "system").await, "INVALID_COMMAND");
    assert_eq!(f.host.identities.borrow().len(), 0);
    f.cleanup().await;
}

/// a host refusal leaves the tab record exactly as it was
#[rt::test]
async fn a_host_refusal_leaves_the_tab_record_exactly_as_it_was() {
    let (f, id) = switchable().await;
    f.host.refuse_identity.replace(Some((409, refusal("COMMAND_REJECTED", "Wait for the turn to finish."))));
    refused(switch(&f, &id, "c1", "acc-2").await, "COMMAND_REJECTED");
    assert_eq!(account(&f, &id).as_deref(), Some("acc-1"));
    f.cleanup().await;
}

/// a switch on an unknown tab is THREAD_NOT_FOUND and a blank commandId is invalid
#[rt::test]
async fn a_switch_on_an_unknown_tab_is_thread_not_found_and_a_blank_command_id_is_invalid() {
    let (f, id) = switchable().await;
    refused(switch(&f, "nope", "c1", "acc-2").await, "THREAD_NOT_FOUND");
    refused(switch(&f, &id, "  ", "acc-2").await, "INVALID_COMMAND");
    refused(switch(&f, &id, "c1", "").await, "INVALID_COMMAND");
    assert_eq!(f.host.identities.borrow().len(), 0);
    f.cleanup().await;
}

// the daemon is the one process that knows an install just happened.
//
// The incident: `claude` was updated from Settings → Agents (2.1.278 → 2.1.280, which resolves the `opus` alias to a different model) and a chat
// opened afterwards still offered the old alias, because the host's snapshot was the one probed under the old binary and nothing told it the CLI
// had changed.

/// The Claude entry as the registry announces it, with `fields` over it.
fn claude_now(fields: Value) -> RegistryEntry {
    from_value(over(claude(), fields)).unwrap()
}

/// an install/update asks the host to re-probe the provider that entry maps to
#[rt::test]
async fn an_install_or_update_asks_the_host_to_re_probe_the_provider_that_entry_maps_to() {
    let f = adopted(claude()).await;
    let changed = f.broadcasts.once("agent.providers.changed");
    f.service().on_registry_entry_changed(&claude_now(json!({ "installState": "installing" })));
    f.service().on_registry_entry_changed(&claude_now(json!({ "installState": "idle" })));
    changed.await;
    assert_eq!(*f.host.refreshes.borrow(), ["claude"]);
    f.cleanup().await;
}

/// a CLI version change asks the host to refresh its provider catalog
#[rt::test]
async fn a_cli_version_change_asks_the_host_to_refresh_its_provider_catalog() {
    let f = adopted(claude()).await;
    f.service().on_registry_entry_changed(&claude_now(json!({ "version": "2.1.278" })));
    let changed = f.broadcasts.once("agent.providers.changed");
    f.service().on_registry_entry_changed(&claude_now(json!({ "version": "2.1.280" })));
    changed.await;
    assert_eq!(*f.host.refreshes.borrow(), ["claude"]);
    f.cleanup().await;
}

// Agent goals: a deploy's drain blocked by a continuing goal asks the host to hold it between two turns. The supervisor decides WHEN (every
// blocked evaluation); the service owns the hop: route, body, deadline, and reading another process's answer field-wise.

/// A host a deploy has made stale (another protocol version), busy with one turn.
fn stale_busy_host() -> Value {
    json!({ "protocolVersion": AGENT_HOST_PROTOCOL_VERSION + 1, "activeTurnThreadIds": ["thread-G"], "backgroundWorkThreadIds": [] })
}
/// Resolves once the host answered its first `POST /goals/hold`.
async fn goal_hold(f: &Fixture) {
    if f.host.hold_requests.borrow().is_empty() {
        f.host.requests.once("/goals/hold").await;
    }
}

/// agent goals: a blocked deploy drain posts the goal hold, with authentication
#[rt::test]
async fn a_blocked_deploy_drain_posts_the_goal_hold_with_authentication() {
    let f = Fixture::with(claude(), None, Options { health: Some(stale_busy_host()), ..Options::default() }).await.adopt().await;
    goal_hold(&f).await;
    {
        let requests = f.host.hold_requests.borrow();
        assert_eq!(requests[0].body, "{}");
        assert_eq!(requests[0].content_type.as_deref(), Some("application/json"));
        assert_eq!(requests[0].authorization.as_deref(), Some("Bearer test-token"));
    }
    f.cleanup().await;
}

/// Lets what is ready run, sockets included.
async fn turn_of_the_loop() {
    for _ in 0..16 {
        tokio::task::yield_now().await;
    }
}
/// `t.mock.timers.tick(ms)` of the native health interval, which leaves `Date.now()` alone.
async fn tick(ms: u64) {
    tokio::time::pause();
    tokio::time::advance(Duration::from_millis(ms)).await;
    tokio::time::resume();
}

/// a host from before the hold: the snapshot read, the session stop and the hand-over reach the host as sent
#[rt::test]
async fn a_host_from_before_the_hold_is_read_its_goal_session_stopped_and_handed_over() {
    let options = Options {
        health: Some(stale_busy_host()),
        hold_answer: Some((404, json!({ "error": { "code": "THREAD_NOT_FOUND" } }))),
        ..Options::default()
    };
    let f = Fixture::with(claude(), None, options).await.adopt().await;
    goal_hold(&f).await;
    // Drain the response's I/O before advancing the health interval.
    turn_of_the_loop().await;
    // A Codex goal loop whose next turn has just begun, as the host answers `GET /threads/:id/thread`: another version's snapshot, read field-wise.
    let at = |ms: i64| rt::date::iso(rt::date::now() - ms);
    let turns = json!([
        { "turnId": "t1", "state": "completed", "startedAt": at(60_000), "completedAt": at(1_050) },
        { "turnId": "t2", "state": "running", "startedAt": at(1_000) }
    ]);
    let head = json!({ "adapter": "codex", "session": { "status": "running", "activeTurnId": "t2" } });
    let thread = json!({ "head": head, "turns": turns, "pending": { "approvals": [], "userInputs": [] } });
    f.host.snapshots.borrow_mut().insert("thread-G".into(), (200, json!({ "kind": "snapshot", "thread": thread })));
    let stopped = f.host.requests.once("/threads/thread-G/session/stop");
    tick(15_000).await;
    stopped.await;
    assert_eq!(f.host.session_stops.borrow().len(), 1, "the goal's session was stopped");
    let (thread_id, body) = f.host.session_stops.borrow()[0].clone();
    assert_eq!(thread_id, "thread-G");
    assert!(!body["commandId"].as_str().unwrap().is_empty());
    // The replacement answers on the socket (the same fake, now current): adopted, it is handed the stopped session.
    f.host.health.replace(json!({
        "protocolVersion": AGENT_HOST_PROTOCOL_VERSION,
        "hostInstanceId": "host-2",
        "activeTurnThreadIds": [],
        "backgroundWorkThreadIds": []
    }));
    f.host.resume_answer.replace((200, json!({ "threadIds": ["thread-G", 7] })));
    turn_of_the_loop().await;
    let resumed = f.host.requests.once("/goals/resume-sessions");
    tick(15_000).await;
    resumed.await;
    assert_eq!(*f.host.resume_requests.borrow(), [json!({ "threadIds": ["thread-G"] })]);
    f.cleanup().await;
}

// after an OpenCode config write the daemon asks the host to recycle OpenCode's idle servers. Fire-and-forget: whatever the
// host answers (counts, the route-miss 404 of a host from before the route, a refusal, a torn connection) the call settles without failing, and a
// daemon with no host sends nothing.

/// server recycling: the OpenCode recycle reaches the host, and no answer makes it throw
#[rt::test]
async fn the_opencode_recycle_reaches_the_host_and_no_answer_makes_it_fail() {
    let f = adopted(opencode()).await;
    let answers = [
        Some((200, json!({ "recycled": 2, "deferred": 1 }))),
        // The generic route-miss 404 of a host that predates the route.
        Some((404, refusal("THREAD_NOT_FOUND", "No route for POST /opencode/recycle-idle."))),
        Some((503, refusal("HOST_UNAVAILABLE", "stopping"))),
        Some((200, json!("not an object"))),
        None,
    ];
    for (index, answer) in answers.into_iter().enumerate() {
        f.host.recycle_answer.replace(answer);
        f.service().recycle_idle_open_code_servers(None).await;
        assert_eq!(f.host.recycles.borrow().len(), index + 1);
    }
    // Narrowed to one keyed pool, or not: the body says which.
    f.host.recycle_answer.replace(Some((200, json!({ "recycled": 1, "deferred": 0 }))));
    f.service().recycle_idle_open_code_servers(Some("profile-a")).await;
    assert_eq!(*f.host.recycles.borrow().last().unwrap(), json!({ "poolKey": "profile-a" }));
    assert_eq!(f.host.recycles.borrow()[0], json!({}));
    f.cleanup().await;

    // No host adopted: nothing is sent, and nothing fails.
    let down = Fixture::new(opencode(), None).await;
    down.service().recycle_idle_open_code_servers(None).await;
    assert_eq!(down.host.recycles.borrow().len(), 0);
    down.cleanup().await;
}

// chat attachment uploads. An `error` event nobody listens for ends the process, so "this is not a crash" is asserted by watching for one,
// never by hoping.

/// Counts the errors nobody handled until it is dropped.
struct Crashes(Rc<RefCell<Vec<String>>>, rt::events::Subscription);
impl Crashes {
    fn watch() -> Self {
        let seen: Rc<RefCell<Vec<String>>> = Rc::default();
        let uncaught = seen.clone();
        Self(seen, rt::tick::on_uncaught(move |error| uncaught.borrow_mut().push(error.message().to_owned())))
    }
    fn none(&self) {
        assert_eq!(*self.0.borrow(), Vec::<String>::new(), "no stream error reaches the event loop");
    }
}
impl Drop for Crashes {
    fn drop(&mut self) {
        self.1.off();
    }
}

fn notes(name: Option<&str>, r#type: Option<&str>) -> UploadAttachmentQuery {
    UploadAttachmentQuery { name: name.map(str::to_owned), r#type: r#type.map(str::to_owned) }
}
/// The upload to `thread-1`, already under way.
fn upload(f: &Fixture, query: UploadAttachmentQuery, source: &Readable) -> Promise<Result<UploadAttachmentResponse>> {
    let (service, source) = (f.service(), source.clone());
    rt::spawn(async move { service.upload_attachment("thread-1", query, source).await })
}

/// a body that fails mid-upload fails the upload, never the daemon
#[rt::test]
async fn a_body_that_fails_mid_upload_fails_the_upload_never_the_daemon() {
    let f = Fixture::new(claude(), Some(launch(&[], &[], None))).await.adopt().await;
    let crashes = Crashes::watch();
    // What the MCP hands over for a `{path}` attachment is a file stream, and a file read can fail partway: EIO, a file truncated or unlinked under it.
    let source = Readable::manual();
    source.push("the first bytes are on their way");
    let uploaded = upload(&f, notes(Some("notes.txt"), Some("text/plain")), &source);
    let failing = source.clone();
    source.once_data_fn(move |_| failing.destroy_with(Error::new("EIO: i/o error, read").with_code("EIO")));
    let error = uploaded.await.unwrap_err();
    crashes.none();
    assert!(error.is::<HostUnavailableError>(), "the upload is refused, got {error:?}");
    assert!(error.message().contains("EIO"), "{error:?}");
    f.cleanup().await;
}

/// an upload refused before it was sent leaves a failing body nothing to crash on
#[rt::test]
async fn an_upload_refused_before_it_was_sent_leaves_a_failing_body_nothing_to_crash_on() {
    // No host adopted yet: the host client refuses without ever reading the body.
    let f = Fixture::new(claude(), Some(launch(&[], &[], None))).await;
    let crashes = Crashes::watch();
    let source = Readable::manual();
    source.push("bytes");
    let error = upload(&f, notes(Some("notes.txt"), None), &source).await.unwrap_err();
    assert!(error.is::<HostUnavailableError>(), "{error:?}");
    // The route has answered 503 and the client goes away: the request it streamed from fails after the fact.
    source.destroy_with(Error::new("aborted"));
    turn_of_the_loop().await;
    crashes.none();
    f.cleanup().await;
}

// The daemon's cap is the one upload failure that is the CALLER's, not the host's. The host client reports it as HOST_UNAVAILABLE like everything
// else, so `upload_attachment` hands it on typed, and both of its callers (the daemon's upload route and the MCP seam) answer 413 UPLOAD_TOO_LARGE
// rather than telling the client to retry a host that is fine. The fixture host answers only once the body is in, as the real one does, so a body
// one byte over the public 500 MiB cap trips while the host client still waits for headers.
fn oversized_upload() -> Readable {
    Readable::from_chunks((0..500).map(|_| vec![0u8; 1024 * 1024]).chain([vec![0u8]]))
}

type UploadStub = Rc<dyn Fn(Readable) -> LocalBoxFuture<'static, Result<UploadAttachmentResponse>>>;
/// An agent chat of one operation: no chat proxy routes, only the upload route is under test.
struct Uploads(UploadStub);
#[async_trait(?Send)]
impl ChatUploads for Uploads {
    async fn upload_attachment(self: Rc<Self>, _: &str, _: UploadAttachmentQuery, body: Readable) -> Result<UploadAttachmentResponse> {
        (self.0)(body).await
    }
    async fn publish_html_render(self: Rc<Self>, _: PublishHtmlRenderInput) -> Result<HtmlRenderReference> {
        unreachable!("no page is published here")
    }
    async fn preview_html_render(self: Rc<Self>, _: HtmlPreviewRequest) -> Result<HtmlPreview> {
        unreachable!("no page is previewed here")
    }
}
impl AgentChatRoutes for Uploads {}

/// The daemon's own upload route over partial services. `thread-1` is the one chat tab it knows.
fn chat_upload_route(appdir: &str, agent_chat: Rc<dyn AgentChatRoutes>) -> Fastify {
    let sessions = FakeSessions { rows: vec![session(json!({ "id": "thread-1", "kind": "agent-chat" }))], ..FakeSessions::default() };
    let services = Services { sessions: Some(Rc::new(sessions)), agent_chat: Some(agent_chat), ..Services::default() };
    server(resolved(&join(&[appdir, "daemon"]), &join(&[appdir, "ws"])), services, LOCAL)
}
const CHAT_UPLOAD: &str = "/api/sessions/thread-1/upload?name=notes.txt";
/// A small chat upload for `thread-1`, well under every cap.
fn chat_upload() -> Inject {
    Inject::post(CHAT_UPLOAD).header("content-type", "application/octet-stream").payload(b"bytes".to_vec())
}

/// the upload route answers a cap refusal the host client wrapped 413 too, and any other host failure 503
#[rt::test]
async fn the_upload_route_answers_a_wrapped_cap_refusal_413_too_and_any_other_host_failure_503() {
    let appdir = temp_dir("orq-chat-upload-route-");
    let cap: Error = UploadTooLargeError::new().into();
    let mut answers = Vec::new();
    for failure in [HostUnavailableError::with_cause(cap.message(), cap.clone()), HostUnavailableError::new("connect ENOENT agent-host.sock")] {
        let failure: Error = failure.into();
        let app = chat_upload_route(
            appdir.path(),
            Rc::new(Uploads(Rc::new(move |_| {
                let failure = failure.clone();
                Box::pin(async move { Err(failure) })
            }))),
        );
        let res = app.inject(chat_upload()).await.unwrap();
        answers.push((res.status_code, res.json().unwrap()["code"].clone()));
        app.close().await.unwrap();
    }
    assert_eq!(answers, [(413, json!("UPLOAD_TOO_LARGE")), (503, json!("HOST_UNAVAILABLE"))]);
}

// The route relays the host's own answer to a chat upload. The host may refuse before it has read the whole body, and then the rest of it is still
// on the wire: every refusal that leaves the body unread closes the socket, so nothing drains it.

/// a host that refuses an upload before reading it is relayed as is, and the connection closes
#[rt::test]
async fn a_host_that_refuses_an_upload_before_reading_it_is_relayed_as_is_and_the_connection_closes() {
    let f = Fixture::new(claude(), Some(launch(&[], &[], None))).await.adopt().await;
    let refusal = refusal("INVALID_COMMAND", "`name` is required.");
    f.host.refuse_upload.replace(Some((400, refusal.clone())));
    let app = chat_upload_route(f.appdir(), f.service());
    let res = app.inject(chat_upload()).await.unwrap();
    assert_eq!(res.status_code, 400);
    // The host's own `{error}` envelope, which the chat transport reads: relayed as is, never reshaped into `{code, message}`.
    assert_eq!(res.json().unwrap(), refusal);
    assert_eq!(res.header("connection"), Some("close"), "a refusal that may leave the body on the wire closes the socket");
    app.close().await.unwrap();
    f.cleanup().await;
}

/// an upload the host takes is relayed without closing the connection
#[rt::test]
async fn an_upload_the_host_takes_is_relayed_without_closing_the_connection() {
    let f = Fixture::new(claude(), Some(launch(&[], &[], None))).await.adopt().await;
    let app = chat_upload_route(f.appdir(), f.service());
    let res = app.inject(chat_upload()).await.unwrap();
    assert_eq!(res.status_code, 200);
    assert_ne!(res.header("connection"), Some("close"), "the host read the whole body before answering 2xx");
    app.close().await.unwrap();
    f.cleanup().await;
}

/// a host refusal keeps the client connection open once all upload bytes are off the wire
///
/// `inject` cannot leave a body on the wire, so the route tests above only prove the wiring; the real route here proves the complete-wire boundary.
#[rt::test]
async fn a_host_refusal_keeps_the_client_connection_open_once_all_upload_bytes_are_off_the_wire() {
    let dir = temp_dir("orq-upload-complete-");
    let socket_path = dir.join("upload.sock");
    let arrived = Deferred::new();
    let headers_in = arrived.clone();
    let refuse: UploadStub = Rc::new(move |body| {
        headers_in.resolve(());
        Box::pin(async move {
            // The upstream can refuse after the body arrived but before the daemon consumes it. Complete wire input alone makes keep-alive safe.
            let complete = Deferred::new();
            let (buffered, all_in) = (body.clone(), complete.clone());
            let check = move || {
                if buffered.readable_length() == 10 {
                    all_in.resolve(());
                }
            };
            let readable = body.on_readable(check.clone());
            check();
            complete.promise().await;
            readable.off();
            assert!(!body.readable_ended());
            Ok(UploadAttachmentResponse { status: 400, value: json!({ "error": { "code": "INVALID_COMMAND" } }) })
        })
    });
    let app = chat_upload_route(dir.path(), Rc::new(Uploads(refuse)));
    app.listen(socket_path.as_str()).await.unwrap();
    let client = rt::http::request(RequestOptions {
        socket_path: Some(socket_path),
        method: Some("POST".into()),
        path: Some(CHAT_UPLOAD.into()),
        headers: [("content-type", "application/octet-stream"), ("content-length", "10"), ("connection", "keep-alive")].into(),
        ..RequestOptions::default()
    })
    .unwrap();
    let answered = client.response();
    client.write("12345");
    arrived.promise().await;
    client.end_with("67890");
    let response = answered.await.unwrap();
    assert_eq!(response.status_code(), 400);
    assert_ne!(response.header("connection").as_deref(), Some("close"));
    response.collect_text().await.unwrap();
    client.destroy();
    app.close().await.unwrap();
}

/// a host that refuses while the upload is still arriving has the daemon's request to it torn down
///
/// If the host answers ≥ 400 while the body is still arriving, nothing else ever ends the daemon's request to it: `counting_limit` forwards only an
/// error, the route's request is no longer aborted once its reply has gone out, and the host runs with no keep-alive or request timeout. Left open,
/// it holds one daemon↔host socket pair until the host restarts.
#[rt::test]
async fn a_host_that_refuses_while_the_upload_is_still_arriving_has_the_daemons_request_to_it_torn_down() {
    let f = Fixture::new(claude(), Some(launch(&[], &[], None))).await.adopt().await;
    // The real host's answer to an upload with no `name`, before it reads a byte.
    let refusal = refusal("INVALID_COMMAND", "`name` is required.");
    f.host.refuse_upload.replace(Some((400, refusal.clone())));
    // Watched from the moment the upload reaches the host, so the close cannot slip by. Only the daemon can close this connection: the fake host
    // never times it out.
    let closed = Deferred::new();
    let gone = closed.clone();
    f.host.on_upload.replace(Some(Rc::new(move |req| {
        let gone = gone.clone();
        req.socket().unwrap().once_close(move || {
            gone.resolve(());
        });
    })));
    // The first bytes are sent, and the rest never comes: the client has gone.
    let source = Readable::manual();
    source.push("the first bytes");
    let answer = upload(&f, notes(None, None), &source).await.unwrap();
    assert_eq!(answer, UploadAttachmentResponse { status: 400, value: refusal }, "the refusal is relayed as is");
    closed.promise().await;
    assert_eq!(source.readable_flowing(), Some(false), "nothing reads the source any more");
    assert!(!source.destroyed(), "the source is still its owner's to end");
    f.cleanup().await;
}

/// The text of a request's body, once it ended.
fn text_of(req: &IncomingMessage) -> Promise<String> {
    let received = Deferred::new();
    let (text, ended) = (Rc::new(RefCell::new(String::new())), received.clone());
    let chunks = text.clone();
    req.on_data(move |chunk| chunks.borrow_mut().push_str(std::str::from_utf8(chunk).unwrap()));
    req.once_end(move || {
        ended.resolve(text.take());
    });
    received.promise()
}

/// a fully consumed upload preserves the host answer and all body bytes
#[rt::test]
async fn a_fully_consumed_upload_preserves_the_host_answer_and_all_body_bytes() {
    // The real host's answer when its store refuses the file it stat'd.
    let refusal = refusal("COMMAND_REJECTED", "agent-chat: attachment is 10 bytes, over the 4-byte limit");
    for (status, value) in [(200, json!({})), (500, refusal)] {
        let f = Fixture::new(claude(), Some(launch(&[], &[], None))).await.adopt().await;
        if status >= 400 {
            f.host.refuse_upload_after_body.replace(Some((status, value.clone())));
        }
        let received: Rc<RefCell<Option<Promise<String>>>> = Rc::default();
        let bodies = received.clone();
        f.host.on_upload.replace(Some(Rc::new(move |req| {
            bodies.replace(Some(text_of(req)));
        })));
        let answer = upload(&f, notes(Some("notes.txt"), None), &Readable::from_chunks(["every byte"])).await.unwrap();
        assert_eq!(answer, UploadAttachmentResponse { status, value }, "{status}: the host's answer is relayed");
        let received = received.take().unwrap().await;
        assert_eq!(received, "every byte", "{status}: the host read the whole body before answering");
        f.cleanup().await;
    }
}

/// an over-cap chat upload answers 413 UPLOAD_TOO_LARGE through the MCP seam too, and ends its owned stream
#[rt::test]
async fn an_over_cap_chat_upload_answers_413_through_the_mcp_seam_too_and_ends_its_owned_stream() {
    let f = Fixture::new(claude(), Some(launch(&[], &[], None))).await.adopt().await;
    let app = Fastify::new(FastifyOptions::default());
    let seam = InjectDaemonApi::new(InjectDaemonApiOptions {
        agent_chat: Some(f.service()),
        ..InjectDaemonApiOptions::new(&app, Rc::new(Broadcaster::new()), f.appdir(), f.appdir())
    });
    let bytes = oversized_upload();
    let meta = UploadAttachmentMeta { name: "big.bin".into(), r#type: None };
    let response = seam.upload_attachment("thread-1", meta, bytes.clone()).await.unwrap();
    assert_eq!(response.status, 413);
    assert_eq!(response.value["code"], "UPLOAD_TOO_LARGE");
    assert!(bytes.destroyed(), "the seam still ends the stream it owns");
    app.close().await.unwrap();
    f.cleanup().await;
}

const PAGE_ID: &str = "thread-1-0f8fad5b-d9cb-469f-a165-70867728950e-html";
/// The host answers an upload with the stored `AttachmentRef`, as the real one.
fn stores_pages(f: &Fixture) {
    let stored = json!({ "type": "file", "id": PAGE_ID, "name": "Chart.html", "sizeBytes": 1 });
    f.host.refuse_upload_after_body.replace(Some((200, stored)));
}
fn page(html: &str, title: &str) -> PublishHtmlRenderInput {
    PublishHtmlRenderInput {
        thread_id: "thread-1".into(),
        html: html.into(),
        title: title.into(),
        height: 300.0,
        measure: None,
        signal: None,
    }
}
fn chart(heights: Option<Vec<(i64, i64)>>) -> HtmlRenderReference {
    HtmlRenderReference { attachment_id: PAGE_ID.into(), title: "Chart".into(), height: 300, heights }
}

/// publishHtmlRender stores the prepared page through the host's upload and answers its reference
#[rt::test]
async fn publish_html_render_stores_the_prepared_page_through_the_hosts_upload_and_answers_its_reference() {
    let f = Fixture::new(claude(), Some(launch(&[], &[], None))).await.adopt().await;
    stores_pages(&f);
    let uploads: Rc<RefCell<Vec<(String, Promise<String>)>>> = Rc::default();
    let seen = uploads.clone();
    f.host.on_upload.replace(Some(Rc::new(move |req| seen.borrow_mut().push((req.url(), text_of(req))))));
    let reference = f.service().publish_html_render(page("<p>chart</p>", "Chart")).await.unwrap();
    assert_eq!(reference, chart(None));
    assert_eq!(uploads.borrow().len(), 1);
    let (url, body) = uploads.borrow()[0].clone();
    let query = Url::parse_with_base(&url, "http://host").unwrap().search_params();
    assert_eq!(query.get("name").as_deref(), Some("Chart.html"));
    assert_eq!(query.get("type").as_deref(), Some("text/html"));
    let stored = body.await;
    assert!(stored.contains(r#"<style id="orq-theme">"#) && stored.ends_with("<p>chart</p>"), "{stored}");

    // A host refusal is a store failure the tool can report.
    f.host.refuse_upload_after_body.replace(Some((500, refusal("COMMAND_REJECTED", "disk full"))));
    rejects(f.service().publish_html_render(page("<p>x</p>", "T")).await, "disk full");
    f.cleanup().await;
}

// --- Thread lineage ---

type Accounts = Rc<RefCell<Vec<Option<String>>>>;
/// From now on `f` launches with `launched`; the accounts asked for.
fn seen_accounts(f: &Fixture, launched: Option<ChatLaunchEnv>) -> Accounts {
    let seen: Accounts = Rc::default();
    let asked = seen.clone();
    f.set_launch(move |account_id| {
        asked.borrow_mut().push(account_id.map(str::to_owned));
        launched.clone()
    });
    seen
}
/// A Claude chat in `/w/p`, first in its order.
async fn parent_chat(f: &Fixture) -> SessionSummary {
    f.chat("claude", json!({}), 0).await.unwrap()
}
fn acc_1(unset: &[&str]) -> Option<ChatLaunchEnv> {
    Some(launch(&[("CLAUDE_CONFIG_DIR", "/homes/acc-1")], unset, Some("acc-1")))
}
fn lineage(fields: Value) -> ThreadLineage {
    from_value(fields).unwrap()
}
/// The lineage of a tab's record.
fn lineage_of(f: &Fixture, id: &str) -> ThreadLineage {
    f.service().chat.get(id).unwrap().lineage.unwrap()
}

/// a fork opens in the parent's project under the parent's account, pinned
#[rt::test]
async fn a_fork_opens_in_the_parents_project_under_the_parents_account_pinned() {
    let f = Fixture::new(claude(), acc_1(&["ANTHROPIC_API_KEY"])).await.adopt().await;
    let parent = f.chat("claude", json!({ "cwd": "/w/p/sub", "title": "Plan" }), 0).await.unwrap();
    let seen = seen_accounts(&f, acc_1(&["ANTHROPIC_API_KEY"]));
    let result = f.fork(&parent.id, json!({ "messageId": "msg-7" }), 3).await.unwrap();
    assert_eq!(*seen.borrow(), [Some("acc-1".to_owned())], "the parent's account, never the family default");
    assert_eq!(f.host.forks.borrow().len(), 1);
    let (parent_id, body) = f.host.forks.borrow()[0].clone();
    assert_eq!(parent_id, parent.id);
    assert_eq!(body["threadId"], result.session.id);
    assert_eq!(body["fork"], json!({ "messageId": "msg-7" }));
    assert_eq!(body["projectPath"], "/w/p");
    assert_eq!(body["cwd"], "/w/p/sub");
    assert_eq!(body["homePath"], "/homes/acc-1");
    assert!(body.get("modelSelection").is_none(), "the host takes the parent's model");
    assert_eq!(result.session.title, "Plan (fork)");
    assert_eq!(result.session.order, 3);
    assert_eq!(js(&result.strategy), "native");
    assert_eq!(js(&result.session.lineage.unwrap().forked_from), json!({ "messageId": "msg-7", "turnId": "t1" }));
    assert_eq!(lineage_of(&f, &result.session.id), result.lineage);
    f.cleanup().await;
}

/// a system-identity parent's fork stays on the system identity
#[rt::test]
async fn a_system_identity_parents_fork_stays_on_the_system_identity() {
    let f = adopted(claude()).await;
    let seen = seen_accounts(&f, None);
    let parent = parent_chat(&f).await;
    seen.borrow_mut().clear();
    f.fork(&parent.id, json!({}), 1).await.unwrap();
    assert_eq!(*seen.borrow(), [Some("system".to_owned())]);
    assert_eq!(f.host.fork_body(0)["home"], "system");
    f.cleanup().await;
}

/// a fork refuses a parent whose account is gone, and rolls its tab back on a host refusal
#[rt::test]
async fn a_fork_refuses_a_parent_whose_account_is_gone_and_rolls_its_tab_back_on_a_host_refusal() {
    let f = Fixture::new(claude(), acc_1(&[])).await.adopt().await;
    let parent = parent_chat(&f).await;
    f.set_launch(|_| None);
    rejects(f.fork(&parent.id, json!({}), 1).await, "no longer available");
    assert_eq!(f.host.forks.borrow().len(), 0, "refused before the host is asked");

    f.set_launch(|_| acc_1(&[]));
    f.host.fork_answer.replace(Some((409, refusal("COMMAND_REJECTED", "That reply is still being written."))));
    refused(f.fork(&parent.id, json!({ "messageId": "m" }), 1).await, "COMMAND_REJECTED");
    assert_eq!(f.service().chat.list(Some("/w/p")).len(), 1, "the fork's tab is rolled back");

    f.host.fork_answer.replace(Some((404, refusal("THREAD_NOT_FOUND", "No route for POST /threads/x/fork."))));
    rejects(f.fork(&parent.id, json!({}), 1).await, "updated agent host");
    rejects(f.fork(&parent.id, json!({ "role": "system" }), 1).await, "role must be");
    rejects(f.fork("nope", json!({}), 1).await, "No chat session");
    f.cleanup().await;
}

// --- "Continue in another agent" ---

/// A Claude chat of `acc-1` titled "Plan" beside Codex; the parent, and the working trees read.
async fn continuation(capabilities: Value) -> (Fixture, SessionSummary, Rc<RefCell<Vec<String>>>) {
    let git_reads: Rc<RefCell<Vec<String>>> = Rc::default();
    let reads = git_reads.clone();
    let options = Options {
        health: Some(json!({ "capabilities": capabilities })),
        extra_entries: vec![codex(), over(codex(), json!({ "id": "off", "name": "Off", "enabled": false }))],
        git_status_short: Some(Rc::new(move |path| {
            reads.borrow_mut().push(path);
            Box::pin(async { Ok(" M src/app.ts".into()) })
        })),
        ..Options::default()
    };
    let f = Fixture::with(claude(), acc_1(&[]), options).await.adopt().await;
    f.set_launch(|account_id| match account_id {
        None => Some(launch(&[("CODEX_HOME", "/homes/cod-default")], &[], Some("cod-default"))),
        Some("system") => None,
        Some(id) => Some(launch(&[("CLAUDE_CONFIG_DIR", &format!("/homes/{id}"))], &[], Some(id))),
    });
    f.set_accounts(&[("acc-1", "claude"), ("acc-2", "claude"), ("cod-1", "codex"), ("cod-default", "codex")]);
    let parent = f.chat("claude", json!({ "accountId": "acc-1", "cwd": "/w/p", "title": "Plan" }), 0).await.unwrap();
    (f, parent, git_reads)
}
fn cross_agent_host() -> Value {
    json!({ "sessionProfiles": 1, "crossAgentFork": 1 })
}
fn codex_model() -> Value {
    json!({ "model": "gpt-5-codex", "options": [{ "id": "effort", "value": "high" }] })
}

/// a fork continued in another agent runs on that agent, account and model, with a transcript handoff
#[rt::test]
async fn a_fork_continued_in_another_agent_runs_on_that_agent_account_and_model_with_a_transcript_handoff() {
    let (f, parent, git_reads) = continuation(cross_agent_host()).await;
    let handoff = json!({ "carried": 23, "total": 41, "bytes": 59_000 });
    let forked_from = json!({ "messageId": "msg-7", "turnId": "t1" });
    let made = json!({
        "parentThreadId": parent.id,
        "relation": "fork",
        "forkedFrom": forked_from,
        "createdAt": "c",
        "sourceAgent": "claude",
        "sourceModel": "opus"
    });
    let answer = json!({ "head": { "id": "x" }, "strategy": "transcript", "lineage": made, "handoff": handoff });
    f.host.fork_answer.replace(Some((200, answer)));
    let request = json!({ "messageId": "msg-7", "refId": "codex", "accountId": "cod-1", "modelSelection": codex_model() });
    let result = f.fork(&parent.id, request, 3).await.unwrap();
    let body = f.host.fork_body(0);
    assert_eq!(body["refId"], "codex");
    assert_eq!(body["accountId"], "cod-1");
    assert_eq!(body["home"], "account");
    assert_eq!(body["modelSelection"], codex_model());
    assert_eq!(body["continuation"], json!({ "gitStatus": " M src/app.ts" }), "the working tree rides along");
    assert_eq!(*git_reads.borrow(), ["/w/p"]);
    assert_eq!(body["fork"], json!({ "messageId": "msg-7" }));
    assert_eq!(js(&result.strategy), "transcript");
    assert_eq!(js(&result.handoff), handoff);
    assert_eq!(result.session.ref_id, "codex");
    assert_eq!(result.session.account_id.as_deref(), Some("cod-1"));
    assert_eq!(result.session.title, "Plan (in Codex)");
    assert_eq!(js(&result.lineage.relation), "fork");
    assert_eq!(result.lineage.source_agent.as_deref(), Some("claude"), "lineage records the source agent");
    assert_eq!(lineage_of(&f, &result.session.id), result.lineage);

    // Another agent with no account named: that agent's default account.
    let by_default = f.fork(&parent.id, json!({ "refId": "codex", "modelSelection": codex_model() }), 4).await.unwrap();
    assert_eq!(f.host.fork_body(1)["accountId"], "cod-default");
    assert_eq!(by_default.session.account_id.as_deref(), Some("cod-default"));
    f.cleanup().await;
}

/// the same agent under another account continues by transcript; same agent and account stays an ordinary fork
#[rt::test]
async fn the_same_agent_under_another_account_continues_by_transcript_same_agent_and_account_stays_an_ordinary_fork() {
    let (f, parent, git_reads) = continuation(cross_agent_host()).await;
    f.fork(&parent.id, json!({ "accountId": "acc-2" }), 1).await.unwrap();
    let body = f.host.fork_body(0);
    assert_eq!(body["refId"], "claude");
    assert_eq!(body["accountId"], "acc-2");
    assert_eq!(body["continuation"], json!({ "gitStatus": " M src/app.ts" }));
    assert!(body.get("modelSelection").is_none(), "the same agent keeps the parent's model");

    // Naming the parent's own account, or a model alone, is today's fork: native, no handoff.
    f.fork(&parent.id, json!({ "accountId": "acc-1" }), 2).await.unwrap();
    f.fork(&parent.id, json!({ "modelSelection": { "model": "claude-sonnet" } }), 3).await.unwrap();
    let (by_account, by_model) = (f.host.fork_body(1), f.host.fork_body(2));
    assert!(by_account.get("continuation").is_none());
    assert!(by_model.get("continuation").is_none());
    assert_eq!(by_model["modelSelection"], json!({ "model": "claude-sonnet" }));
    assert_eq!(by_model["accountId"], "acc-1");
    assert_eq!(git_reads.borrow().len(), 1, "only a continuation reads the working tree");
    f.cleanup().await;
}

/// a continuation is validated before anything is created
#[rt::test]
async fn a_continuation_is_validated_before_anything_is_created() {
    let (f, parent, _) = continuation(cross_agent_host()).await;
    for (request, says) in [
        (json!({ "refId": "codex" }), "modelSelection is required"),
        (json!({ "refId": "nope", "modelSelection": codex_model() }), "not available to continue in"),
        (json!({ "refId": "off", "modelSelection": codex_model() }), "not available to continue in"),
        // An account of another family.
        (json!({ "refId": "codex", "accountId": "acc-2", "modelSelection": codex_model() }), r#"cannot run "Codex""#),
        (json!({ "refId": "codex", "modelSelection": { "model": "" } }), "modelSelection must name a model"),
        (json!({ "refId": "codex", "modelSelection": { "model": "m", "options": [{ "id": "x", "value": 3 }] } }), "modelSelection"),
    ] {
        let error = refused(f.fork(&parent.id, request, 1).await, "INVALID_COMMAND");
        assert!(error.message().contains(says), "{error:?}");
    }
    assert_eq!(f.host.forks.borrow().len(), 0, "the host was never asked");
    assert_eq!(f.service().chat.list(Some("/w/p")).len(), 1, "no tab was left behind");
    f.cleanup().await;
}

/// a host without cross-agent forks refuses a continuation, never forks it natively
#[rt::test]
async fn a_host_without_cross_agent_forks_refuses_a_continuation_never_forks_it_natively() {
    let (f, parent, _) = continuation(json!({ "sessionProfiles": 1 })).await;
    let error = refused(f.fork(&parent.id, json!({ "refId": "codex", "modelSelection": codex_model() }), 1).await, "COMMAND_REJECTED");
    assert!(error.message().contains("updated agent host"), "{error:?}");
    rejects(f.fork(&parent.id, json!({ "accountId": "acc-2" }), 1).await, "updated agent host");
    assert_eq!(f.host.forks.borrow().len(), 0);
    // An ordinary fork still goes.
    assert_eq!(js(&f.fork(&parent.id, json!({}), 1).await.unwrap().strategy), "native");
    f.cleanup().await;
}

/// a fork key aimed at another agent is another fork: COMMAND_ID_CONFLICT
#[rt::test]
async fn a_fork_key_aimed_at_another_agent_is_another_fork_command_id_conflict() {
    let (f, parent, _) = continuation(cross_agent_host()).await;
    let request = json!({ "commandId": "k", "messageId": "m", "refId": "codex", "modelSelection": codex_model() });
    let first = f.fork(&parent.id, request.clone(), 1).await.unwrap();
    let again = f.fork(&parent.id, request, 1).await.unwrap();
    assert_eq!(again.session.id, first.session.id, "a repeat is the same fork");
    refused(f.fork(&parent.id, json!({ "commandId": "k", "messageId": "m" }), 2).await, "COMMAND_ID_CONFLICT");
    f.cleanup().await;
}

/// The `chat` block of a chat opened from another.
fn linked(parent_id: &str, relation: &str, agent_created: bool) -> Value {
    let mut lineage = json!({ "parentThreadId": parent_id, "relation": relation });
    if agent_created {
        lineage["agentCreated"] = json!(true);
    }
    json!({ "modelSelection": { "model": "" }, "lineage": lineage })
}

/// a delegate or opened chat names a parent in any project; any other relation is refused
#[rt::test]
async fn a_delegate_or_opened_chat_names_a_parent_in_any_project_any_other_relation_is_refused() {
    let f = adopted(claude()).await;
    let parent = parent_chat(&f).await;
    let delegate = linked(&parent.id, "delegate", false);
    let child = f.chat("claude", json!({ "chat": delegate }), 1).await.unwrap().lineage.unwrap();
    assert_eq!(child.parent_thread_id, parent.id);
    assert_eq!(js(&child.relation), "delegate");
    assert_eq!(f.host.last_created()["lineage"]["relation"], "delegate", "the host records it too");
    // Unified MCP: create_session opens chats in any project.
    let elsewhere = f.chat("claude", json!({ "projectPath": "/w/other", "chat": delegate }), 2).await.unwrap();
    assert_eq!(elsewhere.project_path, "/w/other");
    assert_eq!(elsewhere.lineage.unwrap().parent_thread_id, parent.id);
    rejects(f.chat("claude", json!({ "chat": linked(&parent.id, "fork", false) }), 2).await, r#"relation "delegate""#);
    f.cleanup().await;
}

/// a fork's commandId makes it idempotent: a double submit, or a repeat after a restart, is one tab
#[rt::test]
async fn a_forks_command_id_makes_it_idempotent() {
    let f = adopted(claude()).await;
    let parent = parent_chat(&f).await;
    let click = |f: &Fixture| {
        let (service, id) = (f.service(), parent.id.clone());
        rt::spawn(async move { service.fork_session(&id, json!({ "commandId": "click-1" }), 1).await })
    };
    let landed: Vec<ForkSessionResponse> = promise::all([click(&f), click(&f)]).await.unwrap();
    assert_eq!(landed[0].session.id, landed[1].session.id);
    assert_eq!(f.host.forks.borrow().len(), 1, "the in-flight repeat shares the first answer");
    // After the first landed (a restart forgot it): the same tab, the host asked again for its answer.
    let again = f.fork(&parent.id, json!({ "commandId": "click-1" }), 2).await.unwrap();
    assert_eq!(again.session.id, landed[0].session.id);
    assert_eq!(f.service().chat.list(Some("/w/p")).len(), 2, "parent + one fork");
    assert_eq!(f.host.last_fork()["threadId"], landed[0].session.id);
    // Another key is another fork.
    let other = f.fork(&parent.id, json!({ "commandId": "click-2" }), 3).await.unwrap();
    assert_ne!(other.session.id, landed[0].session.id);
    f.cleanup().await;
}

/// a delegate's lineage records its delegation depth, a fork carries its parent's, and closing the middle keeps it
#[rt::test]
async fn a_delegates_lineage_records_its_depth_a_fork_carries_its_parents_and_closing_the_middle_keeps_it() {
    let f = adopted(claude()).await;
    let top = parent_chat(&f).await;
    let delegate = async |parent_id: &str, order| f.chat("claude", json!({ "chat": linked(parent_id, "delegate", false) }), order).await.unwrap();
    let depth = |chat: &SessionSummary| chat.lineage.as_ref().unwrap().delegation_depth;
    let d1 = delegate(&top.id, 1).await;
    assert_eq!(depth(&d1), Some(1));
    let d2 = delegate(&d1.id, 2).await;
    assert_eq!(depth(&d2), Some(2));
    assert_eq!(f.host.last_created()["lineage"]["delegationDepth"], 2, "the host records it too");
    assert_eq!(top.lineage, None);
    // A fork of a depth-1 task carries depth 1 (its relation is fork); a fork of a top thread none.
    let fork = f.fork(&d1.id, json!({}), 3).await.unwrap();
    assert_eq!(fork.lineage.delegation_depth, Some(1));
    assert_eq!(depth(&fork.session), Some(1));
    assert_eq!(f.fork(&top.id, json!({}), 4).await.unwrap().lineage.delegation_depth, None);
    // The middle thread closes: its children keep their depth, and a new one under d2 is 3.
    f.service().chat.close(&d1.id);
    assert_eq!(f.service().delegation_depth_of(d2.lineage.as_ref()), 2);
    assert_eq!(depth(&delegate(&d2.id, 5).await), Some(3));
    f.cleanup().await;
}

/// opened and delegate links: agentCreated is stamped as given, and only agent-made links deepen delegationDepth
#[rt::test]
async fn agent_created_is_stamped_as_given_and_only_agent_made_links_deepen_the_delegation_depth() {
    let f = adopted(claude()).await;
    let top = parent_chat(&f).await;
    let open = async |parent_id: &str, relation: &str, agent_created: bool, order| {
        let request = json!({ "projectPath": "/w/q", "chat": linked(parent_id, relation, agent_created) });
        let chat = f.chat("claude", request, order).await.unwrap();
        (chat.id, chat.lineage.unwrap())
    };
    let (_, by_user) = open(&top.id, "opened", false, 1).await;
    assert_eq!(js(&by_user.relation), "opened");
    assert!(!by_user.agent_created, "an opened chat the user (or an external client) made is nobody's child");
    assert_eq!(by_user.delegation_depth, Some(0), "recorded even at 0");
    let (agents_chat, by_agent) = open(&top.id, "opened", true, 2).await;
    assert!(by_agent.agent_created);
    assert_eq!(by_agent.delegation_depth, Some(1));
    let recorded = f.host.last_created()["lineage"].clone();
    assert_eq!(recorded["agentCreated"], true, "the host records it too");
    assert_eq!(recorded["relation"], "opened");
    let (_, task) = open(&agents_chat, "delegate", true, 3).await;
    assert_eq!(task.delegation_depth, Some(2), "an agent's opened chat delegating: two links");
    // Kept on the tab record.
    assert!(lineage_of(&f, &agents_chat).agent_created);
    // A record from before the recorded depth is counted by the same rule.
    let gone = |relation: &str| json!({ "parentThreadId": "gone", "relation": relation, "createdAt": "" });
    for (record, depth) in [(gone("opened"), 0), (over(gone("opened"), json!({ "agentCreated": true })), 1), (gone("delegate"), 1)] {
        assert_eq!(f.service().delegation_depth_of(Some(&lineage(record))), depth);
    }
    f.cleanup().await;
}

/// a fork records agentCreated only when the (gated) request carries it, and keeps it on a keyed repeat
#[rt::test]
async fn a_fork_records_agent_created_only_when_the_request_carries_it_and_keeps_it_on_a_keyed_repeat() {
    let f = adopted(claude()).await;
    let parent = parent_chat(&f).await;
    let by_agent = f.fork(&parent.id, json!({ "commandId": "a", "agentCreated": true }), 1).await.unwrap();
    assert!(by_agent.lineage.agent_created);
    assert!(by_agent.session.lineage.unwrap().agent_created);
    assert_eq!(js(&by_agent.lineage.relation), "fork");
    let repeat = f.fork(&parent.id, json!({ "commandId": "a" }), 1).await.unwrap();
    assert!(repeat.lineage.agent_created, "the first answer's record stands");
    let by_user = f.fork(&parent.id, json!({}), 2).await.unwrap();
    assert!(!by_user.lineage.agent_created, "a GUI fork is nobody's child");
    f.cleanup().await;
}

/// workflowOwned is stamped at creation from a workflow-owned creator (or a marked one), through delegate, opened and fork, and survives the creator closing
#[rt::test]
async fn workflow_owned_is_stamped_from_a_workflow_owned_creator_and_survives_the_creator_closing() {
    let f = adopted(opencode()).await;
    let owned = f.chat("opencode", json!({ "cwd": "/w/p", "owner": workflow_owner() }), 0).await.unwrap();
    let free = f.chat("opencode", json!({ "cwd": "/w/p" }), 1).await.unwrap();
    let child = async |parent_id: &str, relation: &str, order| {
        let chat = f.chat("opencode", json!({ "chat": linked(parent_id, relation, true) }), order).await.unwrap();
        (chat.id, chat.lineage.unwrap().workflow_owned)
    };
    let (delegate, marked) = child(&owned.id, "delegate", 2).await;
    assert!(marked, "the creator is owned by a workflow");
    let (grandchild, marked) = child(&delegate, "opened", 3).await;
    assert!(marked, "a descendant of an owned chat inherits it");
    let fork = f.fork(&delegate, json!({}), 4).await.unwrap();
    assert!(fork.lineage.workflow_owned, "a fork of an owned descendant too (the daemon's stamp, not the host's)");
    assert!(fork.session.lineage.unwrap().workflow_owned);
    assert!(!child(&free.id, "opened", 5).await.1, "a free creator stamps nothing");
    assert!(!f.fork(&free.id, json!({}), 6).await.unwrap().lineage.workflow_owned);

    // The owned chat and its delegate close: the marked chat still makes owned children, and the marker rides sessions.json through a restart.
    f.service().chat.close(&owned.id);
    f.service().chat.close(&delegate);
    assert!(child(&grandchild, "delegate", 7).await.1, "the marker alone proves it");
    let again = reloaded(&f.reread());
    assert!(again.get(&grandchild).unwrap().lineage.unwrap().workflow_owned);
    assert!(again.get(&fork.session.id).unwrap().lineage.unwrap().workflow_owned);
    f.cleanup().await;
}

/// a delegate's project is compared resolved, and the child groups under the parent's spelling
#[rt::test]
async fn a_delegates_project_is_compared_resolved_and_the_child_groups_under_the_parents_spelling() {
    let f = adopted(claude()).await;
    let project_path = f.path("ws/proj");
    fs::mkdir(&project_path, fs::MkdirOptions::RECURSIVE).await.unwrap();
    let parent = f.chat("claude", json!({ "projectPath": project_path }), 0).await.unwrap();
    let spelled = format!("{}/ws/./proj/", f.appdir());
    let child = f.chat("claude", json!({ "projectPath": spelled, "chat": linked(&parent.id, "delegate", false) }), 1).await.unwrap();
    assert_eq!(child.project_path, parent.project_path);
    assert_eq!(js(&child.lineage.unwrap().relation), "delegate");
    f.cleanup().await;
}

fn keyed(message_id: &str) -> Value {
    json!({ "commandId": "k", "messageId": message_id })
}

/// a reused fork commandId with another fork point, or after its fork was closed, is COMMAND_ID_CONFLICT
#[rt::test]
async fn a_reused_fork_command_id_with_another_fork_point_or_after_its_fork_was_closed_is_a_conflict() {
    let f = adopted(claude()).await;
    let parent = parent_chat(&f).await;
    let first = f.fork(&parent.id, keyed("msg-1"), 1).await.unwrap().session.id;
    refused(f.fork(&parent.id, keyed("msg-2"), 2).await, "COMMAND_ID_CONFLICT");
    refused(f.fork(&parent.id, json!({ "commandId": "k" }), 2).await, "COMMAND_ID_CONFLICT");
    assert_eq!(f.host.forks.borrow().len(), 1, "nothing reached the host");

    // After a restart forgot the key, the tab's own fork point still tells them apart.
    f.restart().await;
    refused(f.fork(&parent.id, keyed("msg-2"), 2).await, "COMMAND_ID_CONFLICT");
    assert_eq!(f.fork(&parent.id, keyed("msg-1"), 2).await.unwrap().session.id, first);

    // The user closes the fork: its key never brings it (or a stand-in) back.
    f.service().chat.close(&first);
    refused(f.fork(&parent.id, keyed("msg-1"), 2).await, "COMMAND_ID_CONFLICT");
    assert!(!f.service().chat.has(&first));
    f.cleanup().await;
}

/// Whether the host still owes `id` a delete.
fn delete_pending(f: &Fixture, id: &str) -> bool {
    f.service().chat.pending_thread_deletes().iter().any(|pending| pending == id)
}

/// a fork the host refused rolls its tab back without a host delete, so the same key forks again
#[rt::test]
async fn a_fork_the_host_refused_rolls_its_tab_back_without_a_host_delete_so_the_same_key_forks_again() {
    let f = adopted(claude()).await;
    let parent = parent_chat(&f).await;
    f.host.fork_answer.replace(Some((409, refusal("COMMAND_REJECTED", "That reply is still being written."))));
    rejects(f.fork(&parent.id, keyed("m"), 1).await, "still being written");
    let id = f.host.fork_id(0);
    assert!(!f.service().chat.has(&id), "the tab is rolled back");
    assert!(!delete_pending(&f, &id), "nothing to delete on the host");
    // The turn finished: the same key (a route caller's retry) now forks, no COMMAND_ID_CONFLICT.
    f.host.fork_answer.replace(None);
    assert_eq!(f.fork(&parent.id, keyed("m"), 1).await.unwrap().session.id, id);
    f.cleanup().await;
}

/// a fork whose answer was lost keeps its tab, and the same key's retry converges on it
#[rt::test]
async fn a_fork_whose_answer_was_lost_keeps_its_tab_and_the_same_keys_retry_converges_on_it() {
    let f = adopted(claude()).await;
    let parent = parent_chat(&f).await;
    f.host.drop_fork_answer.set(true);
    refused(f.fork(&parent.id, keyed("m"), 1).await, "HOST_UNAVAILABLE");
    let id = f.host.fork_id(0);
    assert!(f.service().chat.has(&id), "the host may hold the child: the tab stays");
    assert!(!delete_pending(&f, &id), "no delete that could kill it later");
    // The retry (MCP's HOST_UNAVAILABLE re-post): the host answers for the child it has.
    let again = f.fork(&parent.id, keyed("m"), 1).await.unwrap();
    assert_eq!(again.session.id, id);
    assert_eq!(f.host.forks.borrow().iter().map(|(_, body)| body["threadId"].clone()).collect::<Vec<_>>(), [id.as_str(), id.as_str()]);
    let tabs = f.service().chat.list(Some("/w/p"));
    assert_eq!(tabs.iter().filter(|tab| tab.id == id).count(), 1, "one live tab");

    // Without a key nothing can retry: a lost answer takes the tab down everywhere.
    f.host.drop_fork_answer.set(true);
    assert!(f.fork(&parent.id, json!({ "messageId": "m" }), 2).await.is_err());
    let unkeyed = f.host.last_fork()["threadId"].as_str().unwrap().to_owned();
    assert!(!f.service().chat.has(&unkeyed));
    assert!(delete_pending(&f, &unkeyed));
    f.cleanup().await;
}

/// a 200 fork answer without the child's head is an unknown outcome, never a refusal
#[rt::test]
async fn a_200_fork_answer_without_the_childs_head_is_an_unknown_outcome_never_a_refusal() {
    let f = adopted(claude()).await;
    let parent = parent_chat(&f).await;
    f.host.fork_answer.replace(Some((200, json!({}))));
    // Keyed: the host may hold the child, so the tab stays for the retry to converge on.
    refused(f.fork(&parent.id, keyed("m"), 1).await, "HOST_UNAVAILABLE");
    let id = f.host.fork_id(0);
    assert!(f.service().chat.has(&id));
    assert!(!delete_pending(&f, &id));
    assert_eq!(f.service().chat.unconfirmed_forks(), [id]);
    // Unkeyed: nothing can retry, so the tab goes and the host's child is deleted with it.
    refused(f.fork(&parent.id, json!({ "messageId": "m" }), 2).await, "HOST_UNAVAILABLE");
    let unkeyed = f.host.last_fork()["threadId"].as_str().unwrap().to_owned();
    assert!(!f.service().chat.has(&unkeyed));
    assert!(delete_pending(&f, &unkeyed), "no orphan left on the host");
    f.cleanup().await;
}

/// A keyed fork of a new Claude chat whose answer was lost: created on the host or not. The parent's id and the fork tab's.
async fn lost_fork(f: &Fixture, created: bool, request: Value) -> (String, String) {
    let parent = parent_chat(f).await;
    if created {
        f.host.drop_fork_answer.set(true)
    } else {
        f.host.drop_fork_uncreated.set(true)
    }
    assert!(f.fork(&parent.id, request, 1).await.is_err());
    (parent.id, f.host.fork_id(0))
}

/// a fork tab whose answer was lost is confirmed once the host answers, its fork point set
#[rt::test]
async fn a_fork_tab_whose_answer_was_lost_is_confirmed_once_the_host_answers_its_fork_point_set() {
    let f = adopted(claude()).await;
    let (_, id) = lost_fork(&f, true, keyed("msg-4")).await;
    assert_eq!(lineage_of(&f, &id).forked_from, None, "provisional: no fork point yet");
    f.service().reconcile_forks().await;
    let confirm = f.host.last_fork();
    assert_eq!(confirm["confirmOnly"], true, "the reconcile never asks the host to create anything");
    assert_eq!(confirm["threadId"], id);
    assert_eq!(js(&lineage_of(&f, &id).forked_from), json!({ "messageId": "msg-4", "turnId": "t1" }));
    assert_eq!(f.service().chat.unconfirmed_forks(), [""; 0]);
    // Confirmed for good: it survives sessions.json without the mark.
    assert_eq!(record(&f.reread(), &id).chat.unwrap().fork_unconfirmed, None);
    f.cleanup().await;
}

/// a fork tab the host never created is taken back by the reconcile, and its key forks again
#[rt::test]
async fn a_fork_tab_the_host_never_created_is_taken_back_by_the_reconcile_and_its_key_forks_again() {
    let f = adopted(claude()).await;
    let (parent_id, id) = lost_fork(&f, false, keyed("m")).await;
    assert!(f.service().chat.has(&id), "unknown yet: kept");
    // The flag rides sessions.json, so a daemon restart still reconciles it.
    assert_eq!(record(&f.reread(), &id).chat.unwrap().fork_unconfirmed, Some(true));
    let closed: Rc<RefCell<Vec<Value>>> = Rc::default();
    let seen = closed.clone();
    f.service().chat.lifecycle.closed.on(move |payload| seen.borrow_mut().push(js(payload)));
    f.service().reconcile_forks().await;
    assert!(!f.service().chat.has(&id), "the stray tab is gone");
    assert_eq!(*closed.borrow(), [json!({ "id": id, "rolledBack": true })]);
    assert!(!delete_pending(&f, &id), "nothing to delete on the host");
    // A retry of the same key (the GUI re-sends it) forks afresh, no COMMAND_ID_CONFLICT.
    let again = f.fork(&parent_id, keyed("m"), 1).await.unwrap().session;
    assert_eq!(again.id, id);
    assert_eq!(js(&again.lineage.unwrap().forked_from), json!({ "messageId": "m", "turnId": "t1" }));
    f.cleanup().await;
}

/// the reconcile never deletes a child the host did create, and leaves a fork in flight alone
#[rt::test]
async fn the_reconcile_never_deletes_a_child_the_host_did_create_and_leaves_a_fork_in_flight_alone() {
    let f = adopted(claude()).await;
    let (parent_id, id) = lost_fork(&f, false, keyed("m")).await;
    // Hold the retry at the host boundary so reconciliation really sees it in flight.
    let (started, release) = (Deferred::new(), Deferred::new());
    f.host.hold_forks.replace(Some((started.clone(), release.clone())));
    let service = f.service();
    let retry = rt::spawn(async move { service.fork_session(&parent_id, keyed("m"), 1).await });
    started.promise().await;
    f.service().reconcile_forks().await;
    assert!(f.service().chat.has(&id), "an in-flight retry owns its provisional tab");
    assert!(!delete_pending(&f, &id));
    release.resolve(());
    retry.await.unwrap();
    assert!(f.service().chat.has(&id));
    assert_eq!(f.service().chat.unconfirmed_forks(), [""; 0]);
    assert!(!delete_pending(&f, &id));
    f.cleanup().await;
}

/// a fork whose tab is closed while the host forks is refused, and the child the host made is deleted
#[rt::test]
async fn a_fork_whose_tab_is_closed_while_the_host_forks_is_refused_and_the_child_the_host_made_is_deleted() {
    let f = adopted(claude()).await;
    let parent_id = parent_chat(&f).await.id;
    let (started, release) = (Deferred::new(), Deferred::new());
    f.host.hold_forks.replace(Some((started.clone(), release.clone())));
    let (service, parent) = (f.service(), parent_id.clone());
    let forked = rt::spawn(async move { service.fork_session(&parent, keyed("m"), 1).await });
    started.promise().await;
    let id = f.service().chat.list(Some("/w/p")).into_iter().find(|tab| tab.id != parent_id).unwrap().id;
    f.service().chat.close(&id);
    // A host that has no such thread yet answers the delete at once: nothing is queued any more.
    f.service().replay_pending_thread_deletes().await;
    assert!(!delete_pending(&f, &id));
    let deleted = f.host.requests.once(&format!("/threads/{id}"));
    release.resolve(());
    refused(forked.await, "COMMAND_REJECTED");
    deleted.await;
    // The key of a closed fork never forks again.
    refused(f.fork(&parent_id, keyed("m"), 1).await, "COMMAND_ID_CONFLICT");
    f.cleanup().await;
}

/// the boot replays a queued delete without waiting for its answer
#[rt::test]
async fn the_boot_replays_a_queued_delete_without_waiting_for_its_answer() {
    let f = Fixture::new(claude(), None).await;
    f.service().chat.adopt_pending_deletes(&["closed".to_owned()]);
    let asked = f.host.requests.once("/threads/closed");
    f.service().init().await.unwrap();
    assert_eq!(f.service().chat.pending_thread_deletes(), ["closed"]);
    asked.await;
    f.cleanup().await;
}

/// a new chat is announced as pending until the host has its thread, then confirmed with an update
#[rt::test]
async fn a_new_chat_is_announced_as_pending_until_the_host_has_its_thread_then_confirmed_with_an_update() {
    let f = adopted(claude()).await;
    let events: Rc<RefCell<Vec<(&str, Option<bool>)>>> = Rc::default();
    let (created, updated) = (events.clone(), events.clone());
    f.service().chat.lifecycle.created.on(move |chat| created.borrow_mut().push(("created", chat.chat_pending)));
    f.service().chat.lifecycle.updated.on(move |chat| updated.borrow_mut().push(("updated", chat.chat_pending)));
    // What a grid cell mounted on `session.created` sees: pending (so a THREAD_NOT_FOUND on its stream is "starting", never "gone") and then the
    // update its view reconnects on.
    let announced = [("created", Some(true)), ("updated", Some(false))];
    let chat = parent_chat(&f).await;
    assert_eq!(*events.borrow(), announced);
    assert_eq!(chat.chat_pending, Some(false));
    // A fork the same way: pending at creation, confirmed once the host answered.
    events.borrow_mut().clear();
    let fork = f.fork(&chat.id, json!({ "messageId": "m" }), 1).await.unwrap();
    assert_eq!(*events.borrow(), announced);
    assert_eq!(fork.session.chat_pending, Some(false));
    f.cleanup().await;
}

/// a fork whose answer was lost stays pending, also across a restart, until the reconcile confirms it
#[rt::test]
async fn a_fork_whose_answer_was_lost_stays_pending_also_across_a_restart_until_the_reconcile_confirms_it() {
    let f = adopted(claude()).await;
    let (_, id) = lost_fork(&f, true, keyed("msg-4")).await;
    let pending = || f.service().chat.get(&id).unwrap().chat_pending;
    assert_eq!(pending(), Some(true));
    assert_eq!(reloaded(&f.reread()).get(&id).unwrap().chat_pending, Some(true), "a restarted daemon still says it is pending");
    f.service().reconcile_forks().await;
    assert_eq!(pending(), Some(false));
    f.cleanup().await;
}

/// a plain create a daemon restart interrupted stays pending, then is confirmed or taken back
#[rt::test]
async fn a_plain_create_a_daemon_restart_interrupted_stays_pending_then_is_confirmed_or_taken_back() {
    let f = adopted(claude()).await;
    let made = parent_chat(&f).await;
    let chat = f.service().chat.clone();
    // While its create is in flight the record says so, persisted; once confirmed it does not.
    let template = record(&chat.records(), &made.id);
    assert_eq!(template.chat.as_ref().unwrap().create_unconfirmed, None);
    // Two tabs a restart left mid-create: the host got one of them, not the other.
    let interrupted = |id: &str| {
        let mut record = js(&template);
        record["id"] = json!(id);
        record["chat"]["threadId"] = json!(id);
        record["chat"]["createUnconfirmed"] = json!(true);
        record
    };
    let sessions = json!({ "version": 1, "sessions": [interrupted("held-1"), interrupted("lost-1")] });
    chat.adopt(&parse_sessions_config(&sessions).unwrap().sessions);
    let pending = |id: &str| chat.get(id).unwrap().chat_pending;
    assert_eq!(pending("held-1"), Some(true), "starting, never gone, after the restart");
    assert_eq!(pending("lost-1"), Some(true));
    f.host.snapshots.borrow_mut().extend([
        ("held-1".into(), (200, json!({ "kind": "snapshot", "thread": {} }))),
        ("lost-1".into(), (404, refusal("THREAD_NOT_FOUND", "Thread 'lost-1' was not found."))),
    ]);
    f.service().reconcile_forks().await;
    assert_eq!(pending("held-1"), Some(false), "confirmed");
    assert_eq!(record(&chat.records(), "held-1").chat.unwrap().create_unconfirmed, None);
    assert!(!chat.has("lost-1"), "taken back");
    f.cleanup().await;
}

/// the reconcile re-sends the lost fork's whole request — cut and launch environment — with confirmOnly
#[rt::test]
async fn the_reconcile_re_sends_the_lost_forks_whole_request_with_confirm_only() {
    let f = Fixture::new(claude(), acc_1(&["ANTHROPIC_API_KEY"])).await.adopt().await;
    // Unkeyed and keyed alike record their cut.
    lost_fork(&f, true, json!({ "commandId": "k", "turnId": "t3", "role": "user" })).await;
    let original = f.host.last_fork();
    f.service().reconcile_forks().await;
    let confirm = f.host.last_fork();
    assert_eq!(confirm["confirmOnly"], true);
    assert_eq!(confirm["fork"], json!({ "turnId": "t3", "role": "user" }), "the cut the lost request asked for");
    assert_eq!(confirm["launchEnv"], original["launchEnv"]);
    assert_eq!(confirm["unsetEnv"], original["unsetEnv"]);
    assert_eq!(confirm["homePath"], "/homes/acc-1");
    assert_eq!(confirm["accountId"], "acc-1");
    f.cleanup().await;
}

/// A Claude service whose clock a test moves.
async fn clocked() -> (Fixture, Rc<Cell<i64>>) {
    let now = Rc::new(Cell::new(1_000_000));
    let clock = now.clone();
    let options = Options { now: Some(Rc::new(move || clock.get())), ..Options::default() };
    (Fixture::with(claude(), None, options).await.adopt().await, now)
}

/// only the host's 'no such thread' takes a stray fork tab back; any other refusal keeps it for later
#[rt::test]
async fn only_the_hosts_no_such_thread_takes_a_stray_fork_tab_back_any_other_refusal_keeps_it_for_later() {
    let (f, now) = clocked().await;
    let (_, id) = lost_fork(&f, false, keyed("m")).await;
    for (status, body) in [
        (400, refusal("INVALID_COMMAND", &format!("Thread '{id}' was deleted."))),
        (409, refusal("COMMAND_REJECTED", "busy")),
        (500, refusal("COMMAND_REJECTED", "boom")),
    ] {
        f.host.confirm_answer.replace(Some((status, body)));
        // Each answer asked fresh: the refusal backoff has its own test.
        now.set(now.get() + FORK_CONFIRM_MAX_BACKOFF_MS);
        f.service().reconcile_forks().await;
        assert!(f.service().chat.has(&id), "{status}: kept");
        assert_eq!(f.service().chat.unconfirmed_forks(), [id.as_str()], "{status}: still to reconcile");
    }
    // An older host's route miss is a "no such thread" too: it never had a fork route to create one.
    now.set(now.get() + FORK_CONFIRM_MAX_BACKOFF_MS);
    f.host.confirm_answer.replace(Some((404, refusal("THREAD_NOT_FOUND", "No route for POST /threads/x/fork."))));
    f.service().reconcile_forks().await;
    assert!(!f.service().chat.has(&id));
    f.cleanup().await;
}

/// a fork the host keeps refusing to confirm is asked with a doubling backoff, then taken back
#[rt::test]
async fn a_fork_the_host_keeps_refusing_to_confirm_is_asked_with_a_doubling_backoff_then_taken_back() {
    let (f, now) = clocked().await;
    let (_, id) = lost_fork(&f, false, keyed("m")).await;
    f.host.confirm_answer.replace(Some((409, refusal("COMMAND_REJECTED", "still being deleted"))));
    let asked = || f.host.forks.borrow().iter().filter(|(_, body)| body["confirmOnly"] == true).count() as i64;
    f.service().reconcile_forks().await;
    assert_eq!(asked(), 1);
    // Asked again once each backoff passed and not a moment sooner, until it gives up.
    let waits = [15_000, 30_000, 60_000, 120_000, 240_000, 480_000, FORK_CONFIRM_MAX_BACKOFF_MS];
    assert_eq!(waits.len() as i64, FORK_CONFIRM_MAX_REFUSALS - 1);
    for (refusals, wait) in (1..).zip(waits) {
        now.set(now.get() + wait - 1);
        f.service().reconcile_forks().await;
        assert_eq!(asked(), refusals, "backed off {wait} ms");
        now.set(now.get() + 1);
        f.service().reconcile_forks().await;
        assert_eq!(asked(), refusals + 1, "asked after {wait} ms");
    }
    assert!(!f.service().chat.has(&id), "taken back");
    assert_eq!(f.service().chat.unconfirmed_forks(), [""; 0]);
    // Deliberately no host delete: a child the host may hold is left on the host, tabless.
    assert!(!delete_pending(&f, &id));
    f.cleanup().await;
}

/// a stopped service reconciles nothing
#[rt::test]
async fn a_stopped_service_reconciles_nothing() {
    let f = adopted(claude()).await;
    let (_, id) = lost_fork(&f, false, keyed("m")).await;
    let asked = f.host.forks.borrow().len();
    f.service().stop().await;
    f.service().reconcile_forks().await;
    assert_eq!(f.host.forks.borrow().len(), asked, "no host request after stop()");
    assert!(f.service().chat.has(&id));
    f.cleanup().await;
}

/// after a restart, a keyed fork's recorded request tells a repeat from a reuse exactly
#[rt::test]
async fn after_a_restart_a_keyed_forks_recorded_request_tells_a_repeat_from_a_reuse_exactly() {
    let f = adopted(claude()).await;
    let parent = parent_chat(&f).await;
    // The fake host resolves no fork point for a turn-only request: only the recorded request can tell.
    let made = json!({ "parentThreadId": parent.id, "relation": "fork", "createdAt": "t" });
    f.host.fork_answer.replace(Some((200, json!({ "head": { "id": "x" }, "strategy": "native", "lineage": made }))));
    let turn = |id: &str, role: &str| json!({ "commandId": "t", "turnId": id, "role": role });
    let turn_fork = f.fork(&parent.id, turn("t1", "assistant"), 1).await.unwrap();
    f.fork(&parent.id, json!({ "commandId": "latest" }), 2).await.unwrap();
    f.restart().await;
    // Another role, another turn; the latest is another point.
    for reuse in [turn("t1", "user"), turn("t2", "assistant"), json!({ "commandId": "t" }), json!({ "commandId": "latest", "turnId": "t1" })] {
        refused(f.fork(&parent.id, reuse, 3).await, "COMMAND_ID_CONFLICT");
    }
    f.fork(&parent.id, turn("t1", "assistant"), 3).await.unwrap();
    f.fork(&parent.id, json!({ "commandId": "latest" }), 3).await.unwrap();
    // It survives the record's round trip through sessions.json.
    assert!(record(&f.reread(), &turn_fork.session.id).chat.unwrap().fork_fingerprint.is_some());
    f.cleanup().await;
}

fn shot() -> Value {
    json!({ "data": "iVBORw0KGgo=", "mimeType": "image/png", "width": 728, "height": 120 })
}
fn said_hi() -> Value {
    json!([{ "level": "log", "text": "hi" }])
}

/// A page renderer that records what it is asked and answers what it is told.
#[derive(Default)]
struct FakeRenderer {
    heights: Option<Vec<(i64, i64)>>,
    measured: RefCell<Vec<HtmlMeasureInput>>,
    /// `(html, width, url fragment)`.
    captured: Rc<RefCell<Vec<(String, i64, String)>>>,
}
impl HtmlPageRenderer for FakeRenderer {
    fn available(&self) -> bool {
        true
    }
    fn capture(&self, input: HtmlCaptureInput) -> Promise<Result<HtmlCapture>> {
        let captured = self.captured.clone();
        rt::spawn(async move {
            // As the real browser: the page is made only once it has its slot.
            let html = match input.html {
                HtmlSource::Html(html) => html,
                HtmlSource::Make(make) => make().await?,
            };
            captured.borrow_mut().push((html, input.width, input.url_fragment));
            Ok(HtmlCapture { screenshot: from_value(shot())?, content_height: 120, captured_height: 120, console_messages: from_value(said_hi())? })
        })
    }
    fn measure(&self, input: HtmlMeasureInput) -> Promise<Result<Option<Vec<(i64, i64)>>>> {
        self.measured.borrow_mut().push(input);
        Promise::resolved(Ok(self.heights.clone()))
    }
}
async fn rendering(renderer: &Rc<FakeRenderer>) -> Fixture {
    let options = Options { html_preview: Some(renderer.clone()), ..Options::default() };
    Fixture::with(claude(), Some(launch(&[], &[], None)), options).await.adopt().await
}

/// publishHtmlRender measures the PREPARED page at every client width and publishes the heights
#[rt::test]
async fn publish_html_render_measures_the_prepared_page_at_every_client_width_and_publishes_the_heights() {
    let renderer = Rc::new(FakeRenderer { heights: Some(vec![(1144, 200), (320, 480)]), ..FakeRenderer::default() });
    let f = rendering(&renderer).await;
    stores_pages(&f);
    let controller = AbortController::new();
    let input = PublishHtmlRenderInput { signal: Some(controller.signal()), ..page("<p>chart</p>", "Chart") };
    let reference = f.service().publish_html_render(input).await.unwrap();
    // Ascending, through the shared reader.
    assert_eq!(reference, chart(Some(vec![(320, 480), (1144, 200)])));
    {
        let measured = renderer.measured.borrow();
        assert_eq!(measured.len(), 1);
        let html = &measured[0].html;
        assert!(html.contains(r#"<style id="orq-theme">"#) && html.ends_with("<p>chart</p>"), "the page as stored: {html}");
        assert_eq!(measured[0].widths, HTML_RENDER_MEASURE_WIDTHS);
        assert!(measured[0].url_fragment.starts_with("#orq-theme="));
        // The caller's own signal.
        controller.abort();
        assert!(measured[0].signal.as_ref().unwrap().aborted());
    }
    f.cleanup().await;
}

/// publishHtmlRender publishes without heights when nothing could measure
#[rt::test]
async fn publish_html_render_publishes_without_heights_when_nothing_could_measure() {
    let f = rendering(&Rc::default()).await;
    stores_pages(&f);
    assert_eq!(f.service().publish_html_render(page("<p>x</p>", "Chart")).await.unwrap(), chart(None));
    f.cleanup().await;
}

fn preview(appearance: Option<HtmlRenderAppearance>) -> HtmlPreviewRequest {
    HtmlPreviewRequest { thread_id: "thread-1".into(), html: "<p>x</p>".into(), width: None, appearance, signal: None }
}

/// previewHtmlRender screenshots the bootstrapped page with the stock theme of the appearance asked
#[rt::test]
async fn preview_html_render_screenshots_the_bootstrapped_page_with_the_stock_theme_of_the_appearance_asked() {
    let renderer: Rc<FakeRenderer> = Rc::default();
    let f = rendering(&renderer).await;
    let shown = f.service().preview_html_render(preview(Some(HtmlRenderAppearance::Light))).await.unwrap();
    let expected = HtmlPreview {
        screenshot: from_value(shot()).unwrap(),
        width: HTML_RENDER_COLUMN_WIDTH,
        content_height: 120,
        captured_height: 120,
        console_messages: from_value(said_hi()).unwrap(),
        missing_images: None,
        images_outside_project: None,
    };
    assert_eq!(shown, expected);
    let (html, width, url_fragment) = renderer.captured.borrow()[0].clone();
    assert!(html.contains(r#"<style id="orq-theme">"#), "{html}");
    assert_eq!(width, HTML_RENDER_COLUMN_WIDTH);
    let theme = html_render_stock_theme(HtmlRenderAppearance::Light, Some(&HTML_RENDER_MEASURE_FONTS));
    assert_eq!(url_fragment, html_render_theme_fragment(&theme));
    f.cleanup().await;
}

/// previewHtmlRender without a page browser says so
#[rt::test]
async fn preview_html_render_without_a_page_browser_says_so() {
    let f = Fixture::new(claude(), Some(launch(&[], &[], None))).await.adopt().await;
    let error = f.service().preview_html_render(preview(None)).await.unwrap_err();
    assert!(error.is::<HtmlPreviewError>(), "{error:?}");
    assert_eq!(error.code(), Some("browser-unavailable"));
    f.cleanup().await;
}
