//! Port of apps/daemon/src/agent-host/boxes/launch.test.ts
use crate::support::{
    Quiet, account, assert_matches_re, box_connection, box_options, connector, grant, launch_box, launch_refusal, mkdirs, model, read_json, system,
    write_executable, write_json, write_login_shell,
};
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_adapter_claude_5::agent_host::adapters::claude::box_launch::{
    LoadBoxProfileLaunch, PrepareClaudeBoxSessionInput, is_box_login_refusal, prepare_claude_box_session,
};
use orq_adapter_codex_7::agent_host::adapters::codex::testing::create_fake_context;
use orq_adapter_grok_3::agent_host::adapters::grok::launch::{GrokOverlayOptions, render_grok_overlay_config};
use orq_agent_host_boxes_1::agent_host::adapter::{AdapterContext, AdapterLogger, LogDetail, StartSessionInput};
use orq_agent_host_boxes_1::agent_host::boxes::daemon_client::{BoxDaemonCallError, BoxSyncClient, BoxTokenSource};
use orq_agent_host_boxes_1::agent_host::boxes::token_policy::{
    BOX_TOKEN_REFUSAL_GRACE_MS, BOX_TOKEN_RENEW_MAX_DELAY_MS, BOX_TOKEN_RESTART_MARGIN_MS,
};
use orq_agent_host_boxes_1::agent_host::boxes::{
    AgentHostBoxes, AgentHostBoxesOptions, BoxCredentialWriter, BoxLaunch, BoxLaunchAgent, BoxLaunchInput, BoxLoginFiles, BoxMcpBridgeOwner,
    BoxTurnEnd, BoxTurnStart, create_agent_host_boxes,
};
use orq_agent_host_index_1::agent_host::boxes::testing::{
    RecordedSyncCall, RecordingSync, reattachable_box_connection, recording_sync, recording_tokens, redirected_box_connection,
    rooted_reads_box_connection,
};
use orq_agent_host_orchestration_1::agent_host::boxes::mcp_bridge_registry::{
    MCP_BRIDGE_ENTRY_VERSION, McpBridgeEntry, McpBridgeStdioTarget, McpBridgeTarget, new_mcp_bridge_server_id, read_mcp_bridge_entry,
    write_mcp_bridge_entry,
};
use orq_agent_host_orchestration_1::agent_host::boxes::mcp_plan::{McpServerSpec, McpServerTransport};
use orq_agent_host_support_1::agent_host::host_protocol::{BoxTokenRequest, HostThreadBox, HostThreadProfile};
use orq_agent_isolation_1::agent_isolation::claude_names::claude_project_mcp_servers;
use orq_api_5::api_pkg::{BoxDetachSpec, BoxNoParams, BoxPathMap, box_methods};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentAdapterId, RuntimeMode};
use orq_boxes_1::boxes::contracts::{
    AgentTokenGrant, BoxConnection, BoxConnectionExt, BoxExecOptions, BoxRequestOptions, BoxSyncScope, BoxTranscriptRequest, BoxWriteFileOptions,
};
use orq_boxes_client_1::boxes::testing::{LocalBoxConnectionOptions, local_box_connection};
use orq_boxes_github_1::boxes::broker::credentials::claude_box_credentials;
use orq_config_3::config_pkg::box_mcp::with_run_in_box;
use orq_config_3::config_pkg::box_mcp_settings_path;
use rt::abort::AbortSignal;
use rt::events::Subscription;
use rt::fs::{MkdirOptions, WriteFileOptions, sync};
use rt::path::{dirname, join};
use rt::testing::{TempDir, temp_dir};
use rt::{Deferred, Env, Error, LocalBoxFuture, Promise, Result, json, str16, time};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const HOUR: i64 = 60 * 60_000;
const T0: i64 = 1_800_000_000_000;

/// A "box" home holding a stand-in CLI in `~/.local/bin`, one of the dirs a box launch looks in, and a login shell (`~/sh`) that reports a PATH without
/// this machine's own agent CLIs.
fn box_home(bins: &[&str]) -> TempDir {
    let home = temp_dir("box-home-");
    write_login_shell(&home);
    for bin in bins {
        write_executable(&join(&[&home, ".local", "bin", bin]), "#!/bin/sh\necho \"9.9.9 (stand-in)\"\n");
    }
    home
}

/// `createAgentHostBoxes({ appdir, connector: () => connection, tokens, sync, logger: quiet, …more })`.
fn boxes_on(
    appdir: &str,
    connection: Rc<dyn BoxConnection>,
    tokens: Rc<dyn BoxTokenSource>,
    sync: Rc<dyn BoxSyncClient>,
    more: impl FnOnce(&mut AgentHostBoxesOptions),
) -> Rc<dyn AgentHostBoxes> {
    let mut options = AgentHostBoxesOptions::new(appdir, connector(connection), tokens, sync, Rc::new(Quiet));
    more(&mut options);
    create_agent_host_boxes(options)
}
fn plain_tokens() -> Rc<dyn BoxTokenSource> {
    recording_tokens(grant("t", None))
}

/// `{ threadId, agent: "claude", box, home: account acct-1 at `home`, cwd: "/w/p" }`.
fn claude_input(thread_id: &str, connection: &dyn BoxConnection, home: &str) -> BoxLaunchInput {
    BoxLaunchInput::new(thread_id, BoxLaunchAgent::Claude, launch_box(connection), account("acct-1", home), "/w/p")
}

fn ops_of(sync: &RecordingSync) -> Vec<&'static str> {
    sync.calls.borrow().iter().map(|call| call.op).collect()
}

/// A hook of [`HookedSync`]: the method (TS's name) and the thread (`""` where the call names none).
type SyncHook = Rc<dyn Fn(&'static str, &str) -> LocalBoxFuture<'static, Result<()>>>;
fn no_hook() -> SyncHook {
    Rc::new(|_, _| Box::pin(async { Ok(()) }))
}
/// A recording sync whose calls run a hook before and after they are recorded; a hook's failure is the call's.
struct HookedSync {
    recorded: Rc<RecordingSync>,
    before: SyncHook,
    after: SyncHook,
}
#[async_trait(?Send)]
impl BoxSyncClient for HookedSync {
    async fn ensure_synced(&self, box_id: &str, scope: &BoxSyncScope, signal: Option<&AbortSignal>) -> Result<()> {
        (self.before)("ensureSynced", "").await?;
        self.recorded.ensure_synced(box_id, scope, signal).await?;
        (self.after)("ensureSynced", "").await
    }
    async fn push_for_resume(&self, box_id: &str, request: &BoxTranscriptRequest, signal: Option<&AbortSignal>) -> Result<()> {
        (self.before)("pushForResume", "").await?;
        self.recorded.push_for_resume(box_id, request, signal).await?;
        (self.after)("pushForResume", "").await
    }
    async fn pull_after_turn(&self, box_id: &str, request: &BoxTranscriptRequest, signal: Option<&AbortSignal>) -> Result<()> {
        (self.before)("pullAfterTurn", "").await?;
        self.recorded.pull_after_turn(box_id, request, signal).await?;
        (self.after)("pullAfterTurn", "").await
    }
    async fn turn_ended(&self, box_id: &str, thread_id: &str, signal: Option<&AbortSignal>) -> Result<()> {
        (self.before)("turnEnded", thread_id).await?;
        self.recorded.turn_ended(box_id, thread_id, signal).await?;
        (self.after)("turnEnded", thread_id).await
    }
    async fn turn_started(&self, box_id: &str, thread_id: &str, signal: Option<&AbortSignal>) -> Result<()> {
        (self.before)("turnStarted", thread_id).await?;
        self.recorded.turn_started(box_id, thread_id, signal).await?;
        (self.after)("turnStarted", thread_id).await
    }
}

/// A token broker made of a function.
struct FnTokens<F>(F);
#[async_trait(?Send)]
impl<F: Fn(&BoxTokenRequest) -> Result<AgentTokenGrant>> BoxTokenSource for FnTokens<F> {
    async fn get_token(&self, request: &BoxTokenRequest, _signal: Option<&AbortSignal>) -> Result<AgentTokenGrant> {
        (self.0)(request)
    }
}

/// `now: () => now`, moved by the test.
fn manual_now(start: i64) -> (Rc<Cell<i64>>, Rc<dyn Fn() -> i64>) {
    let now = Rc::new(Cell::new(start));
    let read = now.clone();
    (now, Rc::new(move || read.get()))
}

/// Writes the grant's `.credentials.json` at `path` in the box.
fn login_writer(connection: Rc<dyn BoxConnection>, path: &str, now: Rc<dyn Fn() -> i64>, mkdirs: Option<bool>) -> BoxCredentialWriter {
    let path = path.to_owned();
    Rc::new(move |grant| {
        let (connection, path) = (connection.clone(), path.clone());
        let text = json::stringify(&claude_box_credentials(&grant, now()));
        Box::pin(async move { connection.write_file(&path, text.into(), BoxWriteFileOptions { mode: Some(0o600), mkdirs }).await })
    })
}
/// The access token in a `.credentials.json` on this machine.
fn token_in(path: &str) -> String {
    read_json(path)["claudeAiOauth"]["accessToken"].as_str().unwrap().to_owned()
}

/// the System account never launches in a box; OpenCode, which has no managed accounts, may
#[rt::test]
async fn the_system_account_never_launches_in_a_box() {
    let home = box_home(&["opencode", "claude"]);
    let connection = box_connection(&home);
    let sync = recording_sync();
    let appdir = temp_dir("box-appdir-");
    let boxes = boxes_on(&appdir, connection.clone(), plain_tokens(), sync.clone(), |_| {});
    let refused = boxes.launch(BoxLaunchInput::new("t1", BoxLaunchAgent::Claude, launch_box(&*connection), system("/home/u"), "/w/p")).await;
    assert_eq!(launch_refusal(refused).0, "BOX_SYSTEM_ACCOUNT");
    // Nothing was synced or started for the refused launch.
    assert_eq!(sync.calls.borrow().len(), 0);
    let launch = boxes.launch(BoxLaunchInput::new("t2", BoxLaunchAgent::Opencode, launch_box(&*connection), system("/home/u"), "/w/p")).await.unwrap();
    assert_eq!(launch.bin, join(&[&home, ".local", "bin", "opencode"]));
}

/// a launch syncs the CLI's config roots first, pushes the transcript of a resume, and resolves the CLI in the box
#[rt::test]
async fn a_launch_syncs_pushes_and_resolves() {
    let home = box_home(&["claude"]);
    let connection = box_connection(&home);
    let sync = recording_sync();
    let appdir = temp_dir("box-appdir-");
    let boxes = boxes_on(&appdir, connection.clone(), plain_tokens(), sync.clone(), |_| {});
    let mut input = claude_input("t1", &*connection, "/accounts/claude/acct-1/home");
    input.profile = Some(HostThreadProfile { profile_id: "p1".into(), revision: "3".into(), prepared_dir: "/profiles/p1/prepared".into() });
    input.resume_session_ref = Some("session-7".into());
    let launch = boxes.launch(input).await.unwrap();
    assert_eq!(ops_of(&sync), ["ensureSynced", "pushForResume"]);
    assert_eq!(
        sync.calls.borrow()[0].detail,
        json!({ "agent": "claude", "configRoots": ["/accounts/claude/acct-1/home", "/profiles/p1/prepared"], "threadId": "t1" })
    );
    assert_eq!(
        sync.calls.borrow()[1].detail,
        json!({ "agent": "claude", "configRoot": "/accounts/claude/acct-1/home", "cwd": "/w/p", "sessionRef": "session-7" })
    );
    assert_eq!(launch.bin, join(&[&home, ".local", "bin", "claude"]));
    assert_eq!(launch.account_id, "acct-1");
    assert_eq!(launch.version(&[]).await.as_deref(), Some("9.9.9 (stand-in)"));
}

/// a launch whose sync loses the box's link runs again once it is back; any other sync failure is the chat's error
#[rt::test]
async fn a_launch_whose_sync_loses_the_link_runs_again() {
    let home = box_home(&["claude"]);
    let connection = box_connection(&home);
    let failing = |failures: Vec<BoxDaemonCallError>| {
        let failures = Rc::new(RefCell::new(failures));
        let (recorded, left) = (recording_sync(), failures.clone());
        let before: SyncHook = Rc::new(move |op, _| {
            let failure = (op == "ensureSynced" && !left.borrow().is_empty()).then(|| left.borrow_mut().remove(0));
            Box::pin(async move { failure.map_or(Ok(()), |failure| Err(failure.into())) })
        });
        let sync = Rc::new(HookedSync { recorded: recorded.clone(), before, after: no_hook() });
        (recorded, failures, boxes_on(&home.join("appdir"), connection.clone(), plain_tokens(), sync, |_| {}))
    };
    let input = claude_input("t1", &*connection, "/accounts/claude/acct-1/home");
    // orq-agent restarted under the launch (the daemon answered 500 BOX_DISCONNECTED).
    let (recorded, _, boxes) = failing(vec![BoxDaemonCallError::new("BOX_DISCONNECTED", "The box is not connected", Some(500))]);
    let launch = boxes.launch(input.clone()).await.unwrap();
    assert_eq!(launch.bin, join(&[&home, ".local", "bin", "claude"]));
    assert_eq!(ops_of(&recorded), ["ensureSynced", "pushForResume"]);
    // Twice in a row is the chat's error, as is a failure that is not the link.
    let not_ready = || BoxDaemonCallError::new("BOX_NOT_READY", "The box is not connected.", Some(409));
    for failures in [vec![not_ready(), not_ready()], vec![BoxDaemonCallError::new("BOX_SYNC_FAILED", "disk full", Some(500))]] {
        let (_, left, boxes) = failing(failures);
        assert_eq!(launch_refusal(boxes.launch(input.clone()).await).0, "BOX_SYNC_FAILED");
        assert_eq!(left.borrow().len(), 0);
    }
}

/// a CLI missing in the box is installed on first use (npm's globals under the home); a failing install is the chat's clear error
#[rt::test]
async fn a_cli_missing_in_the_box_is_installed_on_first_use() {
    let home = box_home(&[]);
    let connection = box_connection(&home);
    let make = |install_command: &str| {
        boxes_on(&home.join("appdir"), connection.clone(), plain_tokens(), recording_sync(), |options| {
            options.install_commands = Some(IndexMap::from([(AgentAdapterId::Codex, install_command.to_owned())]));
        })
    };
    let input = BoxLaunchInput::new("t1", BoxLaunchAgent::Codex, launch_box(&*connection), account("a", "/accounts/codex/a/home"), "/w/p");
    let (code, message) = launch_refusal(make("echo 'npm ERR! network' >&2; exit 1").launch(input.clone()).await);
    assert_eq!(code, "BOX_CLI_INSTALL_FAILED");
    assert_matches_re!(&message, "npm ERR! network");
    // What `npm install -g` does with the prefix the install gets.
    let install = r#"mkdir -p "$NPM_CONFIG_PREFIX/bin" && printf '#!/bin/sh\necho codex-cli 0.159.0\n' > "$NPM_CONFIG_PREFIX/bin/codex" && chmod +x "$NPM_CONFIG_PREFIX/bin/codex""#;
    let launch = make(install).launch(input).await.unwrap();
    assert_eq!(launch.bin, home.join(".npm-global/bin/codex"));
}

/// Claude's box login: a refresh-token-free credentials file, rewritten only when the token runs short
#[rt::test]
async fn claudes_box_login_is_rewritten_only_when_the_token_runs_short() {
    let home = box_home(&["claude"]);
    let root = temp_dir("box-root-");
    let connection = redirected_box_connection(box_connection(&home), &root);
    let (now, clock) = manual_now(T0);
    let extra = [
        ("refreshToken", "refresh-host-secret"),
        ("scopes", "user:inference user:profile"),
        ("subscriptionType", "max"),
        ("rateLimitTier", "default_claude_max_20x"),
    ];
    let extra = extra.map(|(key, value)| (key.to_owned(), value.to_owned())).into();
    let tokens = recording_tokens(AgentTokenGrant { extra: Some(extra), ..grant("access-1", Some(T0 + 8 * HOUR)) });
    let boxes = boxes_on(&root.join("appdir"), connection.clone(), tokens.clone(), recording_sync(), |options| options.now = Some(clock.clone()));
    let launch = boxes.launch(claude_input("t1", &*connection, "/accounts/claude/acct-1/home")).await.unwrap();
    let path = "/accounts/claude/acct-1/home/.credentials.json";
    let local = connection.local_path_of(path);
    launch.install_credentials(login_writer(connection.clone(), path, clock, None)).await.unwrap();
    // The whole file: no `refreshToken` among its keys.
    assert_eq!(
        read_json(&local),
        json!({
            "claudeAiOauth": {
                "accessToken": "access-1",
                "expiresAt": T0 + 8 * HOUR,
                "scopes": ["user:inference", "user:profile"],
                "subscriptionType": "max",
                "rateLimitTier": "default_claude_max_20x"
            },
            "lentBy": "orquester"
        })
    );
    assert_eq!(
        json::to_value(&tokens.requests.borrow()[0]),
        json!({ "boxId": connection.box_id(), "agent": "claude", "accountId": "acct-1", "minValidSeconds": 2700 })
    );
    let asked = || tokens.requests.borrow().len();

    // Plenty of life left: nothing is asked or written.
    now.set(now.get() + HOUR);
    tokens.grant.replace(grant("access-2", Some(now.get() + 8 * HOUR)));
    launch.refresh_credentials().await.unwrap();
    assert_eq!(asked(), 1);
    // Inside the 30-minute margin: a fresh grant, the file rewritten, no restart involved.
    now.set(T0 + 8 * HOUR - BOX_TOKEN_RESTART_MARGIN_MS + 1);
    launch.refresh_credentials().await.unwrap();
    assert_eq!(asked(), 2);
    assert_eq!(token_in(&local), "access-2");
    // The new token is good for hours again: the next turn asks nothing.
    launch.refresh_credentials().await.unwrap();
    assert_eq!(asked(), 2);
    // A closed launch renews nothing.
    launch.close().await;
    now.set(now.get() + 9 * HOUR);
    launch.refresh_credentials().await.unwrap();
    assert_eq!(asked(), 2);
}

/// One callback handed to a manual `schedule`.
struct ManualTimer {
    callback: RefCell<Option<Box<dyn FnOnce()>>>,
    delay_ms: i64,
    done: Cell<bool>,
}
/// A `schedule` whose timers the test fires, moving its clock.
#[derive(Clone)]
struct ManualTimers {
    now: Rc<Cell<i64>>,
    timers: Rc<RefCell<Vec<Rc<ManualTimer>>>>,
    rearmed: Rc<RefCell<Option<Deferred<()>>>>,
}
impl ManualTimers {
    fn schedule(&self, callback: Box<dyn FnOnce()>, delay_ms: i64) -> Rc<dyn Fn()> {
        let timer = Rc::new(ManualTimer { callback: RefCell::new(Some(callback)), delay_ms, done: Cell::new(false) });
        self.timers.borrow_mut().push(timer.clone());
        if let Some(rearmed) = self.rearmed.take() {
            rearmed.resolve(());
        }
        Rc::new(move || timer.done.set(true))
    }
    fn live(&self) -> Vec<Rc<ManualTimer>> {
        self.timers.borrow().iter().filter(|timer| !timer.done.get()).cloned().collect()
    }
    /// The delay of the first live timer.
    fn delay(&self) -> Option<i64> {
        self.live().first().map(|timer| timer.delay_ms)
    }
    /// Fires the first live timer at its time; resolves once another is armed.
    async fn fire(&self) {
        let timer = self.live().first().cloned().expect("a renewal timer is armed");
        timer.done.set(true);
        self.now.set(self.now.get() + timer.delay_ms);
        let rearmed = Deferred::new();
        self.rearmed.replace(Some(rearmed.clone()));
        let callback = timer.callback.take().unwrap();
        callback();
        rearmed.promise().await;
    }
}

/// Claude's box login is renewed mid-turn: a timer armed for the margin rewrites the file with no turn boundary
#[rt::test]
async fn claudes_box_login_is_renewed_mid_turn() {
    let home = box_home(&["claude"]);
    let root = temp_dir("box-root-");
    let connection = redirected_box_connection(box_connection(&home), &root);
    let (now, clock) = manual_now(T0);
    let timers = ManualTimers { now: now.clone(), timers: Rc::default(), rearmed: Rc::default() };
    let next_grant = Rc::new(RefCell::new(grant("access-1", Some(T0 + 8 * HOUR))));
    let (asked, fail_renewal) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(false)));
    let tokens = {
        let (next_grant, asked, fail_renewal) = (next_grant.clone(), asked.clone(), fail_renewal.clone());
        Rc::new(FnTokens(move |_: &BoxTokenRequest| {
            if fail_renewal.get() {
                return Err(Error::new("sign-in service unreachable"));
            }
            asked.set(asked.get() + 1);
            Ok(next_grant.borrow().clone())
        }))
    };
    let scheduler = timers.clone();
    let boxes = boxes_on(&root.join("appdir"), connection.clone(), tokens, recording_sync(), |options| {
        options.now = Some(clock.clone());
        options.schedule = Some(Rc::new(move |callback, delay_ms| scheduler.schedule(callback, delay_ms)));
    });
    let launch = boxes.launch(claude_input("t1", &*connection, "/accounts/claude/acct-1/home")).await.unwrap();
    let path = "/accounts/claude/acct-1/home/.credentials.json";
    let file_token = || token_in(&connection.local_path_of(path));
    launch.install_credentials(login_writer(connection.clone(), path, clock, None)).await.unwrap();
    // Armed for the moment the token enters the 30-minute margin: at most 6 hours ahead, then looked at again without asking for anything.
    assert_eq!(timers.live().len(), 1);
    assert_eq!(timers.delay(), Some(BOX_TOKEN_RENEW_MAX_DELAY_MS));
    timers.fire().await;
    assert_eq!(asked.get(), 1);
    assert_eq!(timers.delay(), Some(8 * HOUR - BOX_TOKEN_RENEW_MAX_DELAY_MS - BOX_TOKEN_RESTART_MARGIN_MS + 1));

    // A turn is running (no turn boundary in sight) when the moment comes: the file is rewritten.
    next_grant.replace(grant("access-2", Some(now.get() + timers.delay().unwrap() + 4 * HOUR)));
    timers.fire().await;
    assert_eq!(file_token(), "access-2");
    assert_eq!(asked.get(), 2);
    // Re-armed for the NEW token's margin.
    assert_eq!(timers.delay(), Some(4 * HOUR - BOX_TOKEN_RESTART_MARGIN_MS + 1));

    // A renewal that fails while the token is still good is retried a minute later, not dropped.
    fail_renewal.set(true);
    timers.fire().await;
    assert_eq!(timers.delay(), Some(60_000));
    assert_eq!(file_token(), "access-2");
    fail_renewal.set(false);
    next_grant.replace(grant("access-3", Some(now.get() + 60_000 + 8 * HOUR)));
    timers.fire().await;
    assert_eq!(file_token(), "access-3");

    // Closing the launch cancels the timer.
    launch.close().await;
    assert_eq!(timers.live().len(), 0);
}

/// A host login file's text as the Claude CLI and the daemon's refresher write it.
fn host_login(access_token: &str, expires_at: i64) -> String {
    json::stringify(&json!({
        "claudeAiOauth": { "accessToken": access_token, "refreshToken": "refresh-secret", "expiresAt": expires_at, "scopes": ["user:inference"] }
    }))
}

type LoginWatchers = Rc<RefCell<IndexMap<String, Vec<Rc<dyn Fn()>>>>>;
/// Login files on "this machine" whose rewrites the test fires by hand.
#[derive(Default)]
struct ManualLoginFiles {
    files: RefCell<IndexMap<String, String>>,
    watchers: LoginWatchers,
}
impl ManualLoginFiles {
    fn set(&self, path: &str, text: impl Into<String>) {
        self.files.borrow_mut().insert(path.to_owned(), text.into());
    }
    fn watching(&self) -> Vec<String> {
        self.watchers.borrow().iter().filter(|(_, set)| !set.is_empty()).map(|(path, _)| path.clone()).collect()
    }
    fn fire(&self, path: &str) {
        let watchers = self.watchers.borrow().get(path).cloned().unwrap_or_default();
        for on_change in watchers {
            on_change();
        }
    }
}
#[async_trait(?Send)]
impl BoxLoginFiles for ManualLoginFiles {
    async fn read(&self, path: &str) -> Result<Option<String>> {
        Ok(self.files.borrow().get(path).cloned())
    }
    fn watch(&self, path: &str, on_change: Rc<dyn Fn()>) -> Subscription {
        self.watchers.borrow_mut().entry(path.to_owned()).or_default().push(on_change.clone());
        let (watchers, path) = (self.watchers.clone(), path.to_owned());
        Subscription::new(move || {
            if let Some(set) = watchers.borrow_mut().get_mut(&path) {
                set.retain(|watcher| !Rc::ptr_eq(watcher, &on_change));
            }
        })
    }
}

/// a renewal of the account's login on this machine reaches every box chat on it at once: the old token is revoked
#[rt::test]
async fn a_renewal_on_this_machine_reaches_every_box_chat() {
    let home = box_home(&["claude"]);
    let root = temp_dir("box-root-");
    let connection = redirected_box_connection(box_connection(&home), &root);
    let now = T0;
    let (host_home, host_path) = ("/accounts/claude/acct-1/home", "/accounts/claude/acct-1/home/.credentials.json");
    let login_files = Rc::new(ManualLoginFiles::default());
    login_files.set(host_path, host_login("access-1", now + 2 * HOUR));
    let tokens = recording_tokens(grant("access-1", Some(now + 2 * HOUR)));
    let boxes = boxes_on(&root.join("appdir"), connection.clone(), tokens.clone(), recording_sync(), |options| {
        options.now = Some(Rc::new(move || now));
        options.login_files = Some(login_files.clone());
    });
    let start = async |thread_id: &str| -> (Rc<BoxLaunch>, String) {
        let launch = boxes.launch(claude_input(thread_id, &*connection, host_home)).await.unwrap();
        let path = format!("/box/{thread_id}/.credentials.json");
        launch.install_credentials(login_writer(connection.clone(), &path, Rc::new(move || now), Some(true))).await.unwrap();
        (launch, connection.local_path_of(&path))
    };
    let (one, one_file) = start("t1").await;
    let (two, two_file) = start("t2").await;
    // Waits for the launches' queued login work (a token with hours left is not renewed here).
    let settled = async || {
        let (first, second) = (one.refresh_credentials(), two.refresh_credentials());
        first.await.unwrap();
        second.await.unwrap();
    };
    let asked = || tokens.requests.borrow().len();
    settled().await;
    // One watch for the account's file, shared; the look right after each install found the same token.
    assert_eq!(login_files.watching(), [host_path]);
    assert_eq!(asked(), 2);

    // The refresher renewed the account with well over the box's 30-minute margin left: both boxes get the new token now, through the broker, not when
    // their old one would have run short.
    login_files.set(host_path, host_login("access-2", now + 8 * HOUR));
    tokens.grant.replace(grant("access-2", Some(now + 8 * HOUR)));
    login_files.fire(host_path);
    login_files.fire(host_path);
    settled().await;
    assert_eq!(token_in(&one_file), "access-2");
    assert_eq!(token_in(&two_file), "access-2");
    assert_eq!(asked(), 4);
    let request = json!({ "boxId": connection.box_id(), "agent": "claude", "accountId": "acct-1", "minValidSeconds": 2700 });
    assert_eq!(json::to_value(&tokens.requests.borrow()[2..]), json!([request, request]));

    // A rewrite that keeps the token (the CLI updating other fields) and one caught mid-write ask nothing.
    let mut updated = json::parse(&host_login("access-2", now + 8 * HOUR)).unwrap();
    updated["claudeAiOauth"]["subscriptionType"] = "max".into();
    login_files.set(host_path, json::stringify(&updated));
    login_files.fire(host_path);
    settled().await;
    login_files.set(host_path, r#"{"claudeAiOauth":{"accessTo"#);
    login_files.fire(host_path);
    settled().await;
    assert_eq!(asked(), 4);

    // The watch ends with the last launch on the account.
    one.close().await;
    assert_eq!(login_files.watching(), [host_path]);
    two.close().await;
    assert!(login_files.watching().is_empty());
}

/// a box login renewed on this machine between the install's grant and its watch is still adopted
#[rt::test]
async fn a_login_renewed_between_the_grant_and_the_watch_is_adopted() {
    let home = box_home(&["claude"]);
    let root = temp_dir("box-root-");
    let connection = redirected_box_connection(box_connection(&home), &root);
    let now = T0;
    let host_home = "/accounts/claude/acct-1/home";
    let login_files = Rc::new(ManualLoginFiles::default());
    // The grant handed out names access-1, but the file already holds its successor.
    login_files.set(&format!("{host_home}/.credentials.json"), host_login("access-2", now + 8 * HOUR));
    let tokens = recording_tokens(grant("access-1", Some(now + 2 * HOUR)));
    let boxes = boxes_on(&root.join("appdir"), connection.clone(), tokens.clone(), recording_sync(), |options| {
        options.now = Some(Rc::new(move || now));
        options.login_files = Some(login_files);
    });
    let launch = boxes.launch(claude_input("t1", &*connection, host_home)).await.unwrap();
    let path = "/box/t1/.credentials.json";
    let (write, broker) = (login_writer(connection.clone(), path, Rc::new(move || now), Some(true)), tokens.clone());
    launch
        .install_credentials(Rc::new(move |handed| {
            let (written, broker) = (write(handed), broker.clone());
            Box::pin(async move {
                written.await?;
                broker.grant.replace(grant("access-2", Some(now + 8 * HOUR)));
                Ok(())
            })
        }))
        .await
        .unwrap();
    launch.refresh_credentials().await.unwrap();
    assert_eq!(token_in(&connection.local_path_of(path)), "access-2");
    assert_eq!(tokens.requests.borrow().len(), 2);
    launch.close().await;
}

/// a box login the API refuses is renewed past that token, once per refused token
#[rt::test]
async fn a_login_the_api_refuses_is_renewed_once_per_refused_token() {
    type Answer = Rc<dyn Fn(Option<&str>) -> Result<AgentTokenGrant>>;
    let home = box_home(&["claude"]);
    let root = temp_dir("box-root-");
    let connection = redirected_box_connection(box_connection(&home), &root);
    let (now, clock) = manual_now(T0);
    let requests: Rc<RefCell<Vec<BoxTokenRequest>>> = Rc::default();
    // `accessToken` as `token` says for the refused one, good for `hours` from the call.
    let answering = |hours: i64, token: fn(Option<&str>) -> &'static str| -> Answer {
        let clock = clock.clone();
        Rc::new(move |rejected| Ok(grant(token(rejected), Some(clock() + hours * HOUR))))
    };
    let answer = Rc::new(RefCell::new(answering(2, |_| "access-1")));
    let tokens = {
        let (requests, answer) = (requests.clone(), answer.clone());
        Rc::new(FnTokens(move |request: &BoxTokenRequest| {
            requests.borrow_mut().push(request.clone());
            let answer = answer.borrow().clone();
            answer(request.rejected_access_token.as_deref())
        }))
    };
    let boxes = boxes_on(&root.join("appdir"), connection.clone(), tokens, recording_sync(), |options| {
        options.now = Some(clock.clone());
        options.login_files = Some(Rc::new(ManualLoginFiles::default()));
    });
    let launch = boxes.launch(claude_input("t1", &*connection, "/accounts/claude/acct-1/home")).await.unwrap();
    let path = "/box/t1/.credentials.json";
    let file_token = || token_in(&connection.local_path_of(path));
    let asked = || requests.borrow().len();
    launch.install_credentials(login_writer(connection.clone(), path, clock.clone(), Some(true))).await.unwrap();
    assert_eq!(asked(), 1);

    // A refusal moments after the file was written is the previous token's: nothing is asked.
    answer.replace(answering(8, |rejected| if rejected == Some("access-1") { "access-2" } else { "access-1" }));
    now.set(now.get() + BOX_TOKEN_REFUSAL_GRACE_MS - 1);
    launch.renew_rejected_login().await.unwrap();
    assert_eq!(asked(), 1);
    assert_eq!(file_token(), "access-1");
    // Later, the CLI reports one refusal per retry: the broker is asked once, told which token was refused.
    now.set(now.get() + 1);
    let (first, second) = (launch.renew_rejected_login(), launch.renew_rejected_login());
    first.await.unwrap();
    second.await.unwrap();
    assert_eq!(file_token(), "access-2");
    assert_eq!(asked(), 2);
    assert_eq!(requests.borrow()[1].rejected_access_token.as_deref(), Some("access-1"));

    // A renewal that fails is asked again on the next refusal.
    answer.replace(Rc::new(|_| Err(BoxDaemonCallError::new("TOKEN_UNAVAILABLE", "Could not reach the sign-in service.", Some(503)).into())));
    now.set(now.get() + BOX_TOKEN_REFUSAL_GRACE_MS);
    assert_eq!(launch_refusal(launch.renew_rejected_login().await).0, "BOX_TOKEN_UNAVAILABLE");
    answer.replace(answering(8, |rejected| if rejected == Some("access-2") { "access-3" } else { "access-2" }));
    launch.renew_rejected_login().await.unwrap();
    assert_eq!(asked(), 4);
    assert_eq!(requests.borrow()[3].rejected_access_token.as_deref(), Some("access-2"));
    assert_eq!(file_token(), "access-3");

    // The broker hands the same token back (its refresh cooldown): the file stays, and further refusals of that token ask nothing more.
    answer.replace(answering(8, |_| "access-3"));
    now.set(now.get() + BOX_TOKEN_REFUSAL_GRACE_MS);
    launch.renew_rejected_login().await.unwrap();
    launch.renew_rejected_login().await.unwrap();
    assert_eq!(asked(), 5);
    assert_eq!(file_token(), "access-3");

    // A closed launch renews nothing.
    launch.close().await;
    answer.replace(answering(8, |_| "access-4"));
    launch.renew_rejected_login().await.unwrap();
    assert_eq!(asked(), 5);
}

/// the box login follows the account's real login file: rewritten in place or replaced by a rename
#[rt::test]
async fn the_box_login_follows_the_accounts_real_login_file() {
    let home = box_home(&["claude"]);
    let root = temp_dir("box-root-");
    let connection = redirected_box_connection(box_connection(&home), &root);
    let now = time::now_ms();
    let host_home = temp_dir("account-home-");
    let host_path = host_home.join(".credentials.json");
    let write_host = |path: &str, access_token: &str, hours: i64| {
        sync::write_file_with(path, host_login(access_token, now + hours * HOUR), WriteFileOptions::new().mode(0o600)).unwrap();
    };
    write_host(&host_path, "access-1", 2);
    let tokens = recording_tokens(grant("access-1", Some(now + 2 * HOUR)));
    let boxes = boxes_on(&root.join("appdir"), connection.clone(), tokens.clone(), recording_sync(), |_| {});
    let launch = boxes.launch(claude_input("t1", &*connection, &host_home)).await.unwrap();
    let path = "/box/t1/.credentials.json";
    // `once(written, token)`.
    let waiting: Rc<RefCell<Vec<(&'static str, Deferred<()>)>>> = Rc::default();
    let once = |token: &'static str| -> Promise<()> {
        let written = Deferred::new();
        waiting.borrow_mut().push((token, written.clone()));
        written.promise()
    };
    let (write, listeners) = (login_writer(connection.clone(), path, Rc::new(move || now), Some(true)), waiting.clone());
    launch
        .install_credentials(Rc::new(move |handed| {
            let (token, written, listeners) = (handed.access_token.clone(), write(handed), listeners.clone());
            Box::pin(async move {
                written.await?;
                for (_, listener) in listeners.borrow().iter().filter(|(wanted, _)| *wanted == token) {
                    listener.resolve(());
                }
                Ok(())
            })
        }))
        .await
        .unwrap();

    tokens.grant.replace(grant("access-2", Some(now + 8 * HOUR)));
    let rewritten = once("access-2");
    write_host(&host_path, "access-2", 8);
    rewritten.await;
    assert_eq!(token_in(&connection.local_path_of(path)), "access-2");

    tokens.grant.replace(grant("access-3", Some(now + 8 * HOUR)));
    let replaced = once("access-3");
    let temporary = format!("{host_path}.tmp");
    write_host(&temporary, "access-3", 8);
    sync::rename(&temporary, &host_path).unwrap();
    replaced.await;
    assert_eq!(token_in(&connection.local_path_of(path)), "access-3");
    launch.close().await;
}

/// a Claude frame refusing the box's login: a 401 retry or the authentication error, nothing else
#[rt::test]
async fn a_claude_frame_refusing_the_boxs_login() {
    let retry = |delay: i64, status: i64, error: &str| {
        json!({
            "type": "system", "subtype": "api_retry", "attempt": 1, "max_retries": 10,
            "retry_delay_ms": delay, "error_status": status, "error": error
        })
    };
    let assistant = |error: &str| json!({ "type": "assistant", "error": error, "message": { "content": [] } });
    for (frame, refusal) in [
        (retry(567, 401, "authentication_failed"), true),
        (retry(567, 401, "unknown"), true),
        (retry(900, 529, "overloaded"), false),
        (retry(900, 429, "rate_limit"), false),
        (assistant("authentication_failed"), true),
        (assistant("rate_limit"), false),
        (json!({ "type": "result", "subtype": "success", "is_error": true, "api_error_status": 401 }), false),
        (Value::Null, false),
    ] {
        assert_eq!(is_box_login_refusal(&frame), refusal, "{frame}");
    }
}

/// a turn's attachments are copied into the box at their mapped path and named by it
#[rt::test]
async fn a_turns_attachments_are_copied_into_the_box() {
    let home = box_home(&["claude"]);
    let root = temp_dir("box-root-");
    let windows = local_box_connection(LocalBoxConnectionOptions {
        paths: Some(BoxPathMap::WindowsPrefix { prefix: r"C:\orq".to_owned() }),
        ..box_options(&home, r"C:\orq\agent\orq-agent.exe")
    });
    let connection = redirected_box_connection(windows, &root);
    let boxes = boxes_on(&root.join("appdir"), connection.clone(), plain_tokens(), recording_sync(), |_| {});
    let input = BoxLaunchInput::new("t1", BoxLaunchAgent::Claude, launch_box(&*connection), account("a", "/accounts/claude/a/home"), "/w/p");
    let launch = boxes.launch(input).await.unwrap();
    let attachments = temp_dir("box-attachments-");
    let file = attachments.write("notes-txt", "the attachment's bytes");
    let (resolved, dir) = (file.clone(), attachments.to_string());
    let host = create_fake_context(|context| {
        context.resolve_attachment_path = Rc::new(move |_, _| {
            let resolved = resolved.clone();
            Box::pin(async move { Ok(resolved) })
        });
        context.attachments_dir = Rc::new(move |_| dir.clone());
    });
    let context = launch.adapter_context(&host.context);
    let in_box = |path: &str| format!(r"C:\orq{}", str16::replace_all(path, "/", r"\"));
    let expected = in_box(&file);
    assert_eq!(context.resolve_attachment_path("t1", "notes-txt").await.unwrap(), expected);
    assert_eq!(context.attachments_dir("t1"), in_box(&attachments));
    assert_eq!(connection.writes(), [expected.clone()]);
    assert_eq!(sync::read_file_to_string(&connection.local_path_of(&expected)).unwrap(), "the attachment's bytes");
}

fn string_map(entries: &[(&str, &str)]) -> IndexMap<String, String> {
    entries.iter().map(|(key, value)| ((*key).to_owned(), (*value).to_owned())).collect()
}

/// bridged MCP servers are registered for the box and go with the launch; secrets stay in the host registry
#[rt::test]
async fn bridged_mcp_servers_are_registered_for_the_box() {
    let home = box_home(&["claude"]);
    let appdir = temp_dir("box-appdir-");
    let connection = box_connection(&home);
    let boxes = boxes_on(&appdir, connection.clone(), plain_tokens(), recording_sync(), |_| {});
    let input = BoxLaunchInput::new("t1", BoxLaunchAgent::Claude, launch_box(&*connection), account("a", "/accounts/claude/a/home"), "/w/p");
    let launch = boxes.launch(input).await.unwrap();
    let http = |name: &str, url: &str| McpServerSpec {
        url: Some(url.to_owned()),
        headers: Some(IndexMap::new()),
        ..McpServerSpec::new(name, McpServerTransport::Http)
    };
    let servers = [
        McpServerSpec {
            command: Some("gh-mcp".to_owned()),
            args: Some(vec!["--stdio".to_owned()]),
            env: Some(string_map(&[("GITHUB_TOKEN", "ghp_secret")])),
            ..McpServerSpec::new("github", McpServerTransport::Stdio)
        },
        http("local-http", "http://127.0.0.1:7777/mcp"),
        http("public", "https://mcp.example.com/mcp"),
    ];
    let plan = launch.bridge_mcp_servers(&servers, BoxMcpBridgeOwner::Launch).await.unwrap();
    assert_eq!(plan.bridged.iter().map(|server| server.name.as_str()).collect::<Vec<_>>(), ["github", "local-http"]);
    assert_eq!(plan.direct.iter().map(|server| server.name.as_str()).collect::<Vec<_>>(), ["public"]);
    let github = &plan.bridged[0];
    assert_eq!(github.command, "/opt/orq-agent");
    assert_eq!(github.args, ["mcp-bridge", &github.server_id]);
    let entry = read_mcp_bridge_entry(&appdir, connection.box_id(), &github.server_id).await.unwrap();
    assert_eq!(
        json::to_value(&entry.target),
        json!({ "transport": "stdio", "command": "gh-mcp", "args": ["--stdio"], "env": { "GITHUB_TOKEN": "ghp_secret" } })
    );
    // Another box cannot name it.
    assert_eq!(read_mcp_bridge_entry(&appdir, "another-box", &github.server_id).await, None);
    launch.close().await;
    assert_eq!(read_mcp_bridge_entry(&appdir, connection.box_id(), &github.server_id).await, None);
    assert!(sync::readdir(&join(&[&appdir, "daemon", "boxes", "mcp-bridge", connection.box_id()])).unwrap().is_empty());
}

/// an MCP registration in flight when the launch closes leaves no entry behind
#[rt::test]
async fn an_mcp_registration_in_flight_when_the_launch_closes_leaves_no_entry() {
    let home = box_home(&["claude"]);
    let appdir = temp_dir("box-appdir-");
    let connection = box_connection(&home);
    let closing: Rc<RefCell<Option<Rc<BoxLaunch>>>> = Rc::default();
    let on_now = closing.clone();
    let boxes = boxes_on(&appdir, connection.clone(), plain_tokens(), recording_sync(), |options| {
        options.now = Some(Rc::new(move || {
            if let Some(launch) = on_now.take() {
                launch.close().detach();
            }
            T0
        }));
    });
    let launch = boxes.launch(claude_input("t1", &*connection, "/accounts/claude/a/home")).await.unwrap();
    // The entry's `createdAt` is read once the registration has begun and before its file is written.
    closing.replace(Some(launch.clone()));
    let github = McpServerSpec {
        command: Some("gh-mcp".to_owned()),
        env: Some(string_map(&[("GITHUB_TOKEN", "ghp_secret")])),
        ..McpServerSpec::new("github", McpServerTransport::Stdio)
    };
    let refused = launch.bridge_mcp_servers(&[github], BoxMcpBridgeOwner::Launch).await;
    assert_eq!(launch_refusal(refused).0, "BOX_UNAVAILABLE");
    assert!(sync::readdir(&join(&[&appdir, "daemon", "boxes", "mcp-bridge", connection.box_id()])).unwrap().is_empty());
}

/// the MCP entries a dead host left are gone before a launch; those of a host that still serves threads stay
#[rt::test]
async fn the_mcp_entries_a_dead_host_left_are_gone_before_a_launch() {
    let home = box_home(&["claude"]);
    let connection = box_connection(&home);
    for other_host_serves in [false, true] {
        let appdir = temp_dir("box-appdir-");
        let server_id = new_mcp_bridge_server_id();
        let target = McpBridgeStdioTarget { command: "gh-mcp".into(), env: string_map(&[("GITHUB_TOKEN", "ghp_secret")]), ..Default::default() };
        let entry = McpBridgeEntry {
            version: MCP_BRIDGE_ENTRY_VERSION,
            box_id: connection.box_id().to_owned(),
            server_id: server_id.clone(),
            name: "github".into(),
            thread_id: "t1".into(),
            target: McpBridgeTarget::Stdio(target),
            created_at: "2027-01-01T00:00:00.000Z".into(),
        };
        write_mcp_bridge_entry(&appdir, &entry).await.unwrap();
        let boxes = boxes_on(&appdir, connection.clone(), plain_tokens(), recording_sync(), |options| {
            options.other_host_serves = other_host_serves;
        });
        let launch = boxes.launch(claude_input("t2", &*connection, "/accounts/claude/a/home")).await.unwrap();
        assert_eq!(read_mcp_bridge_entry(&appdir, connection.box_id(), &server_id).await.is_some(), other_host_serves);
        launch.close().await;
    }
}

/// The end of a Codex turn of `thread_id`, on account `a`.
fn codex_turn_end(thread_id: &str, box_: HostThreadBox, profile: Option<HostThreadProfile>, resume_cursor: Value) -> BoxTurnEnd {
    BoxTurnEnd {
        thread_id: thread_id.to_owned(),
        adapter: AgentAdapterId::Codex,
        cwd: "/w/p".to_owned(),
        box_,
        profile,
        launch_env: None,
        home_path: Some("/accounts/codex/a/home".to_owned()),
        resume_cursor,
    }
}

/// a turn's end mirrors the transcript back and closes the turn's config-change set
#[rt::test]
async fn a_turns_end_mirrors_the_transcript_back() {
    let recorded = recording_sync();
    let done = Deferred::new();
    let ended = done.clone();
    let after: SyncHook = Rc::new(move |op, _| {
        if op == "turnEnded" {
            ended.resolve(());
        }
        Box::pin(async { Ok(()) })
    });
    let sync = Rc::new(HookedSync { recorded: recorded.clone(), before: no_hook(), after });
    let boxes = create_agent_host_boxes(AgentHostBoxesOptions::new("/nonexistent", None, plain_tokens(), sync, Rc::new(Quiet)));
    let connection = local_box_connection(LocalBoxConnectionOptions::default());
    let profile = HostThreadProfile { profile_id: "p".into(), revision: "1".into(), prepared_dir: "/profiles/p/prepared/codex".into() };
    boxes.turn_ended(codex_turn_end("t1", launch_box(&*connection), Some(profile), json!({ "threadId": "codex-thread-9" })));
    done.promise().await;
    let call = |op, detail| RecordedSyncCall { op, box_id: connection.box_id().to_owned(), detail };
    assert_eq!(
        *recorded.calls.borrow(),
        [
            // A Codex profile chat's sessions live in its prepared home.
            call(
                "pullAfterTurn",
                json!({ "agent": "codex", "configRoot": "/profiles/p/prepared/codex", "cwd": "/w/p", "sessionRef": "codex-thread-9" })
            ),
            call("turnEnded", "t1".into()),
        ]
    );
}

/// Keeps its warnings.
#[derive(Default)]
struct Warnings(RefCell<Vec<String>>);
impl AdapterLogger for Warnings {
    fn debug(&self, _message: &str, _detail: Option<LogDetail<'_>>) {}
    fn info(&self, _message: &str, _detail: Option<LogDetail<'_>>) {}
    fn warn(&self, message: &str, _detail: Option<LogDetail<'_>>) {
        self.0.borrow_mut().push(message.to_owned());
    }
    fn error(&self, _message: &str, _detail: Option<LogDetail<'_>>) {}
}

/// a turn's start is marked in the daemon in turn order per thread, and a failing mark holds nothing up
#[rt::test]
async fn a_turns_start_is_marked_in_turn_order() {
    let recorded = recording_sync();
    let warnings = Rc::new(Warnings::default());
    let (end_reached, end_gate) = (Deferred::new(), Deferred::new());
    let (other_thread_marked, second_start) = (Deferred::new(), Deferred::new());
    let before: SyncHook = {
        let (end_reached, end_gate) = (end_reached.clone(), end_gate.clone());
        Rc::new(move |op, _| {
            if op != "turnEnded" {
                return Box::pin(async { Ok(()) });
            }
            end_reached.resolve(());
            let gate = end_gate.promise();
            Box::pin(async move {
                gate.await;
                Ok(())
            })
        })
    };
    let starts = Cell::new(0);
    let after: SyncHook = {
        let (other_thread_marked, second_start) = (other_thread_marked.clone(), second_start.clone());
        Rc::new(move |op, thread_id| {
            let mut outcome = Ok(());
            if op == "turnStarted" && thread_id == "t2" {
                other_thread_marked.resolve(());
            } else if op == "turnStarted" {
                starts.set(starts.get() + 1);
                if starts.get() == 1 {
                    // The first mark fails the way a daemon that predates the op answers.
                    outcome = Err(Error::new("Not a box sync request.").with_code("INVALID_ARGUMENT"));
                } else {
                    second_start.resolve(());
                }
            }
            Box::pin(async move { outcome })
        })
    };
    let sync = Rc::new(HookedSync { recorded: recorded.clone(), before, after });
    let boxes = create_agent_host_boxes(AgentHostBoxesOptions::new("/nonexistent", None, plain_tokens(), sync, warnings.clone()));
    let box_ = launch_box(&*local_box_connection(LocalBoxConnectionOptions::default()));
    let ops = || -> Vec<String> {
        recorded.calls.borrow().iter().map(|call| format!("{} {}", call.op, call.detail.as_str().unwrap_or("…"))).collect()
    };
    let start = |thread_id: &str| boxes.turn_started(BoxTurnStart { thread_id: thread_id.to_owned(), box_: box_.clone() });

    start("t1");
    boxes.turn_ended(codex_turn_end("t1", box_.clone(), None, Value::Null));
    // The next turn starts while the first one's end is still with the daemon.
    start("t1");
    end_reached.promise().await;
    // Another thread's mark does not wait for t1's calls.
    start("t2");
    other_thread_marked.promise().await;
    assert_eq!(ops(), ["turnStarted t1", "pullAfterTurn …", "turnStarted t2"]);
    assert_eq!(warnings.0.borrow().len(), 1, "the failed mark is logged");
    assert_matches_re!(&warnings.0.borrow()[0], "start of a turn of t1");

    end_gate.resolve(());
    second_start.promise().await;
    // The second start's mark lands after the first turn's end, so that end cannot clear it.
    assert_eq!(ops(), ["turnStarted t1", "pullAfterTurn …", "turnStarted t2", "turnEnded t1", "turnStarted t1"]);
}

/// Grok's box overlay carries the login command; the command is quoted for the box's shell
#[rt::test]
async fn groks_box_overlay_carries_the_login_command() {
    let home = box_home(&["grok"]);
    let connection = local_box_connection(box_options(&home, "/var/lib/orq agent/orq-agent"));
    let boxes = boxes_on(&home.join("appdir"), connection.clone(), plain_tokens(), recording_sync(), |_| {});
    let input = BoxLaunchInput::new("t1", BoxLaunchAgent::Grok, launch_box(&*connection), account("acct-7", "/accounts/grok/acct-7/home"), "/w/p");
    let launch = boxes.launch(input).await.unwrap();
    let command = launch.grok_auth_command();
    assert_eq!(command, "'/var/lib/orq agent/orq-agent' token grok --account acct-7");
    let overlay = render_grok_overlay_config(GrokOverlayOptions { auth_provider_command: Some(&command) });
    assert_matches_re!(&overlay, r"\[features\]\nsupport_permission = true");
    assert_matches_re!(&overlay, r#"\[auth\]\nauth_provider_command = "'\/var\/lib\/orq agent\/orq-agent' token grok --account acct-7""#);
    // A host launch's overlay has no [auth] table.
    assert!(!rt::re!(r"\[auth\]").test(&render_grok_overlay_config(GrokOverlayOptions::default())));
}

/// a thread's process an earlier host left running in the box is stopped before its CLI starts again
#[rt::test]
async fn a_leftover_process_is_stopped_before_the_cli_starts_again() {
    let home = box_home(&["claude"]);
    let connection = reattachable_box_connection(box_options(&home, "/opt/orq-agent"));
    let base: Rc<dyn BoxConnection> = connection.clone();
    let detached = |proc_id: &str| {
        base.exec(BoxExecOptions {
            command: rt::process::node_path(),
            args: ["-e", "setInterval(() => {}, 1000)"].map(str::to_owned).into(),
            detach: Some(BoxDetachSpec { proc_id: proc_id.to_owned(), buffer_bytes: None }),
            ..Default::default()
        })
        .unwrap()
    };
    let leftover = detached("agent-claude-t9-old-1");
    let other = detached("agent-claude-t10-old-1");
    assert_eq!(leftover.exit_code(), None);
    // What the sync seams saw of the box when each was called.
    let seen_at_sync: Rc<RefCell<Vec<(&'static str, Vec<String>)>>> = Rc::default();
    let before: SyncHook = {
        let (seen, connection) = (seen_at_sync.clone(), connection.clone());
        Rc::new(move |op, _| {
            seen.borrow_mut().push((op, connection.releases()));
            Box::pin(async { Ok(()) })
        })
    };
    let sync = Rc::new(HookedSync { recorded: recording_sync(), before, after: no_hook() });
    let boxes = boxes_on(&home.join("appdir"), base.clone(), plain_tokens(), sync, |_| {});
    let mut input = BoxLaunchInput::new("t9", BoxLaunchAgent::Claude, launch_box(&*base), account("a", "/accounts/claude/a/home"), "/w/p");
    input.resume_session_ref = Some("session-9".to_owned());
    boxes.launch(input).await.unwrap();
    // Stopped, its exit awaited, and only then released (the box refuses a running one: BUSY), all before the config sync and the transcript push, which
    // the leftover would race.
    let released = vec!["agent-claude-t9-old-1".to_owned()];
    assert_eq!(*seen_at_sync.borrow(), [("ensureSynced", released.clone()), ("pushForResume", released)]);
    let listed = base.request(box_methods::ProcList, BoxNoParams {}, BoxRequestOptions::default()).await.unwrap();
    assert!(!listed.iter().any(|proc| proc.proc_id == "agent-claude-t9-old-1"));
    // Another thread's process is not this launch's to stop.
    assert_eq!(other.exit_code(), None);
    assert_eq!(other.signal_code(), None);
    connection.kill_all().await;
}

/// a box that cannot list its processes fails the start before anything is synced
#[rt::test]
async fn a_box_that_cannot_list_its_processes_fails_the_start() {
    let home = box_home(&["claude"]);
    let base = box_connection(&home);
    let request = base.request.borrow().clone();
    let connection = base.derive();
    connection.request.replace(Rc::new(move |method, params, options| {
        if method == "proc.list" {
            return Box::pin(async { Err(Error::new("link dropped")) });
        }
        request(method, params, options)
    }));
    let sync = recording_sync();
    let boxes = boxes_on(&home.join("appdir"), connection.clone(), plain_tokens(), sync.clone(), |_| {});
    let mut input = BoxLaunchInput::new("t9", BoxLaunchAgent::Claude, launch_box(&*connection), account("a", "/accounts/claude/a/home"), "/w/p");
    input.resume_session_ref = Some("session-9".to_owned());
    let (code, message) = launch_refusal(boxes.launch(input).await);
    assert_eq!(code, "BOX_UNAVAILABLE");
    assert_matches_re!(&message, "link dropped");
    assert_eq!(sync.calls.borrow().len(), 0);
}

/// The context of a Claude box start: attachments under `root`.
fn claude_context(boxes: &Rc<dyn AgentHostBoxes>, root: &str) -> AdapterContext {
    let (boxes, root) = (boxes.clone(), root.to_owned());
    let fake = create_fake_context(|context| {
        context.boxes = Some(boxes);
        context.attachments_dir = Rc::new(move |thread_id| join(&[&root, "attachments", thread_id]));
    });
    fake.context
}
/// `loadProfileLaunch: async () => null`.
fn no_profile() -> LoadBoxProfileLaunch {
    Rc::new(|_| Box::pin(async { Ok(None) }))
}
/// A start of `t1` in `/w/p` on account acct-1, whose config dir (host path) is `config_dir`.
fn claude_start(context: &AdapterContext, connection: &dyn BoxConnection, config_dir: &str, runtime_mode: RuntimeMode) -> PrepareClaudeBoxSessionInput {
    let box_ = launch_box(connection);
    PrepareClaudeBoxSessionInput {
        context: context.clone(),
        start: StartSessionInput {
            project_path: Some("/w/p".to_owned()),
            box_: Some(box_.clone()),
            ..StartSessionInput::new("t1", "/w/p", account("acct-1", config_dir), model("opus"), runtime_mode)
        },
        box_,
        host_env: Env::from([("CLAUDE_CONFIG_DIR".to_owned(), config_dir.to_owned()), ("HOME".to_owned(), "/var/lib/orquester".to_owned())]),
        resume_session_id: None,
        load_profile_launch: no_profile(),
    }
}

/// a Claude chat never overwrites a real login at its box path: not at the start, not on any rewrite
#[rt::test]
async fn a_claude_chat_never_overwrites_a_real_login() {
    let home = box_home(&["claude"]);
    let root = temp_dir("box-root-");
    let (host_home, host_path) = ("/accounts/claude/acct-1/home", "/accounts/claude/acct-1/home/.credentials.json");
    let now = time::now_ms();
    let connection = redirected_box_connection(rooted_reads_box_connection(box_connection(&home), &root.join("box")), &root.join("box"));
    let on_box = connection.local_path_of(host_path);
    let read = || sync::read_file_to_string(&on_box).unwrap();
    let real = json::stringify(&json!({ "claudeAiOauth": { "accessToken": "real", "refreshToken": "REFRESH-MARKER", "expiresAt": now + 8 * HOUR } }));
    let login_files = Rc::new(ManualLoginFiles::default());
    login_files.set(host_path, host_login("access-1", now + 8 * HOUR));
    let tokens = recording_tokens(grant("access-1", Some(now + 8 * HOUR)));
    let boxes = boxes_on(&root.join("appdir"), connection.clone(), tokens.clone(), recording_sync(), |options| {
        options.login_files = Some(login_files.clone());
    });
    let context = claude_context(&boxes, &root);
    let start = || prepare_claude_box_session(claude_start(&context, &*connection, host_home, RuntimeMode::ApprovalRequired));

    mkdirs(&dirname(&on_box));
    sync::write_file(&on_box, &real).unwrap();
    assert_eq!(launch_refusal(start().await).0, "BOX_LOGIN_IN_USE");
    assert_eq!(read(), real);
    assert_eq!(tokens.requests.borrow().len(), 0, "no refresh spent on a login that cannot be written");

    // Ours: replaced as ever, and it carries the marker that says so.
    sync::unlink(&on_box).unwrap();
    start().await.unwrap().launch.close().await;
    assert_eq!(read_json(&on_box)["lentBy"], "orquester");
    let again = start().await.unwrap();
    assert_eq!(token_in(&on_box), "access-1", "our own file does not stop a restart");

    // A real login appears: the host's renewal and a refused token each try to rewrite.
    sync::write_file(&on_box, &real).unwrap();
    login_files.set(host_path, host_login("access-2", now + 8 * HOUR));
    tokens.grant.replace(grant("access-2", Some(now + 8 * HOUR)));
    login_files.fire(host_path);
    again.launch.refresh_credentials().await.unwrap();
    assert_eq!(read(), real);
    let _ = again.launch.renew_rejected_login().await;
    assert_eq!(read(), real);
    again.launch.close().await;
}

/// a Claude box start loads the profile launch through the box: the project's files are the box's, the walk stops at the box's home
#[rt::test]
async fn a_claude_box_start_loads_the_profile_launch_through_the_box() {
    let home = box_home(&["claude"]);
    let root = temp_dir("box-root-");
    // The project's `.mcp.json` exists only in the box; the host path `/w/p` holds nothing.
    root.write("box/w/p/.mcp.json", json::stringify(&json!({ "mcpServers": { "box-only": { "command": "srv" } } })));
    let connection = redirected_box_connection(rooted_reads_box_connection(box_connection(&home), &root.join("box")), &root.join("writes"));
    let boxes = boxes_on(&root.join("appdir"), connection.clone(), plain_tokens(), recording_sync(), |_| {});
    let context = claude_context(&boxes, &root);
    let seen: Rc<RefCell<Vec<(Vec<String>, String)>>> = Rc::default();
    let saw = seen.clone();
    let mut input = claude_start(&context, &*connection, "/accounts/claude/acct-1/home", RuntimeMode::ApprovalRequired);
    input.load_profile_launch = Rc::new(move |project| {
        let saw = saw.clone();
        Box::pin(async move {
            let servers = claude_project_mcp_servers("/w/p", Some(&*project.project_fs)).await;
            saw.borrow_mut().push((servers.into_keys().collect(), project.home));
            Ok(None)
        })
    });
    let session = prepare_claude_box_session(input).await.unwrap();
    assert_eq!(*seen.borrow(), [(vec!["box-only".to_owned()], home.to_string())]);
    assert!(session.profile_launch.is_none(), "a Global thread has none");
    session.launch.close().await;
}

/// a Claude Global box start gives a "Run in box" server its secrets from the host's definition, in the CLI's env only
#[rt::test]
async fn a_run_in_box_server_gets_its_secrets_in_the_clis_env_only() {
    let home = box_home(&["claude"]);
    let root = temp_dir("box-root-");
    let appdir = root.join("appdir");
    // The account's own `.claude.json` on the host (the source of truth; the box's copy has every env value blanked): one server switched to "Run in
    // box", one bridged.
    let config_dir = root.join("accounts/claude/acct-1/home");
    let servers = json!({
        "mcpServers": {
            "local-db": { "type": "stdio", "command": "db-mcp", "args": [], "env": { "DB_PASSWORD": "db-host-secret", "db_password": "db-other-secret" } },
            "remote": { "type": "stdio", "command": "remote-mcp", "args": [], "env": { "REMOTE_TOKEN": "remote-host-secret" } }
        }
    });
    root.write("accounts/claude/acct-1/home/.claude.json", json::stringify(&servers));
    let settings = box_mcp_settings_path(&appdir);
    mkdirs(&dirname(&settings));
    write_json(&settings, &with_run_in_box(&json!({}), "claude", "local-db", true));
    let connection = redirected_box_connection(box_connection(&home), &root.join("box"));
    let boxes = boxes_on(&appdir, connection.clone(), plain_tokens(), recording_sync(), |_| {});
    let context = claude_context(&boxes, &root);
    let session = prepare_claude_box_session(claude_start(&context, &*connection, &config_dir, RuntimeMode::ApprovalRequired)).await.unwrap();
    // The in-box server replaces the box copy's blanked one; its value is a `${VAR}` reference the CLI expands from its own env, never in the config it
    // is handed.
    let local_db = &session.mcp_servers["local-db"];
    assert_eq!(local_db["command"], "db-mcp");
    let value_of = |key: &str| {
        let reference = local_db["env"][key].as_str().unwrap_or_default();
        let variable = rt::re!(r"^\$\{(ORQ_MCP_\d+_E_DB_PASSWORD\w*)\}$").exec(reference).and_then(|found| found.get(1).map(str::to_owned));
        session.env[&variable.unwrap_or_else(|| panic!("a ${{VAR}} reference, got {reference}"))].clone()
    };
    assert_eq!(value_of("DB_PASSWORD"), "db-host-secret");
    assert_eq!(value_of("db_password"), "db-other-secret", "names that differ only in case keep their own values");
    assert!(!json::stringify(&session.mcp_servers).contains("db-host-secret"));
    // The bridged one is `orq-agent mcp-bridge`; its secret stays in the host registry.
    let remote = &session.mcp_servers["remote"];
    assert_eq!((&remote["command"], &remote["args"][0]), (&json!("/opt/orq-agent"), &json!("mcp-bridge")));
    assert!(!json::stringify(&session.env).contains("remote-host-secret"));
    session.launch.close().await;
}

/// a Claude box start as root says the box is a sandbox (IS_SANDBOX=1), so Full access may skip permissions; not as a user
#[rt::test]
async fn a_claude_box_start_as_root_says_the_box_is_a_sandbox() {
    for is_root in [true, false] {
        let home = box_home(&["claude"]);
        let root = temp_dir("box-root-");
        let config_dir = root.join("accounts/claude/acct-1/home");
        sync::mkdir(&config_dir, MkdirOptions::RECURSIVE).unwrap();
        let mut options = box_options(&home, "/opt/orq-agent");
        options.sys.is_root = Some(is_root);
        let connection = redirected_box_connection(local_box_connection(options), &root.join("box"));
        let boxes = boxes_on(&root.join("appdir"), connection.clone(), plain_tokens(), recording_sync(), |_| {});
        let context = claude_context(&boxes, &root);
        let session = prepare_claude_box_session(claude_start(&context, &*connection, &config_dir, RuntimeMode::FullAccess)).await.unwrap();
        assert_eq!(session.env.get("IS_SANDBOX").map(String::as_str), is_root.then_some("1"), "is_root {is_root}");
        session.launch.close().await;
    }
}

/// a CLI refused as too old and then updated in the box is accepted on the next start
#[rt::test]
async fn a_cli_refused_as_too_old_and_then_updated_is_accepted() {
    let home = box_home(&["claude"]);
    let root = temp_dir("box-root-");
    let cli = join(&[&home, ".local", "bin", "claude"]);
    write_executable(&cli, "#!/bin/sh\necho 1.0.0\n");
    let connection = redirected_box_connection(box_connection(&home), &root.join("box"));
    let boxes = boxes_on(&root.join("appdir"), connection.clone(), plain_tokens(), recording_sync(), |_| {});
    let context = claude_context(&boxes, &root);
    let config_dir = root.join("home");
    let start = || prepare_claude_box_session(claude_start(&context, &*connection, &config_dir, RuntimeMode::ApprovalRequired));
    assert_eq!(launch_refusal(start().await).0, "BOX_CLI_VERSION");
    write_executable(&cli, "#!/bin/sh\necho 9.9.9\n");
    start().await.unwrap().launch.close().await;
}

/// a Claude box start expands ${VAR} of an MCP definition from the host's env, in the registry and in a "Run in box" server's env
#[rt::test]
async fn a_claude_box_start_expands_the_references_of_an_mcp_definition() {
    let home = box_home(&["claude"]);
    let root = temp_dir("box-root-");
    let appdir = root.join("appdir");
    let headers = json!({ "Authorization": "Bearer ${API_KEY}", "Other": "${UNSET}" });
    let api = json!({ "type": "http", "url": "${API_BASE:-https://x}/mcp", "headers": headers });
    root.write("home/.claude.json", json::stringify(&json!({ "mcpServers": { "api": api, "in-box": api } })));
    let settings = box_mcp_settings_path(&appdir);
    mkdirs(&dirname(&settings));
    write_json(&settings, &with_run_in_box(&json!({}), "claude", "in-box", true));
    let connection = redirected_box_connection(box_connection(&home), &root.join("box"));
    let boxes = boxes_on(&appdir, connection.clone(), plain_tokens(), recording_sync(), |_| {});
    let context = claude_context(&boxes, &root);
    let mut input = claude_start(&context, &*connection, &root.join("home"), RuntimeMode::ApprovalRequired);
    input.host_env.insert("API_KEY".to_owned(), "host-key".to_owned());
    let session = prepare_claude_box_session(input).await.unwrap();
    let server_id = session.mcp_servers["api"]["args"][1].as_str().unwrap();
    let entry = read_mcp_bridge_entry(&appdir, connection.box_id(), server_id).await.unwrap();
    assert_eq!(
        json::to_value(&entry.target),
        json!({ "transport": "http", "url": "https://x/mcp", "headers": { "Authorization": "Bearer host-key", "Other": "${UNSET}" } })
    );
    assert_eq!(session.env["ORQ_MCP_0_H_AUTHORIZATION"], "Bearer host-key");
    session.launch.close().await;
}
