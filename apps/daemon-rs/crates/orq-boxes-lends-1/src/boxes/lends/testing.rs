//! Port of apps/daemon/src/boxes/lends/testing.ts
//!
//! The world of the lending tests: a real broker and a real box store over a temp appdir, the host's logins in memory ([`FakeFiles`]), and the "VM" a
//! [`local_box_connection`](orq_boxes_client_1::boxes::testing::local_box_connection) writing real files under that appdir. Time is the paused clock of
//! `#[rt::test(paused)]`, set to [`NOW`]; waits go through [`LendWorld::lends`]'s `settled()` drain.
use super::keeper::token_agent;
use super::service::{AccountLends, AccountLendsDeps, LendAccountRow, LendAccounts, LendSession, has_active_lend};
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{BoxChannelKind, BoxForwardSpec, BoxLendAgent, CallerPrincipal, RegistryKind, SessionStatus, ThreadSessionStatus};
use orq_api_agent_chat_13::api_pkg::agent_chat::principal::AgentPrincipal;
use orq_boxes_1::boxes::contracts::{
    AgentTokenBroker, BoxAgentId, BoxChannelHandler, BoxConnection, BoxForwardOutcome, BoxHub, BoxRawRequestHandler, BoxRegistry, BoxSetForwardsOptions,
    BoxWaitConnectedOptions,
};
use orq_boxes_client_1::boxes::testing::{LocalBoxConnection, LocalBoxConnectionOptions, local_box_connection};
use orq_boxes_github_1::boxes::broker::broker::{
    AgentTokenBrokerDeps, TokenBrokerAccount, TokenBrokerAccounts, TokenBrokerSession, create_agent_token_broker,
};
use orq_boxes_github_1::boxes::broker::credentials::credential_path;
use orq_boxes_github_1::boxes::broker::testing::{FakeFiles, RefreshImpl, claude_creds, jwt, stored_box};
use orq_config_3::config_pkg::{StoredBox, agent_accounts_dir, agent_accounts_file};
use orq_root_4::agent_accounts::{AccountRefreshOutcome, RefreshNowOptions};
use orq_root_4::boxes::service::registry::StoreBoxRegistry;
use orq_root_4::boxes::service::store::{BoxStore, BoxStoreOptions};
use rt::console::{Logger, silent};
use rt::events::{Emitter, Subscription};
use rt::path::join;
use rt::testing::{TempDir, temp_dir};
use rt::time::now_ms;
use rt::{Error, Promise, Result, json};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

pub use orq_boxes_github_1::boxes::broker::testing::{MIN, NOW};

pub const BOX: &str = "box-1";
pub const PROJECT: &str = "/ws/w/p";
pub const HOUR: i64 = 60 * MIN;

/// The markers a test looks for in everything a VM receives.
pub const REFRESH_MARKER: &str = "refresh-SECRET-MARKER";
pub const ID_TOKEN_MARKER: &str = "id-token-SECRET-MARKER";

/// A chat's principal; `project_path` is [`PROJECT`] when `None`.
pub fn chat(thread_id: &str, project_path: Option<&str>) -> CallerPrincipal {
    CallerPrincipal::Agent(AgentPrincipal { thread_id: thread_id.into(), project_path: project_path.unwrap_or(PROJECT).into(), ..Default::default() })
}

/// A session in the box's project: a Claude chat ("a-chat") with its CLI running. A test changes the fields it wants otherwise.
pub fn session_row(account_id: &str) -> LendSession {
    LendSession {
        id: "a-chat".into(),
        kind: RegistryKind::AgentChat,
        ref_id: "claude".into(),
        account_id: Some(account_id.into()),
        project_path: format!("{PROJECT}/sub"),
        status: SessionStatus::Running,
        chat_session_status: Some(ThreadSessionStatus::Ready),
    }
}

/// A host `.credentials.json`, the refresh token being the marker.
pub fn claude_login(access_token: &str, expires_at: i64) -> String {
    claude_creds(access_token, expires_at, Some(REFRESH_MARKER))
}

/// A host `auth.json` with an unmistakable refresh token and id token.
pub fn codex_login(label: &str, expires_at: i64) -> String {
    let claims = json!({ "exp": expires_at.div_euclid(1000), "label": label, "https://api.openai.com/auth": { "chatgpt_account_id": "ws-claim" } });
    json::stringify(&json!({
        "OPENAI_API_KEY": null,
        "auth_mode": "chatgpt",
        "last_refresh": "2026-10-19T00:00:00Z",
        "tokens": {
            "access_token": jwt(&claims),
            "account_id": "ws-1",
            "id_token": ID_TOKEN_MARKER,
            "refresh_token": REFRESH_MARKER,
        },
    }))
}

fn login(agent: BoxLendAgent, label: &str, expires_at: i64) -> String {
    match agent {
        BoxLendAgent::Claude => claude_login(label, expires_at),
        BoxLendAgent::Codex => codex_login(label, expires_at),
    }
}

fn home_path(base: &str, agent: &str, id: &str) -> String {
    join(&[&agent_accounts_dir(base), agent, id, "home"])
}

/// The hub: one connection, and what a test says of its link.
struct Hub {
    connection: Rc<LocalBoxConnection>,
    links: Emitter<(String, bool)>,
}
/// What lending never asks of the hub.
fn unasked<T>() -> Result<T> {
    Err(Error::new("The lending world's hub has no such call."))
}
#[async_trait(?Send)]
impl BoxHub for Hub {
    fn get(&self, box_id: &str) -> Option<Rc<dyn BoxConnection>> {
        (box_id == BOX).then(|| self.connection.clone() as Rc<dyn BoxConnection>)
    }
    async fn wait_connected(&self, _box_id: &str, _options: BoxWaitConnectedOptions) -> Result<Rc<dyn BoxConnection>> {
        unasked()
    }
    async fn issue_bootstrap_token(&self, _box_id: &str, _ttl_ms: i64) -> Result<String> {
        unasked()
    }
    async fn revoke(&self, _box_id: &str) -> Result<()> {
        unasked()
    }
    async fn set_forwards(&self, _box_id: &str, _forwards: Vec<BoxForwardSpec>, _options: BoxSetForwardsOptions) -> Result<Vec<BoxForwardOutcome>> {
        unasked()
    }
    fn handle_raw(&self, _method: &str, _handler: BoxRawRequestHandler) {}
    fn handle_channel(&self, _kind: BoxChannelKind, _handler: BoxChannelHandler) {}
    fn on_connection_change(&self, listener: Rc<dyn Fn(&str, bool)>) -> Subscription {
        self.links.on(move |(box_id, connected)| listener(box_id, *connected))
    }
}

/// The host's accounts, as the broker and lending see them.
struct Accounts {
    base: String,
    rows: Rc<RefCell<Vec<LendAccountRow>>>,
    refresh_calls: Rc<RefCell<Vec<String>>>,
    refresh_impl: Rc<RefCell<RefreshImpl>>,
}
impl TokenBrokerAccounts for Accounts {
    fn get_record(&self, id: &str) -> Option<TokenBrokerAccount> {
        let rows = self.rows.borrow();
        rows.iter().find(|account| account.id == id).map(|account| TokenBrokerAccount { id: account.id.clone(), agent: account.agent.clone() })
    }
    fn home_path(&self, agent: &str, id: &str) -> String {
        home_path(&self.base, agent, id)
    }
    fn refresh_now(&self, agent: BoxAgentId, id: &str, _options: RefreshNowOptions) -> Promise<Result<AccountRefreshOutcome>> {
        self.refresh_calls.borrow_mut().push(id.to_owned());
        let refresh = self.refresh_impl.borrow().clone();
        rt::spawn(refresh(agent, id.to_owned()))
    }
}
impl LendAccounts for Accounts {
    fn list(&self) -> Vec<LendAccountRow> {
        self.rows.borrow().clone()
    }
    fn home_path(&self, agent: &str, id: &str) -> String {
        home_path(&self.base, agent, id)
    }
}

/// Keeps what the service warns of.
struct Warnings(Rc<RefCell<Vec<String>>>);
impl Logger for Warnings {
    fn warn(&self, message: &str) {
        self.0.borrow_mut().push(message.to_owned());
    }
}

/// Everything a lending test touches. Clones share it; the service stops and the appdir goes with the last one.
#[derive(Clone)]
pub struct LendWorld {
    pub base: String,
    pub store: Rc<BoxStore>,
    pub files: Rc<FakeFiles>,
    pub connection: Rc<LocalBoxConnection>,
    pub registry: Rc<StoreBoxRegistry>,
    pub broker: Rc<dyn AgentTokenBroker>,
    pub lends: Rc<AccountLends>,
    /// Editable: `needs_reauth`, new accounts.
    pub accounts: Rc<RefCell<Vec<LendAccountRow>>>,
    pub sessions: Rc<RefCell<Vec<LendSession>>>,
    pub sessions_loaded: Rc<Cell<bool>>,
    pub host_local: Rc<RefCell<IndexSet<String>>>,
    pub closed_chats: Rc<RefCell<IndexSet<String>>>,
    pub refresh_calls: Rc<RefCell<Vec<String>>>,
    /// What the provider answers a refresh with. Default: rewrite the login with a token good for 8 hours.
    pub refresh_impl: Rc<RefCell<RefreshImpl>>,
    pub enabled: Rc<Cell<bool>>,
    /// How often the service asked for `enabled`: a test clears it.
    pub enabled_reads: Rc<Cell<usize>>,
    /// TS `published.count`.
    pub published: Rc<Cell<usize>>,
    pub warnings: Rc<RefCell<Vec<String>>>,
    /// The login index on the "VM".
    pub vm_index_path: String,
    session_listeners: Emitter<()>,
    /// The hub's connection changes.
    links: Emitter<(String, bool)>,
    /// Builds [`Self::new_service`].
    make_service: Rc<dyn Fn() -> Rc<AccountLends>>,
    dir: Rc<TempDir>,
}
impl LendWorld {
    /// The session list changed, as its lifecycle events report.
    pub fn sessions_changed(&self) {
        self.session_listeners.emit(&());
    }
    /// A managed account on the host, with its login.
    pub fn add_account(&self, agent: BoxLendAgent, id: &str, label: &str, expires_at: i64) {
        let row = LendAccountRow { id: id.into(), agent: agent.to_string(), label: label.into(), needs_reauth: false };
        self.accounts.borrow_mut().push(row);
        self.files.texts.borrow_mut().insert(self.host_path(agent, id), login(agent, &format!("{id}-access"), expires_at));
    }
    /// The account's login file on the host (in memory: [`Self::files`]).
    pub fn host_path(&self, agent: BoxLendAgent, id: &str) -> String {
        credential_path(&home_path(&self.base, agent.as_str(), id), token_agent(agent))
    }
    /// The login file on the "VM"; the host's are in memory, so one path means one file.
    pub fn vm_path(&self, agent: BoxLendAgent, id: &str) -> String {
        self.host_path(agent, id)
    }
    /// A file on the "VM"; `None` when it is not there.
    pub async fn read_vm(&self, path: &str) -> Option<String> {
        rt::fs::read_file_to_string(path).await.ok()
    }
    /// The link drops or returns, as the hub reports it.
    pub fn set_connected(&self, connected: bool) {
        self.connection.set_connected(connected);
        self.links.emit(&(BOX.to_owned(), connected));
    }
    /// A new service over the same records, as a daemon restart builds it (not started).
    pub fn new_service(&self) -> Rc<AccountLends> {
        (self.make_service)()
    }
}

/// The world with one connected box ([`BOX`], in [`PROJECT`]) and its service started. `change` edits the box's record before it is stored (TS's
/// `box` overrides).
pub async fn lend_world(change: impl FnOnce(&mut StoredBox)) -> LendWorld {
    rt::time::mock_now(NOW);
    let dir = Rc::new(temp_dir("orq-lends-"));
    let base = dir.path().to_owned();

    let store = BoxStore::new(BoxStoreOptions { base_dir: base.clone(), logger: Some(silent()), now: None });
    store.load().await;
    let mut record = StoredBox { id: BOX.into(), ..stored_box() };
    change(&mut record);
    store.insert(record).await.unwrap_or_else(|error| panic!("the world's box was not stored: {error}"));

    let connection = local_box_connection(LocalBoxConnectionOptions { box_id: Some(BOX.into()), ..Default::default() });
    let links = Emitter::new();
    let hub = Rc::new(Hub { connection: connection.clone(), links: links.clone() });
    let registry = StoreBoxRegistry::new(store.clone(), hub.clone(), Rc::new(IndexMap::new()), Rc::new(now_ms));
    let files = FakeFiles::new();
    let session_listeners: Emitter<()> = Emitter::new();
    let rows: Rc<RefCell<Vec<LendAccountRow>>> = Rc::default();
    let sessions: Rc<RefCell<Vec<LendSession>>> = Rc::default();
    let host_local: Rc<RefCell<IndexSet<String>>> = Rc::default();
    let closed_chats: Rc<RefCell<IndexSet<String>>> = Rc::default();
    let refresh_calls: Rc<RefCell<Vec<String>>> = Rc::default();
    let (enabled, enabled_reads, sessions_loaded) = (Rc::new(Cell::new(true)), Rc::new(Cell::new(0)), Rc::new(Cell::new(true)));
    let published = Rc::new(Cell::new(0));
    let warnings: Rc<RefCell<Vec<String>>> = Rc::default();

    let refresh: RefreshImpl = {
        let (files, calls, base) = (files.clone(), refresh_calls.clone(), base.clone());
        Rc::new(move |agent, id| {
            let (files, label) = (files.clone(), format!("refreshed-{}", calls.borrow().len()));
            let path = credential_path(&home_path(&base, agent.as_str(), &id), agent);
            Box::pin(async move {
                let lent = if agent == BoxAgentId::Claude { BoxLendAgent::Claude } else { BoxLendAgent::Codex };
                files.write(&path, &login(lent, &label, now_ms() + 8 * HOUR));
                Ok(AccountRefreshOutcome::Refreshed)
            })
        })
    };
    let refresh_impl = Rc::new(RefCell::new(refresh));
    let accounts =
        Rc::new(Accounts { base: base.clone(), rows: rows.clone(), refresh_calls: refresh_calls.clone(), refresh_impl: refresh_impl.clone() });
    let on_sessions_changed: Rc<dyn Fn(Rc<dyn Fn()>) -> Subscription> = {
        let listeners = session_listeners.clone();
        Rc::new(move |listener| listeners.on(move |()| listener()))
    };

    let broker = create_agent_token_broker(AgentTokenBrokerDeps {
        accounts: accounts.clone(),
        registry: registry.clone(),
        sessions: {
            let sessions = sessions.clone();
            let row = |session: &LendSession| TokenBrokerSession {
                id: session.id.clone(),
                project_path: session.project_path.clone(),
                account_id: session.account_id.clone(),
            };
            Rc::new(move || sessions.borrow().iter().map(row).collect())
        },
        host_local_account_ids: {
            let host_local = host_local.clone();
            Rc::new(move || host_local.borrow().clone())
        },
        on_sessions_changed: on_sessions_changed.clone(),
        files: files.clone(),
        is_account_lent: {
            let registry = registry.clone();
            Rc::new(move |box_id, account_id| has_active_lend(registry.get(box_id).as_deref(), account_id, now_ms()))
        },
        now: Some(Rc::new(now_ms)),
    });

    let deps = AccountLendsDeps {
        base_dir: base.clone(),
        accounts,
        records: store.clone(),
        registry: registry.clone(),
        hub,
        broker: broker.clone(),
        files: files.clone(),
        sessions: {
            let sessions = sessions.clone();
            Rc::new(move || sessions.borrow().clone())
        },
        on_sessions_changed,
        sessions_loaded: {
            let loaded = sessions_loaded.clone();
            Rc::new(move || loaded.get())
        },
        chat_open: {
            let closed = closed_chats.clone();
            Rc::new(move |thread_id| !closed.borrow().contains(thread_id))
        },
        enabled: {
            let (enabled, reads) = (enabled.clone(), enabled_reads.clone());
            Rc::new(move || {
                reads.set(reads.get() + 1);
                enabled.get()
            })
        },
        publish_changed: {
            let published = published.clone();
            Rc::new(move || published.set(published.get() + 1))
        },
        now: Some(Rc::new(now_ms)),
        logger: Rc::new(Warnings(warnings.clone())),
    };
    let make_service: Rc<dyn Fn() -> Rc<AccountLends>> = {
        let registry = registry.clone();
        Rc::new(move || {
            let service = AccountLends::new(deps.clone());
            registry.set_lend_runtime(service.runtime_of());
            service
        })
    };

    let lends = make_service();
    lends.start().await;
    LendWorld {
        vm_index_path: agent_accounts_file(&base),
        base,
        store,
        files,
        connection,
        registry,
        broker,
        lends,
        accounts: rows,
        sessions,
        sessions_loaded,
        host_local,
        closed_chats,
        refresh_calls,
        refresh_impl,
        enabled,
        enabled_reads,
        published,
        warnings,
        session_listeners,
        links,
        make_service,
        dir,
    }
}
