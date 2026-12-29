//! Port of apps/daemon/src/boxes/broker/testing.ts
//!
//! Fakes for the token broker's tests: in-memory credential files with watchers, an accounts service whose refresh is scripted, a
//! registry with one project box, and a session list.
use super::broker::{AgentTokenBrokerDeps, TokenBrokerAccount, TokenBrokerAccounts, TokenBrokerSession};
use super::credentials::CredentialFiles;
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::BoxSummary;
use orq_boxes_1::boxes::contracts::{BoxAgentId, BoxConnection, BoxRegistry, ProjectLocation};
use orq_config_3::config_pkg::{StoredBox, StoredBoxProject};
use orq_root_4::agent_accounts::{AccountRefreshOutcome, RefreshNowOptions};
use rt::events::{Emitter, Subscription};
use rt::{Error, LocalBoxFuture, Promise, Result, json};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// 2026-10-20T00:00:00.000Z.
pub const NOW: i64 = 1_792_454_400_000;
pub const MIN: i64 = 60_000;

/// In-memory [`CredentialFiles`].
#[derive(Default)]
pub struct FakeFiles {
    pub texts: RefCell<IndexMap<String, String>>,
    /// Path → what [`CredentialFiles::age_of_newest`] says of it.
    pub lock_ages: RefCell<IndexMap<String, i64>>,
    /// What [`CredentialFiles::assert_owned_home`] fails with.
    pub owned_home_error: RefCell<Option<Error>>,
    /// Path → its watchers.
    watchers: RefCell<IndexMap<String, Emitter<()>>>,
}
impl FakeFiles {
    pub fn new() -> Rc<Self> {
        Rc::default()
    }

    /// How many watches `path` has.
    pub fn watcher_count(&self, path: &str) -> usize {
        self.watchers.borrow().get(path).map_or(0, Emitter::listener_count)
    }

    /// Another process (a host CLI, the refresher) rewrote the file.
    pub fn write(&self, path: &str, text: &str) {
        self.texts.borrow_mut().insert(path.to_owned(), text.to_owned());
        self.notify(path);
    }

    /// The CLI is done with its refresh, or gave it up.
    pub fn release_lock(&self, path: &str) {
        self.lock_ages.borrow_mut().shift_remove(path);
        self.notify(path);
    }

    fn notify(&self, path: &str) {
        let watchers = self.watchers.borrow().get(path).cloned();
        if let Some(watchers) = watchers {
            watchers.emit(&());
        }
    }
}
#[async_trait(?Send)]
impl CredentialFiles for FakeFiles {
    async fn assert_owned_home(&self, _agent: BoxAgentId, _account_id: &str, _home: &str) -> Result<()> {
        self.owned_home_error.borrow().clone().map_or(Ok(()), Err)
    }
    async fn read(&self, path: &str) -> Result<Option<String>> {
        Ok(self.texts.borrow().get(path).cloned())
    }
    async fn age_of_newest(&self, paths: &[String]) -> Option<i64> {
        let ages = self.lock_ages.borrow();
        paths.iter().filter_map(|path| ages.get(path).copied()).min()
    }
    fn watch(&self, path: &str, on_change: Rc<dyn Fn()>) -> Subscription {
        self.watchers.borrow_mut().entry(path.to_owned()).or_default().on(move |()| on_change())
    }
}

/// A host's `.credentials.json`. `refresh_token`: default `claude-refresh-SECRET`.
pub fn claude_creds(access_token: &str, expires_at: i64, refresh_token: Option<&str>) -> String {
    json::stringify(&json!({
        "claudeAiOauth": {
            "accessToken": access_token,
            "refreshToken": refresh_token.unwrap_or("claude-refresh-SECRET"),
            "expiresAt": expires_at,
            "refreshTokenExpiresAt": expires_at + 30 * 24 * 60 * MIN,
            "scopes": ["user:inference", "user:profile", "user:sessions:claude_code"],
            "subscriptionType": "max",
            "rateLimitTier": "default_claude_max_20x",
        },
        "mcpOAuth": { "someServer": { "accessToken": "mcp-SECRET", "refreshToken": "mcp-refresh-SECRET" } },
    }))
}

/// An unverifiable JWT of `payload`.
pub fn jwt(payload: &Value) -> String {
    let b64 = |value: &Value| rt::base64::encode_url(json::stringify(value));
    format!("{}.{}.c2lnbmF0dXJl", b64(&json!({ "alg": "RS256" })), b64(payload))
}

/// A host's Codex `auth.json`. `label` only makes tokens differ: default `a`.
pub fn codex_auth(exp_seconds: i64, label: Option<&str>) -> String {
    json::stringify(&json!({
        "OPENAI_API_KEY": null,
        "auth_mode": "chatgpt",
        "last_refresh": "2026-10-19T00:00:00Z",
        "tokens": {
            "access_token": jwt(&json!({
                "exp": exp_seconds,
                "label": label.unwrap_or("a"),
                "https://api.openai.com/auth": { "chatgpt_account_id": "ws-claim" },
            })),
            "account_id": "ws-1",
            "id_token": jwt(&json!({ "email": "codex-id-token-SECRET@example.com" })),
            "refresh_token": "codex-refresh-SECRET",
        },
    }))
}

/// A host's Grok `auth.json`.
pub fn grok_auth(key: &str, expires_at: i64) -> String {
    json::stringify(&json!({
        "https://auth.x.ai::b1a00492-073a-47ea-816f-4c329264a828": {
            "key": key,
            "refresh_token": "grok-refresh-SECRET",
            "expires_at": rt::date::iso(expires_at),
            "email": "g@example.com",
            "oidc_issuer": "https://auth.x.ai",
            "oidc_client_id": "b1a00492-073a-47ea-816f-4c329264a828",
        },
    }))
}

/// `/appdir/daemon/agent-accounts/<agent>/<id>/home`.
pub fn home_of(agent: BoxAgentId, id: &str) -> String {
    format!("/appdir/daemon/agent-accounts/{agent}/{id}/home")
}

/// The project box `box-1` of `/ws/w/p`. TS's overrides: `StoredBox { id: …, ..stored_box() }`.
pub fn stored_box() -> StoredBox {
    StoredBox {
        id: "box-1".into(),
        purpose: "project".into(),
        kind: "linux".into(),
        provider: "hetzner".into(),
        region: "fsn1".into(),
        size: "cx23".into(),
        name: "orq-box-1".into(),
        created_at: "2026-10-19T00:00:00.000Z".into(),
        state: "ready".into(),
        project: Some(Some(StoredBoxProject { workspace: "w".into(), name: "p".into(), path: "/ws/w/p".into(), ..Default::default() })),
        ..Default::default()
    }
}

/// An account of the [`BrokerWorld`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrokerWorldAccount {
    pub id: String,
    pub agent: BoxAgentId,
}

/// One `refresh_now` the broker made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefreshCall {
    pub agent: BoxAgentId,
    pub id: String,
    pub allow_held: bool,
}

/// `(agent, account id)` → what the refresh did.
pub type RefreshImpl = Rc<dyn Fn(BoxAgentId, String) -> LocalBoxFuture<'static, Result<AccountRefreshOutcome>>>;

/// Everything a broker sees, shared with `deps`: change a field and the broker sees it.
#[derive(Clone)]
pub struct BrokerWorld {
    pub deps: AgentTokenBrokerDeps,
    pub files: Rc<FakeFiles>,
    pub sessions: Rc<RefCell<Vec<TokenBrokerSession>>>,
    pub host_local: Rc<RefCell<IndexSet<String>>>,
    pub boxes: Rc<RefCell<IndexMap<String, Rc<StoredBox>>>>,
    pub accounts: Rc<RefCell<IndexMap<String, BrokerWorldAccount>>>,
    /// `boxId accountId` of each account lent to a box.
    pub lent: Rc<RefCell<IndexSet<String>>>,
    pub refresh_calls: Rc<RefCell<Vec<RefreshCall>>>,
    /// What `refresh_now` does; defaults to "rewrite the file with a fresh token and answer refreshed".
    pub refresh_impl: Rc<RefCell<RefreshImpl>>,
    /// Epoch ms; starts at [`NOW`].
    pub clock: Rc<Cell<i64>>,
    session_listeners: Emitter<()>,
}
impl BrokerWorld {
    /// Fires the `on_sessions_changed` listeners.
    pub fn sessions_changed(&self) {
        self.session_listeners.emit(&());
    }
}

struct WorldAccounts {
    accounts: Rc<RefCell<IndexMap<String, BrokerWorldAccount>>>,
    refresh_calls: Rc<RefCell<Vec<RefreshCall>>>,
    refresh_impl: Rc<RefCell<RefreshImpl>>,
}
impl TokenBrokerAccounts for WorldAccounts {
    fn get_record(&self, id: &str) -> Option<TokenBrokerAccount> {
        self.accounts.borrow().get(id).map(|account| TokenBrokerAccount { id: account.id.clone(), agent: account.agent.to_string() })
    }
    fn home_path(&self, agent: &str, id: &str) -> String {
        BoxAgentId::parse(agent).map(|agent| home_of(agent, id)).unwrap_or_default()
    }
    fn refresh_now(&self, agent: BoxAgentId, id: &str, options: RefreshNowOptions) -> Promise<Result<AccountRefreshOutcome>> {
        self.refresh_calls.borrow_mut().push(RefreshCall { agent, id: id.to_owned(), allow_held: options.allow_held });
        let refresh = self.refresh_impl.borrow().clone();
        rt::spawn(refresh(agent, id.to_owned()))
    }
}

struct WorldRegistry {
    boxes: Rc<RefCell<IndexMap<String, Rc<StoredBox>>>>,
}
#[async_trait(?Send)]
impl BoxRegistry for WorldRegistry {
    fn list(&self) -> Vec<Rc<StoredBox>> {
        self.boxes.borrow().values().cloned().collect()
    }
    fn get(&self, box_id: &str) -> Option<Rc<StoredBox>> {
        self.boxes.borrow().get(box_id).cloned()
    }
    /// The broker asks for none.
    fn summary(&self, _box_id: &str) -> Option<BoxSummary> {
        None
    }
    fn locate(&self, path: &str) -> ProjectLocation {
        for record in self.boxes.borrow().values() {
            let Some(Some(project)) = &record.project else { continue };
            let root = &project.path;
            if record.purpose == "project" && !root.is_empty() && (path == root || path.starts_with(&format!("{root}/"))) {
                return ProjectLocation::Box { box_id: record.id.clone(), record: record.clone(), connection: None };
            }
        }
        ProjectLocation::Host
    }
    /// No box of this world is connected; the broker does not ask.
    async fn require_connected(&self, _path: &str) -> Result<Option<Rc<dyn BoxConnection>>> {
        Ok(None)
    }
    fn on_change(&self, _listener: Rc<dyn Fn(&str)>) -> Subscription {
        Subscription::new(|| {})
    }
}

/// A world with one project box ([`stored_box`]) and nothing else.
pub fn broker_world() -> BrokerWorld {
    let files = FakeFiles::new();
    let session_listeners = Emitter::<()>::new();
    let clock = Rc::new(Cell::new(NOW));
    let boxes = Rc::new(RefCell::new(IndexMap::from([("box-1".to_owned(), Rc::new(stored_box()))])));
    let accounts: Rc<RefCell<IndexMap<String, BrokerWorldAccount>>> = Rc::default();
    let sessions: Rc<RefCell<Vec<TokenBrokerSession>>> = Rc::default();
    let host_local: Rc<RefCell<IndexSet<String>>> = Rc::default();
    let lent: Rc<RefCell<IndexSet<String>>> = Rc::default();
    let refresh_calls: Rc<RefCell<Vec<RefreshCall>>> = Rc::default();
    let refresh: RefreshImpl = {
        let (files, clock) = (files.clone(), clock.clone());
        Rc::new(move |agent, id| {
            let (files, clock) = (files.clone(), clock.clone());
            Box::pin(async move {
                let path = super::credentials::credential_path(&home_of(agent, &id), agent);
                let exp = clock.get() + 8 * 60 * MIN;
                let text = match agent {
                    BoxAgentId::Claude => claude_creds("claude-access-NEW", exp, Some("claude-refresh-NEW-SECRET")),
                    BoxAgentId::Codex => codex_auth(exp.div_euclid(1000), Some("new")),
                    BoxAgentId::Grok => grok_auth("grok-access-NEW", exp),
                };
                files.write(&path, &text);
                Ok(AccountRefreshOutcome::Refreshed)
            })
        })
    };
    let refresh_impl = Rc::new(RefCell::new(refresh));
    let deps = AgentTokenBrokerDeps {
        accounts: Rc::new(WorldAccounts { accounts: accounts.clone(), refresh_calls: refresh_calls.clone(), refresh_impl: refresh_impl.clone() }),
        registry: Rc::new(WorldRegistry { boxes: boxes.clone() }),
        sessions: {
            let sessions = sessions.clone();
            Rc::new(move || sessions.borrow().clone())
        },
        host_local_account_ids: {
            let host_local = host_local.clone();
            Rc::new(move || host_local.borrow().clone())
        },
        on_sessions_changed: {
            let listeners = session_listeners.clone();
            Rc::new(move |listener| listeners.on(move |()| listener()))
        },
        files: files.clone(),
        is_account_lent: {
            let lent = lent.clone();
            Rc::new(move |box_id, account_id| lent.borrow().contains(&format!("{box_id} {account_id}")))
        },
        now: Some({
            let clock = clock.clone();
            Rc::new(move || clock.get())
        }),
    };
    BrokerWorld { deps, files, sessions, host_local, boxes, accounts, lent, refresh_calls, refresh_impl, clock, session_listeners }
}

/// Resolves once `predicate()` holds, re-checked on every microtask turn the test hands it (no timers), 200 at most.
pub async fn settle(predicate: impl Fn() -> bool) -> Result<()> {
    for _ in 0..200 {
        if predicate() {
            return Ok(());
        }
        rt::promise::tick().await;
    }
    Err(Error::new("condition never became true"))
}
