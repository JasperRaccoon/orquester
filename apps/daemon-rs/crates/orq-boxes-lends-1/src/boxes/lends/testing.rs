//! Port of apps/daemon/src/boxes/lends/testing.ts
//!
//! The world of the lending tests: a real broker and a real box store over a temp appdir, the host's logins in memory ([`FakeFiles`]), and the "VM" a
//! [`local_box_connection`](orq_boxes_client_1::boxes::testing::local_box_connection) writing real files under that appdir. Time is the paused clock of
//! `#[rt::test(paused)]`, set to [`NOW`]; waits go through [`LendWorld::lends`]'s `settled()` drain.
use super::service::{AccountLends, LendAccountRow, LendSession};
use indexmap::IndexSet;
use orq_api_5::api_pkg::{BoxLendAgent, CallerPrincipal};
use orq_boxes_1::boxes::contracts::AgentTokenBroker;
use orq_boxes_client_1::boxes::testing::LocalBoxConnection;
use orq_boxes_github_1::boxes::broker::testing::{FakeFiles, RefreshImpl};
use orq_config_3::config_pkg::StoredBox;
use orq_root_4::boxes::service::registry::StoreBoxRegistry;
use orq_root_4::boxes::service::store::BoxStore;
use rt::events::Emitter;
use rt::testing::TempDir;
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
    todo!()
}

/// A session in the box's project: a Claude chat ("a-chat") with its CLI running. A test changes the fields it wants otherwise.
pub fn session_row(account_id: &str) -> LendSession {
    todo!()
}

/// A host `.credentials.json`, the refresh token being the marker.
pub fn claude_login(access_token: &str, expires_at: i64) -> String {
    todo!()
}

/// A host `auth.json` with an unmistakable refresh token and id token.
pub fn codex_login(label: &str, expires_at: i64) -> String {
    todo!()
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
        todo!()
    }
    /// The account's login file on the host (in memory: [`Self::files`]).
    pub fn host_path(&self, agent: BoxLendAgent, id: &str) -> String {
        todo!()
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
    todo!()
}
