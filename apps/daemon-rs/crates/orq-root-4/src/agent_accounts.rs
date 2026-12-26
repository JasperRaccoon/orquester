//! Port of apps/daemon/src/agent-accounts.ts
use crate::agent_account_identity::ClaudeLoginStatus;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{AgentAccount, AgentAccountsResponse, SetAgentAccountDefaultsRequest};
use orq_config_3::config_pkg::{AgentAccountAgent, AgentAccountRecord, AgentAccountsIndex, create_default_agent_accounts};
use rt::console::Logger;
use rt::events::Emitter;
use rt::time::Timer;
use rt::{Promise, Result};
use std::cell::RefCell;
use std::rc::{Rc, Weak};

/// The agent families with managed (per-account HOME) credentials. The API contract has its own enum of the same strings
/// (`orq_api_5::api_pkg::AgentAccountAgent`).
pub type ManagedAgent = AgentAccountAgent;

rt::string_enum! {
    /// What one refresh attempt did.
    pub enum AccountRefreshOutcome {
        Refreshed = "refreshed",
        InvalidGrant = "invalid-grant",
        /// A live session took the account since the caller's snapshot, so its CLI refreshes and nothing was spent.
        Held = "held",
        /// No such account, no readable credential file, or no refresh token in it.
        Unavailable = "unavailable",
        /// The token endpoint was unreachable or refused for another reason than `invalid_grant` (the refresh token is intact).
        Failed = "failed",
    }
}

/// What [`AgentAccountsService::new`] takes.
#[derive(Clone)]
pub struct AgentAccountsOptions {
    pub index_file: String,
    pub accounts_dir: String,
    /// Daemon HOME: the source of the shared Claude/Codex config seeded into homes.
    pub userhome: String,
    pub now: Rc<dyn Fn() -> i64>,
    pub logger: Option<Rc<dyn Logger>>,
}

/// What [`AgentAccountsService::import_account`] imports: exactly one of `content` (an upload) and `from` (an absolute host path).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportAccountInput {
    pub content: Option<String>,
    pub from: Option<String>,
    pub label: Option<String>,
}

/// What a daemon-driven sign-in learned about the account beyond the credential file: a Claude login's email, which its file
/// never carries.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportAccountIdentity {
    pub email: Option<String>,
}

/// The credential-home environment of a launch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AccountLaunchEnv {
    pub env: IndexMap<String, String>,
    pub unset: Option<Vec<String>>,
    /// The EFFECTIVE account (explicit selection, else the agent's default).
    pub account_id: String,
}

/// Options of [`AgentAccountsService::refresh_now`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RefreshNowOptions {
    /// Refresh even while a host-local session holds the account.
    pub allow_held: bool,
}

/// What [`AgentAccountsService::codex_login`] answers. Never the refresh or id token.
#[derive(Clone, PartialEq, Eq)]
pub struct CodexLogin {
    pub access_token: String,
    pub chatgpt_account_id: Option<String>,
    /// Epoch ms.
    pub expires_at: Option<i64>,
    pub plan: Option<String>,
}

/// The accounts a live session pins right now.
pub type LiveAccountIds = Rc<dyn Fn() -> IndexSet<String>>;

/// The managed agent accounts: their index, their homes, and the single refresher of their logins.
pub struct AgentAccountsService {
    /// `"changed"`, with [`AgentAccountsService::list`] as it is then.
    pub events: Emitter<AgentAccountsResponse>,
    /// For the work that outlives a call (the refresher, a refresh, an account home's sync).
    me: Weak<Self>,
    opts: AgentAccountsOptions,
    index: RefCell<AgentAccountsIndex>,
    login_statuses: RefCell<IndexMap<String, ClaudeLoginStatus>>,
    refresh_timer: RefCell<Option<Timer>>,
    /// Account id → its in-flight refresh, so the hourly loop, the usage path and the box token broker never double-spend one
    /// account's single-use refresh token: a second caller awaits the first one's outcome instead of starting its own.
    refreshing: RefCell<IndexMap<String, Promise<Result<AccountRefreshOutcome>>>>,
    /// [`AgentAccountsService::start_refresher`]'s source, re-read just before a refresh spends an account's single-use refresh
    /// token: a chat (Global or Agent Profile, whose Grok CLI refreshes the same `auth.json` through `GROK_AUTH_PATH`) may have
    /// started since the caller's snapshot.
    live_account_ids: RefCell<Option<LiveAccountIds>>,
    /// Per agent: the tail of its account-home syncs. Two launches (of one account or of two) merge into the same shared dirs, so
    /// their syncs never interleave.
    sync_chains: RefCell<IndexMap<ManagedAgent, Promise<()>>>,
}

impl AgentAccountsService {
    /// No accounts until [`AgentAccountsService::init`].
    pub fn new(opts: AgentAccountsOptions) -> Rc<Self> {
        Rc::new_cyclic(|me| Self {
            events: Emitter::new(),
            me: me.clone(),
            opts,
            index: RefCell::new(create_default_agent_accounts()),
            login_statuses: RefCell::default(),
            refresh_timer: RefCell::default(),
            refreshing: RefCell::default(),
            live_account_ids: RefCell::default(),
            sync_chains: RefCell::default(),
        })
    }

    /// Creates the accounts dir and reads the index (an unreadable one counts as empty).
    pub async fn init(&self) -> Result<()> {
        todo!()
    }

    /// The accounts and the defaults as the API shows them.
    pub fn list(&self) -> AgentAccountsResponse {
        todo!()
    }

    /// Re-read metadata because a running CLI can renew or clear its credentials.
    pub async fn refresh_login_statuses(&self) {
        todo!()
    }

    /// The account `id`, as it is now.
    pub fn get_record(&self, id: &str) -> Option<AgentAccountRecord> {
        self.index.borrow().accounts.iter().find(|account| account.id == id).cloned()
    }

    /// `<accounts dir>/<agent>/<id>/home`, whether or not there is such an account.
    pub fn home_path(&self, agent: &str, id: &str) -> String {
        rt::path::join(&[&self.opts.accounts_dir, agent, id, "home"])
    }

    /// Registers a credential file as a new account with its own home. A refusal is an `AgentAccountError`.
    pub async fn import_account(&self, input: ImportAccountInput, identity: ImportAccountIdentity) -> Result<AgentAccount> {
        todo!()
    }

    /// Deletes the account and its home; an unknown id is a no-op, a home that is not its own an `AgentAccountError`.
    pub async fn remove_account(&self, id: &str) -> Result<()> {
        todo!()
    }

    /// Remove the account homes the index no longer lists.
    ///
    /// Deleting an account removes its home, but a CLI still running under it writes its next transcript line and so re-creates
    /// the path: as a plain directory, not the shared-history link, and with nothing that would ever sync it again (only
    /// registered accounts are synced). Such a home showed up in the conversation list as an account that does not exist.
    ///
    /// Its shared history is first moved into the shared store (only what the store lacks); a home holding a transcript the store
    /// has with DIFFERENT content is left alone and reported, never deleted. Homes of accounts a live session still names
    /// (`in_use`) are skipped. Answers the paths removed.
    pub async fn prune_orphan_homes(&self, in_use: &IndexSet<String>) -> Vec<String> {
        todo!()
    }

    /// Changes the defaults `patch` names; an id that is no account of that agent is an `AgentAccountError`.
    pub async fn set_defaults(&self, patch: SetAgentAccountDefaultsRequest) -> Result<AgentAccountsResponse> {
        todo!()
    }

    /// Resolve the credential-home env for a launch AND the EFFECTIVE account id it pins (explicit selection → per-agent default).
    /// The caller records that effective id on the session so its live account ids reflect the account actually in use: a session
    /// riding the default must not look idle to the refresher. `None` (inherit $HOME, no pin) for a non-managed agent, an explicit
    /// System launch (the `SYSTEM_ACCOUNT_ID` sentinel, which bypasses the default), or when no account resolves.
    pub async fn resolve_launch_env(&self, agent: &str, account_id: Option<&str>) -> Result<Option<AccountLaunchEnv>> {
        todo!()
    }

    /// Records whether the account's login must be renewed by the user.
    pub async fn mark_needs_reauth(&self, id: &str, value: bool) -> Result<()> {
        todo!()
    }

    /// Refreshes the due accounts now and every `REFRESH_INTERVAL_MS`; a second call is a no-op.
    pub fn start_refresher(&self, get_live_account_ids: LiveAccountIds) {
        todo!()
    }

    /// Ends the hourly refresh; a refresh in flight finishes.
    pub fn stop_refresher(&self) {
        let timer = self.refresh_timer.take();
        if let Some(timer) = timer {
            timer.clear();
        }
    }

    /// Refresh one managed account now, for the box token broker (spec 2026-10-19 boxes §7), through the same single refresher,
    /// dedupe and `invalid_grant` → `needsReauth` handling as the hourly loop. `allow_held` lets the refresh go ahead while a
    /// host-local session holds the account; the broker passes it only for a CLI shown to adopt a daemon-refreshed credential file
    /// before it spends its own copy of the refresh token (docs/superpowers/specs/2026-10-19-ephemeral-ai-vms-spikes.md). Starts
    /// now, and finishes whether or not the promise is awaited.
    pub fn refresh_now(&self, agent: ManagedAgent, id: &str, options: RefreshNowOptions) -> Promise<Result<AccountRefreshOutcome>> {
        todo!()
    }

    /// A managed Codex account's current login, read-only, for a daemon-side call to the ChatGPT backend (GPT Image, design
    /// 2026-11-10 §5): the access token, the ChatGPT account id, the token's expiry and the plan its claims name. `None` when the
    /// account is not a Codex one, its home is not its own, or its `auth.json` has no usable access token. Renewing it is
    /// [`AgentAccountsService::refresh_now`]'s alone; the caller never writes the file.
    pub async fn codex_login(&self, id: &str) -> Option<CodexLogin> {
        todo!()
    }

    /// Refresh-and-persist before displaying an idle account's usage, so viewing a rarely-used account never strands an expiring
    /// token. Accounts with a live session are left to their own CLI (that's the single-use-token race gate).
    pub async fn ensure_fresh_for_usage(&self, agent: ManagedAgent, id: &str, live: &IndexSet<String>) -> Result<()> {
        todo!()
    }
}
