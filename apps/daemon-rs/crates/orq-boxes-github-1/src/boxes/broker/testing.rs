//! Port of apps/daemon/src/boxes/broker/testing.ts
//!
//! Fakes for the token broker's tests: in-memory credential files with watchers, an accounts service whose refresh is scripted, a
//! registry with one project box, and a session list.
use super::broker::{AgentTokenBrokerDeps, TokenBrokerSession};
use super::credentials::CredentialFiles;
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_boxes_1::boxes::contracts::BoxAgentId;
use orq_config_3::config_pkg::StoredBox;
use orq_root_4::agent_accounts::AccountRefreshOutcome;
use rt::events::{Emitter, Subscription};
use rt::{Error, LocalBoxFuture, Result};
use serde_json::Value;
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
        todo!()
    }

    /// Another process (a host CLI, the refresher) rewrote the file.
    pub fn write(&self, path: &str, text: &str) {
        todo!()
    }
}
#[async_trait(?Send)]
impl CredentialFiles for FakeFiles {
    async fn assert_owned_home(&self, agent: BoxAgentId, account_id: &str, home: &str) -> Result<()> {
        todo!()
    }
    async fn read(&self, path: &str) -> Result<Option<String>> {
        todo!()
    }
    async fn age_of_newest(&self, paths: &[String]) -> Option<i64> {
        todo!()
    }
    fn watch(&self, path: &str, on_change: Rc<dyn Fn()>) -> Subscription {
        todo!()
    }
}

/// A host's `.credentials.json`. `refresh_token`: default `claude-refresh-SECRET`.
pub fn claude_creds(access_token: &str, expires_at: i64, refresh_token: Option<&str>) -> String {
    todo!()
}

/// An unverifiable JWT of `payload`.
pub fn jwt(payload: &Value) -> String {
    todo!()
}

/// A host's Codex `auth.json`. `label` only makes tokens differ: default `a`.
pub fn codex_auth(exp_seconds: i64, label: Option<&str>) -> String {
    todo!()
}

/// A host's Grok `auth.json`.
pub fn grok_auth(key: &str, expires_at: i64) -> String {
    todo!()
}

/// `/appdir/daemon/agent-accounts/<agent>/<id>/home`.
pub fn home_of(agent: BoxAgentId, id: &str) -> String {
    format!("/appdir/daemon/agent-accounts/{agent}/{id}/home")
}

/// The project box `box-1` of `/ws/w/p`. TS's overrides: `StoredBox { id: …, ..stored_box() }`.
pub fn stored_box() -> StoredBox {
    todo!()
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

/// A world with one project box ([`stored_box`]) and nothing else.
pub fn broker_world() -> BrokerWorld {
    todo!()
}

/// Resolves once `predicate()` holds, re-checked on every microtask turn the test hands it (no timers), 200 at most.
pub async fn settle(predicate: impl Fn() -> bool) -> Result<()> {
    todo!()
}
