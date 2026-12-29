//! Port of apps/daemon/src/boxes/broker/refresh-scheduling.test.ts
//!
//! Refresh scheduling with the real pieces: the session router's host-local account set, `AgentAccountsService`'s
//! single refresher (fetch mocked), and the broker over real files.
use crate::agent_chat::chat_sessions::{ChatSessionCreateInput, ChatSessionManager, ChatSessionManagerOptions};
use crate::agent_chat::session_router::{ChatAwareSessionManager, ChatSessionLifecycle};
use async_trait::async_trait;
use indexmap::IndexSet;
use orq_api_5::api_pkg::{AgentAccount, AgentEventRequest, CreateSessionRequest, RegistryKind, SessionActivity, SessionStatus, SessionSummary};
use orq_boxes_1::boxes::contracts::{AgentTokenBroker, AgentTokenGrant, AgentTokenRequest, BoxAgentId};
use orq_boxes_github_1::boxes::broker::broker::{AgentTokenBrokerDeps, AgentTokenError, AgentTokenErrorCode, TokenBrokerSession, create_agent_token_broker};
use orq_boxes_github_1::boxes::broker::credentials::{CredentialFiles, node_credential_files};
use orq_boxes_github_1::boxes::broker::testing::{broker_world, jwt};
use orq_config_3::config_pkg::AgentChatHome;
use orq_root_1::agent_hooks::{WriteFileAtomicOptions, write_file_atomic};
use orq_root_4::agent_accounts::{
    AccountRefreshOutcome, AgentAccountsOptions, AgentAccountsService, ImportAccountIdentity, ImportAccountInput, ManagedAgent, RefreshNowOptions,
};
use orq_root_6::sessions::{ISessionManager, RenameSessionOptions, SessionLifecycle};
use rt::abort::AbortController;
use rt::events::Subscription;
use rt::fetch::{FetchOverrideGuard, Response, ResponseInit, fetch_fn, override_fetch};
use rt::fs::{self, MkdirOptions};
use rt::json::{self, stringify};
use rt::path::join;
use rt::testing::{TempDir, temp_dir};
use rt::{Deferred, Error, Promise, Result};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::future::Future;
use std::rc::Rc;

const BOX_PROJECT: &str = "/ws/w/p";
const HOST_PROJECT: &str = "/ws/w/host";
/// 2026-10-20T00:00:00Z.
const NOW: i64 = 1_792_454_400_000;

fn pty_row(id: &str, project_path: &str, account_id: &str, status: SessionStatus) -> SessionSummary {
    SessionSummary {
        id: id.into(),
        kind: RegistryKind::Agent,
        ref_id: "claude".into(),
        title: id.into(),
        project_path: project_path.into(),
        cwd: project_path.into(),
        cols: 80,
        rows: 24,
        status,
        order: 0,
        created_at: "2026-10-20T00:00:00.000Z".into(),
        account_id: Some(account_id.into()),
        ..Default::default()
    }
}

/// A PTY backend that only lists rows.
#[derive(Default)]
struct PtyRows {
    lifecycle: SessionLifecycle,
    rows: Vec<SessionSummary>,
    unclaimed: Vec<String>,
}
#[async_trait(?Send)]
impl ISessionManager for PtyRows {
    fn lifecycle(&self) -> &SessionLifecycle {
        &self.lifecycle
    }
    async fn create(&self, _: CreateSessionRequest) -> Result<SessionSummary> {
        unreachable!()
    }
    fn list(&self, _: Option<&str>) -> Vec<SessionSummary> {
        self.rows.clone()
    }
    fn get(&self, _: &str) -> Option<SessionSummary> {
        unreachable!()
    }
    async fn scrollback(&self, _: &str) -> String {
        unreachable!()
    }
    fn activity(&self, _: &str) -> Option<SessionActivity> {
        unreachable!()
    }
    fn agent_event(&self, _: &str, _: &AgentEventRequest) -> bool {
        unreachable!()
    }
    fn input(&self, _: &str, _: &str) {}
    fn resize(&self, _: &str, _: i64, _: i64) {}
    fn rename(&self, _: &str, _: &str, _: RenameSessionOptions) -> Option<SessionSummary> {
        unreachable!()
    }
    fn reorder(&self, _: &str, _: &[String]) {}
    fn close(&self, _: &str) -> bool {
        unreachable!()
    }
    fn close_by_project_prefix(&self, _: &str) {}
    fn subscribe(&self, _: &str, _: Rc<dyn Fn(&str)>, _: Rc<dyn Fn(i64)>) -> Subscription {
        unreachable!()
    }
    fn shutdown(&self) {}
    async fn reattach(&self) -> Result<()> {
        Ok(())
    }
    fn live_account_ids(&self) -> IndexSet<String> {
        self.rows.iter().filter(|row| row.status == SessionStatus::Running).filter_map(|row| row.account_id.clone()).collect()
    }
    fn unclaimed_account_ids(&self) -> IndexSet<String> {
        self.unclaimed.iter().cloned().collect()
    }
    fn persist_index_now(&self) {}
}

struct NoHooks;
#[async_trait(?Send)]
impl ChatSessionLifecycle for NoHooks {
    async fn create(&self, _: CreateSessionRequest) -> Result<SessionSummary> {
        Err(Error::new("not used"))
    }
    fn on_close(&self, _: &str) {}
    fn on_rename(&self, _: &str, _: &str, _: RenameSessionOptions) {}
}

/// A router over a PTY backend that only lists rows, and a real chat backend.
struct Router {
    sessions: Rc<ChatAwareSessionManager>,
    chat: Rc<ChatSessionManager>,
}
fn router(rows: Vec<SessionSummary>) -> Router {
    router_with(rows, vec![])
}
fn router_with(rows: Vec<SessionSummary>, unclaimed: Vec<String>) -> Router {
    let chat = ChatSessionManager::new(ChatSessionManagerOptions::default());
    let sessions = ChatAwareSessionManager::new(Rc::new(PtyRows { rows, unclaimed, ..Default::default() }), chat.clone(), Rc::new(NoHooks));
    sessions.set_box_project_predicate(Rc::new(|path| path == BOX_PROJECT || path.starts_with(&format!("{BOX_PROJECT}/"))));
    Router { sessions, chat }
}
impl Router {
    fn open_chat(&self, id: &str, project_path: &str, account_id: &str) {
        let input = ChatSessionCreateInput {
            id: id.into(),
            ref_id: "codex".into(),
            title: id.into(),
            project_path: project_path.into(),
            cwd: project_path.into(),
            order: 0,
            account_id: account_id.into(),
            home: AgentChatHome::Account,
            ..Default::default()
        };
        self.chat.create(input).unwrap();
    }
}

fn sorted(ids: IndexSet<String>) -> Vec<String> {
    let mut ids: Vec<String> = ids.into_iter().collect();
    ids.sort_unstable();
    ids
}

/// hostLocalAccountIds leaves out box-project sessions; liveAccountIds still counts them as in use
#[test]
fn host_local_account_ids_leaves_out_box_projects_and_live_account_ids_does_not() {
    let r = router(vec![
        pty_row("pty-box", &format!("{BOX_PROJECT}/sub"), "acc-pty-box", SessionStatus::Running),
        pty_row("pty-host", HOST_PROJECT, "acc-pty-host", SessionStatus::Running),
        pty_row("pty-host-exited", HOST_PROJECT, "acc-exited", SessionStatus::Exited),
    ]);
    r.open_chat("chat-box", BOX_PROJECT, "acc-chat-box");
    r.open_chat("chat-host", HOST_PROJECT, "acc-chat-host");
    assert_eq!(sorted(r.sessions.host_local_account_ids()), ["acc-chat-host", "acc-pty-host"]);
    assert_eq!(
        sorted(r.sessions.live_account_ids()),
        ["acc-chat-box", "acc-chat-host", "acc-pty-box", "acc-pty-host"],
        "account removal and the orphan-home sweep still see box sessions"
    );
}

/// the account of a terminal that lost its tab is host-local, so the daemon does not refresh it
#[rt::test]
async fn the_account_of_a_terminal_that_lost_its_tab_is_host_local() {
    let r = router_with(vec![pty_row("pty-host", HOST_PROJECT, "acc-pty-host", SessionStatus::Running)], vec!["acc-unclaimed".into()]);
    assert_eq!(sorted(r.sessions.host_local_account_ids()), ["acc-pty-host", "acc-unclaimed"]);
}

struct Service {
    svc: Rc<AgentAccountsService>,
    accounts_dir: String,
    /// The urls fetched.
    calls: Rc<RefCell<Vec<String>>>,
    _fetch: FetchOverrideGuard,
    _base: TempDir,
}
async fn service<F: Future<Output = Response> + 'static>(answer: impl Fn() -> F + 'static) -> Service {
    rt::time::mock_now(NOW);
    let calls: Rc<RefCell<Vec<String>>> = Rc::default();
    let fetched = calls.clone();
    let fetch = override_fetch(fetch_fn(move |url, _| {
        fetched.borrow_mut().push(url);
        let answer = answer();
        async move { Ok(answer.await) }
    }));
    let base = temp_dir("orq-broker-");
    let accounts_dir = base.join("agent-accounts");
    let svc = AgentAccountsService::new(AgentAccountsOptions {
        index_file: base.join("agent-accounts.json"),
        accounts_dir: accounts_dir.clone(),
        userhome: base.path().into(),
        now: Rc::new(|| NOW),
        logger: None,
    });
    svc.init().await.unwrap();
    Service { svc, accounts_dir, calls, _fetch: fetch, _base: base }
}
impl Service {
    async fn import(&self, content: String, label: Option<&str>) -> AgentAccount {
        let input = ImportAccountInput { content: Some(content), label: label.map(Into::into), ..Default::default() };
        self.svc.import_account(input, ImportAccountIdentity::default()).await.unwrap()
    }
    fn call_count(&self) -> usize {
        self.calls.borrow().len()
    }
    /// The broker over this service and `sessions`; its registry says `box-1` owns [`BOX_PROJECT`].
    fn broker(&self, sessions: &Rc<ChatAwareSessionManager>, files: Rc<dyn CredentialFiles>) -> Rc<dyn AgentTokenBroker> {
        let (listed, held, heard) = (sessions.clone(), sessions.clone(), sessions.clone());
        create_agent_token_broker(AgentTokenBrokerDeps {
            accounts: self.svc.clone(),
            registry: broker_world().deps.registry,
            sessions: Rc::new(move || {
                let row = |row: SessionSummary| TokenBrokerSession { id: row.id, project_path: row.project_path, account_id: row.account_id };
                listed.list(None).into_iter().map(row).collect()
            }),
            host_local_account_ids: Rc::new(move || held.host_local_account_ids()),
            on_sessions_changed: Rc::new(move |listener| {
                let lifecycle = heard.lifecycle();
                let changed = || {
                    let listener = listener.clone();
                    move || listener()
                };
                let (created, updated, exited, closed) = (changed(), changed(), changed(), changed());
                let heard = [
                    lifecycle.created.on(move |_| created()),
                    lifecycle.updated.on(move |_| updated()),
                    lifecycle.exited.on(move |_| exited()),
                    lifecycle.closed.on(move |_| closed()),
                ];
                Subscription::new(move || heard.iter().for_each(Subscription::off))
            }),
            files,
            is_account_lent: Rc::new(|_, _| false),
            now: Some(Rc::new(|| NOW)),
        })
    }
    fn files(&self) -> Rc<dyn CredentialFiles> {
        node_credential_files(&self.accounts_dir)
    }
}

/// `broker.getToken({ boxId: "box-1", … }, new AbortController().signal)`, started.
fn get_token(broker: &Rc<dyn AgentTokenBroker>, agent: BoxAgentId, account_id: &str) -> Promise<Result<AgentTokenGrant>> {
    let (broker, account_id) = (broker.clone(), account_id.to_owned());
    rt::spawn(async move {
        let request = AgentTokenRequest { box_id: "box-1".into(), agent, account_id, min_valid_seconds: None, rejected_access_token: None };
        broker.get_token(request, AbortController::new().signal()).await
    })
}

fn respond(status: u16, body: &Value) -> Response {
    Response::new(stringify(body), ResponseInit::from(status)).unwrap()
}

fn codex_blob(exp_seconds: i64) -> String {
    stringify(&json!({
        "tokens": {
            "access_token": jwt(&json!({ "exp": exp_seconds })),
            "refresh_token": "codex-refresh-SECRET",
            "account_id": "ws-1",
            "id_token": jwt(&json!({ "email": "c@example.com" }))
        }
    }))
}

fn claude_blob(access_token: &str, expires_at: i64) -> String {
    stringify(&json!({
        "claudeAiOauth": { "accessToken": access_token, "refreshToken": "claude-refresh-SECRET", "expiresAt": expires_at, "scopes": ["user:inference"] }
    }))
}

/// When a refresh answered now expires, in seconds.
const FRESH: i64 = NOW / 1000 + 864_000;

/// an account only box chats use is refreshed by the daemon; a host chat on it blocks that
#[rt::test]
async fn an_account_only_box_chats_use_is_refreshed_and_a_host_chat_blocks_that() {
    let s = service(async || respond(200, &json!({ "access_token": jwt(&json!({ "exp": FRESH })), "refresh_token": "NEW-SECRET" }))).await;
    let r = router(vec![]);
    let acct = s.import(codex_blob((NOW + 60_000) / 1000), None).await;
    r.open_chat("chat-box", BOX_PROJECT, &acct.id);

    // The usage path with the router's host-local set (how index.ts calls it).
    s.svc.ensure_fresh_for_usage(ManagedAgent::Codex, &acct.id, &r.sessions.host_local_account_ids()).await.unwrap();
    assert_eq!(s.call_count(), 1, "a box session does not stop the refresh");

    // The refresher's own last-moment re-check reads the same set (`start_refresher`'s source).
    let sessions = r.sessions.clone();
    s.svc.start_refresher(Rc::new(move || sessions.host_local_account_ids()));
    s.svc.stop_refresher();
    r.open_chat("chat-host", HOST_PROJECT, &acct.id);
    let outcome = s.svc.refresh_now(ManagedAgent::Codex, &acct.id, RefreshNowOptions::default()).await.unwrap();
    assert_eq!(outcome, AccountRefreshOutcome::Held, "a host-local holder is the refresher");
    s.svc.ensure_fresh_for_usage(ManagedAgent::Codex, &acct.id, &r.sessions.host_local_account_ids()).await.unwrap();
    assert_eq!(s.calls.borrow().iter().filter(|url| url.contains("auth.openai.com")).count(), 1);
}

/// broker over the real service: concurrent requests and the usage path share one refresh; nothing secret leaves
#[rt::test]
async fn concurrent_requests_and_the_usage_path_share_one_refresh_and_nothing_secret_leaves() {
    let (gate, started) = (Deferred::<()>::new(), Deferred::<()>::new());
    let (open, refresh_started) = (gate.promise(), started.promise());
    let s = service(move || {
        started.resolve(());
        let open = open.clone();
        async move {
            open.await;
            let id_token = jwt(&json!({ "email": "id-SECRET" }));
            let body = json!({ "access_token": jwt(&json!({ "exp": FRESH })), "refresh_token": "codex-refresh-NEW-SECRET", "id_token": id_token });
            respond(200, &body)
        }
    })
    .await;
    let r = router(vec![]);
    let acct = s.import(codex_blob((NOW + 60_000) / 1000), None).await;
    r.open_chat("chat-box", BOX_PROJECT, &acct.id);
    let broker = s.broker(&r.sessions, s.files());

    let requests = [get_token(&broker, BoxAgentId::Codex, &acct.id), get_token(&broker, BoxAgentId::Codex, &acct.id)];
    let (svc, id, held) = (s.svc.clone(), acct.id.clone(), r.sessions.host_local_account_ids());
    let usage = rt::spawn(async move { svc.ensure_fresh_for_usage(ManagedAgent::Codex, &id, &held).await });
    // Every caller is now parked on the one in-flight refresh.
    refresh_started.await;
    gate.resolve(());
    for request in requests {
        let grant = request.await.unwrap();
        assert_eq!(grant.expires_at, Some(FRESH * 1000));
        let shown = json::to_value(&grant);
        assert_eq!(shown["extra"], json!({ "chatgptAccountId": "ws-1" }));
        assert!(!stringify(&shown).contains("SECRET"));
    }
    usage.await.unwrap();
    assert_eq!(s.call_count(), 1, "one refresh grant was posted");
    let auth = join(&[&s.svc.home_path("codex", &acct.id), "auth.json"]);
    let on_disk = json::parse(&fs::read_file_to_string(&auth).await.unwrap()).unwrap();
    assert_eq!(on_disk["tokens"]["refresh_token"], "codex-refresh-NEW-SECRET", "the rotated refresh token stays in the account home");
}

/// invalid_grant: the account is flagged needsReauth and the box gets TOKEN_NEEDS_REAUTH
#[rt::test]
async fn invalid_grant_flags_the_account_and_the_box_gets_token_needs_reauth() {
    let s = service(async || respond(400, &json!({ "error": "invalid_grant" }))).await;
    let r = router(vec![]);
    let acct = s.import(codex_blob((NOW - 60_000) / 1000), None).await;
    r.open_chat("chat-box", BOX_PROJECT, &acct.id);
    let broker = s.broker(&r.sessions, s.files());
    let error = get_token(&broker, BoxAgentId::Codex, &acct.id).await.err().expect("a token was granted");
    let refusal = error.downcast_ref::<AgentTokenError>().unwrap_or_else(|| panic!("expected AgentTokenError, got {error}"));
    assert_eq!((refusal.status, refusal.code), (409, AgentTokenErrorCode::NeedsReauth));
    assert_eq!(s.call_count(), 1);
    assert!(s.svc.get_record(&acct.id).unwrap().needs_reauth);
    assert!(s.svc.list().accounts.iter().find(|account| account.id == acct.id).unwrap().needs_reauth);
}

/// The real files, telling when the watch is armed, when it fired, and when `watched` was first read.
struct SeenFiles {
    files: Rc<dyn CredentialFiles>,
    watched: String,
    armed: Deferred<()>,
    notified: Deferred<()>,
    first_read: Deferred<()>,
}
#[async_trait(?Send)]
impl CredentialFiles for SeenFiles {
    async fn assert_owned_home(&self, agent: BoxAgentId, account_id: &str, home: &str) -> Result<()> {
        self.files.assert_owned_home(agent, account_id, home).await
    }
    async fn read(&self, path: &str) -> Result<Option<String>> {
        let contents = self.files.read(path).await?;
        if path == self.watched {
            self.first_read.resolve(());
        }
        Ok(contents)
    }
    async fn age_of_newest(&self, paths: &[String]) -> Option<i64> {
        self.files.age_of_newest(paths).await
    }
    fn watch(&self, path: &str, on_change: Rc<dyn Fn()>) -> Subscription {
        let notified = self.notified.clone();
        let stop = self.files.watch(
            path,
            Rc::new(move || {
                on_change();
                notified.resolve(());
            }),
        );
        // The real watch has returned with its listener registered.
        self.armed.resolve(());
        stop
    }
}

/// a held Claude account whose CLI holds the refresh lock, over real files: the CLI's rename-replace ends the wait
#[rt::test]
async fn a_held_claude_account_waits_for_the_clis_rename_replace() {
    let s = service(async || respond(500, &json!({}))).await;
    let r = router(vec![]);
    let acct = s.import(claude_blob("claude-access-OLD", NOW + 60_000), Some("L")).await;
    r.open_chat("chat-box", BOX_PROJECT, &acct.id);
    r.open_chat("chat-host", HOST_PROJECT, &acct.id);
    let home = s.svc.home_path("claude", &acct.id);
    // The CLI is refreshing right now.
    fs::mkdir(&join(&[&home, ".oauth_refresh.lock"]), MkdirOptions::default()).await.unwrap();
    let credentials = join(&[&home, ".credentials.json"]);
    let files = Rc::new(SeenFiles {
        files: s.files(),
        watched: credentials.clone(),
        armed: Deferred::new(),
        notified: Deferred::new(),
        first_read: Deferred::new(),
    });
    let broker = s.broker(&r.sessions, files.clone());
    let pending = get_token(&broker, BoxAgentId::Claude, &acct.id);

    // Both the native listener and the old-token read precede the CLI's atomic replacement.
    files.armed.promise().await;
    files.first_read.promise().await;
    let renewed = claude_blob("claude-access-CLI", NOW + 8 * 3_600_000);
    write_file_atomic(&credentials, &renewed, 0o600, true, WriteFileAtomicOptions::default()).await.unwrap();
    files.notified.promise().await;
    assert_eq!(pending.await.unwrap().access_token, "claude-access-CLI");
    assert_eq!(s.call_count(), 0, "the daemon never posted a refresh grant");
}

/// a held Codex account with nothing usable left is renewed through the real account service
#[rt::test]
async fn a_held_codex_account_with_nothing_usable_left_is_renewed_by_the_service() {
    let s =
        service(async || respond(200, &json!({ "access_token": jwt(&json!({ "exp": FRESH })), "refresh_token": "codex-refresh-NEW-SECRET" }))).await;
    let r = router(vec![]);
    let acct = s.import(codex_blob((NOW - 60_000) / 1000), None).await;
    r.open_chat("chat-box", BOX_PROJECT, &acct.id);
    r.open_chat("chat-host", HOST_PROJECT, &acct.id);
    let broker = s.broker(&r.sessions, s.files());
    let grant = get_token(&broker, BoxAgentId::Codex, &acct.id).await.unwrap();
    assert_eq!(grant.expires_at, Some(FRESH * 1000));
    assert_eq!(s.call_count(), 1, "the expired token was renewed by the daemon although a host chat holds it");
}
