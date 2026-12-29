//! Port of apps/daemon/src/agent-accounts.ts
use crate::agent_account_identity::{
    ClaudeLoginStatus, claude_blob_has_tokens, claude_login_status, claude_plan_from_blob, decode_jwt_payload, detect_agent_from_blob, grok_auth_entry,
    parse_codex_identity, parse_codex_plan, parse_grok_identity,
};
use crate::agent_account_paths::{ACCOUNT_ID_PATTERN, ACCOUNT_MARKER, AgentAccountError, assert_owned_account_home, credential_filename};
use crate::agent_account_refresh::{
    CLAUDE_REFRESH_LOCK_STALE_MS, REFRESH_INTERVAL_MS, REFRESH_MARGIN_MS, claude_refresh_lock_paths, merge_claude_refreshed_creds,
    merge_codex_refreshed_tokens, merge_grok_refreshed_auth, refresh_claude_token, refresh_codex_token, refresh_grok_token, select_accounts_to_refresh,
    select_held_accounts_to_refresh,
};
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{self, AgentAccount, AgentAccountsResponse, SYSTEM_ACCOUNT_ID, SetAgentAccountDefaultsRequest};
use orq_config_3::config_pkg::{AgentAccountAgent, AgentAccountRecord, AgentAccountsIndex, create_default_agent_accounts, parse_agent_accounts};
use orq_root_1::agent_hooks::{WriteFileAtomicOptions, write_file_atomic};
use orq_root_1::keyed_queue::KeyedQueue;
use rt::console::Logger;
use rt::events::Emitter;
use rt::fs::{self, CpOptions, MkdirOptions, RmOptions, WriteFileOptions};
use rt::path::{basename, dirname, extname, is_absolute, join};
use rt::time::{Timer, set_interval};
use rt::{Error, LocalBoxFuture, Promise, Result, crypto, date, env, json, re, str16};
use serde_json::{Map, Value, json};
use std::cell::RefCell;
use std::rc::{Rc, Weak};

const CLAUDE_AUTH_ENV_UNSET: &[&str] = &["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "CLAUDE_CODE_OAUTH_TOKEN"];
// A stray host OPENAI_API_KEY makes codex bill the API instead of the managed ChatGPT account; strip it so file-based (auth.json)
// sign-in wins.
const CODEX_AUTH_ENV_UNSET: &[&str] = &["OPENAI_API_KEY"];
// Same rule for grok: XAI_API_KEY switches the CLI to API billing, beating the OAuth login in GROK_HOME/auth.json.
const GROK_AUTH_ENV_UNSET: &[&str] = &["XAI_API_KEY"];

const MANAGED_AGENTS: [ManagedAgent; 3] = [ManagedAgent::Claude, ManagedAgent::Codex, ManagedAgent::Grok];

fn refuse<T>(message: impl Into<String>) -> Result<T> {
    Err(AgentAccountError::new(message).into())
}

async fn read_json(file: &str) -> Result<Value> {
    json::parse(&fs::read_file_to_string(file).await?)
}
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
    /// Records of the index file this version cannot use (an agent a newer one added), written back unchanged.
    unusable_records: RefCell<Vec<Value>>,
    /// Why the index file must not be overwritten in this run, if so.
    read_only_reason: RefCell<Option<String>>,
    login_statuses: RefCell<IndexMap<String, ClaudeLoginStatus>>,
    refresh_timer: RefCell<Option<Timer>>,
    /// Account id → its in-flight refresh, so the hourly loop, the usage path and the box token broker never double-spend one
    /// account's single-use refresh token: a second caller awaits the first one's outcome instead of starting its own.
    refreshing: RefCell<IndexMap<String, Promise<Result<AccountRefreshOutcome>>>>,
    /// Account id → its refreshed login being saved: a deletion waits for it, then removes it with the home.
    saving_logins: RefCell<IndexMap<String, Promise<Result<()>>>>,
    /// Accounts being deleted: a refresh still waiting for its answer saves nothing for them.
    removing: RefCell<IndexSet<String>>,
    /// [`AgentAccountsService::start_refresher`]'s source, re-read just before a refresh spends an account's single-use refresh
    /// token: a chat (Global or Agent Profile, whose Grok CLI refreshes the same `auth.json` through `GROK_AUTH_PATH`) may have
    /// started since the caller's snapshot.
    live_account_ids: RefCell<Option<LiveAccountIds>>,
    /// One account-home sync at a time per agent: two launches (of one account or of two) merge into the same shared dirs, so their
    /// syncs never interleave.
    syncs: KeyedQueue,
}

impl AgentAccountsService {
    /// No accounts until [`AgentAccountsService::init`].
    pub fn new(opts: AgentAccountsOptions) -> Rc<Self> {
        Rc::new_cyclic(|me| Self {
            events: Emitter::new(),
            me: me.clone(),
            opts,
            index: RefCell::new(create_default_agent_accounts()),
            unusable_records: RefCell::default(),
            read_only_reason: RefCell::default(),
            login_statuses: RefCell::default(),
            refresh_timer: RefCell::default(),
            refreshing: RefCell::default(),
            saving_logins: RefCell::default(),
            removing: RefCell::default(),
            live_account_ids: RefCell::default(),
            syncs: KeyedQueue::default(),
        })
    }

    /// Creates the accounts dir and reads the index.
    pub async fn init(&self) -> Result<()> {
        fs::mkdir(&self.opts.accounts_dir, MkdirOptions::RECURSIVE).await?;
        self.load_index().await;
        self.refresh_login_statuses().await;
        Ok(())
    }

    /// A missing file is an empty index. One that is no index at all is moved aside, so the next save does not replace the owner's
    /// only list; one that cannot be read or moved makes the accounts read-only.
    async fn load_index(&self) {
        *self.index.borrow_mut() = create_default_agent_accounts();
        self.unusable_records.borrow_mut().clear();
        *self.read_only_reason.borrow_mut() = None;
        let file = &self.opts.index_file;
        let name = basename(file);
        let text = match fs::read_file_to_string(file).await {
            Ok(text) => text,
            Err(e) if e.code() == Some("ENOENT") => return,
            Err(e) => return self.refuse_writes(format!("{name} could not be read ({})", e.code().unwrap_or("unknown error"))),
        };
        let Err(e) = json::parse(&text).and_then(|value| self.accept_index(&value)) else { return };
        let detail = e.message();
        let aside = format!("{file}.corrupt-{}", date::now_iso().replace([':', '.'], "-"));
        match fs::rename(file, &aside).await {
            Ok(()) => self.warn(&format!("{name} was corrupt ({detail}) and was moved to {aside}; its account homes are kept.")),
            Err(e) => {
                let code = e.code().unwrap_or("unknown error");
                self.refuse_writes(format!("{name} is corrupt ({detail}) and could not be moved aside ({code})"));
            }
        }
    }

    /// Takes every record this version can use; an error when the value is no accounts index.
    fn accept_index(&self, value: &Value) -> Result<()> {
        let Some(file) = value.as_object() else { return Err(Error::new("not a JSON object")) };
        let accounts = match file.get("accounts") {
            None => &[][..],
            Some(Value::Array(accounts)) => accounts,
            Some(_) => return Err(Error::new("accounts is not a list")),
        };
        let mut index = file
            .get("defaults")
            .and_then(|defaults| parse_agent_accounts(&json!({ "defaults": defaults })).ok())
            .unwrap_or_else(create_default_agent_accounts);
        index.extra = file.iter().filter(|(key, _)| !matches!(key.as_str(), "accounts" | "defaults")).map(|(key, value)| (key.clone(), value.clone())).collect();
        let mut unusable = Vec::new();
        for record in accounts {
            match parse_agent_accounts(&json!({ "accounts": [record] })) {
                Ok(parsed) => index.accounts.extend(parsed.accounts),
                Err(_) => unusable.push(record.clone()),
            }
        }
        if !unusable.is_empty() {
            let name = basename(&self.opts.index_file);
            self.warn(&format!("{name}: {} account record(s) this version cannot use are kept as they are.", unusable.len()));
        }
        *self.index.borrow_mut() = index;
        *self.unusable_records.borrow_mut() = unusable;
        Ok(())
    }

    fn refuse_writes(&self, reason: String) {
        self.warn(&format!("{reason}; the agent accounts are read-only until the next start."));
        *self.read_only_reason.borrow_mut() = Some(reason);
    }

    fn assert_writable(&self) -> Result<()> {
        match &*self.read_only_reason.borrow() {
            Some(reason) => refuse(format!("{reason}; the agent accounts are read-only until the next start.")),
            None => Ok(()),
        }
    }

    /// The accounts and the defaults as the API shows them.
    pub fn list(&self) -> AgentAccountsResponse {
        let index = self.index.borrow();
        AgentAccountsResponse {
            accounts: index.accounts.iter().map(|record| self.account_to_api(record)).collect(),
            defaults: api_pkg::AgentAccountDefaults {
                claude: index.defaults.claude.clone(),
                codex: index.defaults.codex.clone(),
                grok: index.defaults.grok.clone(),
            },
        }
    }

    fn account_to_api(&self, record: &AgentAccountRecord) -> AgentAccount {
        let login = self.login_statuses.borrow().get(&record.id).cloned();
        AgentAccount {
            id: record.id.clone(),
            agent: match record.agent {
                ManagedAgent::Claude => api_pkg::AgentAccountAgent::Claude,
                ManagedAgent::Codex => api_pkg::AgentAccountAgent::Codex,
                ManagedAgent::Grok => api_pkg::AgentAccountAgent::Grok,
            },
            label: record.label.clone(),
            email: record.email.clone(),
            plan: record.plan.clone(),
            needs_reauth: record.needs_reauth || login.as_ref().is_some_and(|login| login.needs_reauth),
            login_expires_at: login.and_then(|login| login.login_expires_at),
            created_at: record.created_at.clone(),
            imported_at: record.imported_at.clone(),
        }
    }

    /// Re-read metadata because a running CLI can renew or clear its credentials.
    pub async fn refresh_login_statuses(&self) {
        let ids: Vec<_> = self.index.borrow().accounts.iter().map(|account| account.id.clone()).collect();
        for id in ids {
            self.refresh_login_status(&id).await;
        }
    }

    async fn refresh_login_status(&self, id: &str) {
        let Some(record) = self.get_record(id).filter(|record| record.agent == ManagedAgent::Claude) else { return };
        // An unreadable credential cannot supply a login deadline.
        let parsed = read_json(&join(&[&self.home_path(record.agent.as_str(), id), ".credentials.json"])).await.unwrap_or(Value::Null);
        let login = claude_login_status(&parsed);
        if self.login_statuses.borrow().get(id) == Some(&login) {
            return;
        }
        self.login_statuses.borrow_mut().insert(id.to_owned(), login);
        self.emit_changed();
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
        self.assert_writable()?;
        let raw = read_blob(&input).await?;
        let Ok(parsed) = json::parse(&raw) else { return refuse("Credential file is not valid JSON.") };
        let Some(agent) = detect_agent_from_blob(&parsed) else {
            return refuse("Unrecognized credential file (expected Claude .credentials.json or Codex auth.json).");
        };

        let given = input.label.as_deref().map(str16::trim).filter(|label| !label.is_empty()).map(str::to_owned);
        let filled = |email: &Option<String>| email.clone().filter(|email| !email.is_empty());
        let (label, email, plan) = match agent {
            ManagedAgent::Codex => {
                let email = parse_codex_identity(&parsed).email;
                (given.or_else(|| filled(&email)).unwrap_or_else(|| "Codex account".into()), email, parse_codex_plan(&parsed))
            }
            ManagedAgent::Grok => {
                let email = parse_grok_identity(&parsed).email;
                (given.or_else(|| filled(&email)).unwrap_or_else(|| "Grok account".into()), email, None)
            }
            ManagedAgent::Claude => {
                if !claude_blob_has_tokens(&parsed) {
                    return refuse(
                        "Claude credential file contains no OAuth tokens (probably a stale or logged-out keychain entry). Log in to Claude Code again, or export with `security find-generic-password -s \"Claude Code-credentials\" -a \"$USER\" -w`.",
                    );
                }
                let email = filled(&identity.email);
                let Some(named) = given.or_else(|| email.clone()) else {
                    return refuse("A label is required for Claude accounts (the credentials file has no email).");
                };
                (named, email, claude_plan_from_blob(&parsed))
            }
        };

        let id = crypto::random_uuid();
        let home = self.home_path(agent.as_str(), &id);
        fs::mkdir(&home, MkdirOptions::RECURSIVE).await?;
        fs::chmod(&home, 0o700).await?;
        fs::write_file_with(&join(&[&home, ACCOUNT_MARKER]), &id, WriteFileOptions::new().mode(0o600)).await?;
        assert_owned_account_home(&self.opts.accounts_dir, agent.as_str(), &id, &home).await?;
        fs::write_file_with(&join(&[&home, credential_filename(agent)]), &raw, WriteFileOptions::new().mode(0o600)).await?;

        let now_iso = date::iso((self.opts.now)());
        let record = AgentAccountRecord {
            id: id.clone(),
            agent,
            label,
            email,
            plan,
            needs_reauth: false,
            created_at: now_iso.clone(),
            imported_at: now_iso,
            extra: Map::new(),
        };
        self.index.borrow_mut().accounts.push(record.clone());
        if agent == ManagedAgent::Claude {
            self.login_statuses.borrow_mut().insert(id.clone(), claude_login_status(&parsed));
        }
        {
            let mut index = self.index.borrow_mut();
            if index.defaults.get(agent).is_none() {
                index.defaults.set(agent, Some(id.clone()));
            }
        }
        self.persist().await?;
        self.emit_changed();
        let record = self.get_record(&id).unwrap_or(record);
        Ok(self.account_to_api(&record))
    }

    /// Deletes the account and its home; an unknown id is a no-op, a home that is not its own an `AgentAccountError`.
    pub async fn remove_account(&self, id: &str) -> Result<()> {
        self.assert_writable()?;
        let Some(record) = self.get_record(id) else { return Ok(()) };
        let agent = record.agent.as_str();
        let home = self.home_path(agent, id);
        // Ownership-assert before rm so a swapped/symlinked dir can't redirect the delete.
        if assert_owned_account_home(&self.opts.accounts_dir, agent, id, &home).await.is_err() {
            return refuse(format!("Refusing to remove unverified account home: {id}"));
        }
        self.removing.borrow_mut().insert(id.to_owned());
        let saving = self.saving_logins.borrow().get(id).cloned();
        if let Some(saving) = saving {
            let _ = saving.await;
        }
        let removed = fs::rm(&join(&[&self.opts.accounts_dir, agent, id]), RmOptions::RECURSIVE_FORCE).await;
        self.removing.borrow_mut().shift_remove(id);
        removed?;
        self.login_statuses.borrow_mut().shift_remove(id);
        {
            let mut index = self.index.borrow_mut();
            index.accounts.retain(|account| account.id != id);
            if index.defaults.get(record.agent) == Some(id) {
                index.defaults.set(record.agent, None);
            }
        }
        self.persist().await?;
        self.emit_changed();
        Ok(())
    }

    /// Remove the account homes the index no longer lists.
    ///
    /// Deleting an account removes its home, but a CLI still running under it writes its next transcript line and so re-creates
    /// the path: as a plain directory, not the shared-history link, and with nothing that would ever sync it again (only
    /// registered accounts are synced). Such a home showed up in the conversation list as an account that does not exist.
    ///
    /// Its shared history is first moved into the shared store (only what the store lacks); a home holding a transcript the store
    /// has with DIFFERENT content is left alone and reported, never deleted. So is a home that has its account marker: deleting the
    /// account would have removed the marker, so the index lost the record and the home may hold the only copy of a login. Homes of
    /// accounts a live session still names (`in_use`) are skipped. Answers the paths removed.
    pub async fn prune_orphan_homes(&self, in_use: &IndexSet<String>) -> Vec<String> {
        let mut removed = Vec::new();
        let registered: IndexSet<String> = self.index.borrow().accounts.iter().map(|account| account.id.clone()).collect();
        for agent in MANAGED_AGENTS {
            let family_dir = join(&[&self.opts.accounts_dir, agent.as_str()]);
            for entry in fs::readdir_types(&family_dir).await.unwrap_or_default() {
                let id = entry.name.clone();
                if !entry.is_directory() || registered.contains(&id) || in_use.contains(&id) || !ACCOUNT_ID_PATTERN.test(&id) {
                    continue;
                }
                let dir = join(&[&family_dir, &id]);
                let Some(me) = self.me.upgrade() else { continue };
                let (orphan, name) = (dir.clone(), id.clone());
                let run = self.syncs.run(agent.as_str(), async move { me.prune_orphan_home(agent, &name, &orphan).await });
                match run.await {
                    Ok(true) => removed.push(dir),
                    Ok(false) => {}
                    Err(e) => self.warn(&format!("orphan account home {agent}/{id} not removed: {e}")),
                }
            }
        }
        removed
    }

    /// Whether the home was removed.
    async fn prune_orphan_home(&self, agent: ManagedAgent, id: &str, dir: &str) -> Result<bool> {
        if fs::lstat(&join(&[dir, "home", ACCOUNT_MARKER])).await.is_ok() {
            self.warn(&format!("account home {agent}/{id} kept: no usable record in the index, but it was never deleted"));
            return Ok(false);
        }
        let shared = self.shared_history_dir(agent);
        let own = join(&[dir, "home", &basename(&shared)]);
        if fs::lstat(&own).await.is_ok_and(|stats| stats.is_directory()) {
            if let Some(conflict) = first_differing_file(&own, &shared, "").await? {
                self.warn(&format!("orphan account home {agent}/{id} kept: {conflict} differs from the shared copy"));
                return Ok(false);
            }
            if !self.merge_into(&own, &shared, id).await {
                self.warn(&format!("orphan account home {agent}/{id} kept: not all of its history could be moved"));
                return Ok(false);
            }
        }
        fs::rm(dir, RmOptions::RECURSIVE_FORCE).await?;
        Ok(true)
    }

    /// The shared conversation-history dir every account home of `agent` links to.
    fn shared_history_dir(&self, agent: ManagedAgent) -> String {
        match agent {
            ManagedAgent::Claude => join(&[&self.system_claude_dir(), "projects"]),
            ManagedAgent::Codex => join(&[&self.system_codex_home(), "sessions"]),
            ManagedAgent::Grok => join(&[&self.system_grok_home(), "sessions"]),
        }
    }

    fn warn(&self, line: &str) {
        if let Some(logger) = &self.opts.logger {
            logger.warn(line);
        }
    }

    /// Changes the defaults `patch` names; an id that is no account of that agent is an `AgentAccountError`.
    pub async fn set_defaults(&self, patch: SetAgentAccountDefaultsRequest) -> Result<AgentAccountsResponse> {
        let changes = [(ManagedAgent::Claude, patch.claude), (ManagedAgent::Codex, patch.codex), (ManagedAgent::Grok, patch.grok)];
        self.assert_writable()?;
        let mut defaults = self.index.borrow().defaults.clone();
        for (agent, value) in changes {
            let Some(value) = value else { continue };
            if let Some(id) = &value
                && !self.index.borrow().accounts.iter().any(|account| account.id == *id && account.agent == agent)
            {
                return refuse(format!("No {agent} account with id {id}"));
            }
            defaults.set(agent, value);
        }
        self.index.borrow_mut().defaults = defaults;
        self.persist().await?;
        self.emit_changed();
        Ok(self.list())
    }

    /// Resolve the credential-home env for a launch AND the EFFECTIVE account id it pins (explicit selection → per-agent default).
    /// The caller records that effective id on the session so its live account ids reflect the account actually in use: a session
    /// riding the default must not look idle to the refresher. `None` (inherit $HOME, no pin) for a non-managed agent, an explicit
    /// System launch (the `SYSTEM_ACCOUNT_ID` sentinel, which bypasses the default), or when no account resolves.
    pub async fn resolve_launch_env(&self, agent: &str, account_id: Option<&str>) -> Result<Option<AccountLaunchEnv>> {
        let Some(family) = ManagedAgent::from_name(agent) else { return Ok(None) };
        if account_id == Some(SYSTEM_ACCOUNT_ID) {
            return Ok(None);
        }
        let id = account_id.map(str::to_owned).or_else(|| self.index.borrow().defaults.get(family).map(str::to_owned));
        let Some(id) = id.filter(|id| !id.is_empty()) else { return Ok(None) };
        if self.get_record(&id).is_none_or(|record| record.agent != family) {
            return Ok(None);
        }
        let home = self.home_path(agent, &id);
        assert_owned_account_home(&self.opts.accounts_dir, agent, &id, &home).await?;
        // A bare home (only credentials) is seen as a fresh install: Claude/Codex read onboarding flags, MCP servers, skills/plugins
        // and settings relative to CLAUDE_CONFIG_DIR/CODEX_HOME. Seed the shared, non-credential config from the system home so
        // managed sessions keep them. Best-effort: never block a launch.
        self.serialized_sync(family, &id, &home).await;
        let (name, unset) = match family {
            ManagedAgent::Claude => ("CLAUDE_CONFIG_DIR", CLAUDE_AUTH_ENV_UNSET),
            ManagedAgent::Grok => ("GROK_HOME", GROK_AUTH_ENV_UNSET),
            ManagedAgent::Codex => ("CODEX_HOME", CODEX_AUTH_ENV_UNSET),
        };
        Ok(Some(AccountLaunchEnv {
            env: IndexMap::from([(name.to_owned(), home)]),
            unset: Some(unset.iter().map(|name| (*name).to_owned()).collect()),
            account_id: id,
        }))
    }

    /// `process.env[name] || join(userhome, dir)`: a system config source (the daemon's own HOME).
    fn system_home(&self, name: &str, dir: &str) -> String {
        env::get(name).filter(|home| !home.is_empty()).unwrap_or_else(|| join(&[&self.opts.userhome, dir]))
    }
    /// The `.claude.json` file sits at HOME level unless CLAUDE_CONFIG_DIR relocates it into the config dir.
    fn system_claude_config_file(&self) -> String {
        match env::get("CLAUDE_CONFIG_DIR").filter(|dir| !dir.is_empty()) {
            Some(dir) => join(&[&dir, ".claude.json"]),
            None => join(&[&self.opts.userhome, ".claude.json"]),
        }
    }
    fn system_claude_dir(&self) -> String {
        self.system_home("CLAUDE_CONFIG_DIR", ".claude")
    }
    fn system_codex_home(&self) -> String {
        self.system_home("CODEX_HOME", ".codex")
    }
    fn system_grok_home(&self) -> String {
        self.system_home("GROK_HOME", ".grok")
    }

    /// `sync_account_home`, one at a time per agent: a merge that lists an account's real `commands/` while another sync of the same
    /// account turns it into the shared link would read the shared entries through that link and drop them as "duplicates" of
    /// themselves, and two accounts moving the same name into the shared dir at once would overwrite each other.
    fn serialized_sync(&self, agent: ManagedAgent, account_id: &str, home: &str) -> Promise<()> {
        let Some(me) = self.me.upgrade() else { return Promise::resolved(()) };
        let (account_id, home) = (account_id.to_owned(), home.to_owned());
        self.syncs.run(agent.as_str(), async move {
            if let Err(e) = me.sync_account_home(agent, &account_id, &home).await {
                me.warn(&format!("account home sync failed for {agent}/{account_id}: {e}"));
            }
        })
    }

    async fn sync_account_home(&self, agent: ManagedAgent, account_id: &str, home: &str) -> Result<()> {
        let mine = |name: &str| join(&[home, name]);
        match agent {
            ManagedAgent::Grok => {
                let system = self.system_grok_home();
                let shared = |name: &str| join(&[&system, name]);
                if same_path(home, &system).await {
                    return Ok(()); // the "shared" home IS this account's
                }
                // config.toml carries the critical `[compat.claude] hooks = false` (grok reads Claude-compat surfaces via $HOME, and
                // double-reporting hooks would corrupt session status) plus the enabled-plugins list; trusted_folders keeps the
                // workspace pre-trusted. Both are user/daemon-written and identity-free: share them, like codex's config.toml.
                self.ensure_shared_file_symlink(&shared("config.toml"), &mine("config.toml")).await;
                self.ensure_shared_file_symlink(&shared("trusted_folders.toml"), &mine("trusted_folders.toml")).await;
                // Hook script, plugins and skills are account-agnostic; the daemon's hook installer writes through the symlink,
                // keeping the share intact.
                self.ensure_symlink(&shared("hooks"), &mine("hooks")).await;
                self.ensure_symlink(&shared("plugins"), &mine("plugins")).await;
                self.ensure_symlink(&shared("skills"), &mine("skills")).await;
                // Conversation history: every account sees the same resume list.
                self.ensure_shared_dir_symlink(&shared("sessions"), &mine("sessions"), account_id).await;
                // The global instruction file, slash commands and rules are the owner's and account-agnostic: one
                // copy, edited once, loaded by every account. (`agents/` is deliberately not shared: out of scope.)
                self.ensure_shared_user_file_symlink(&shared("AGENTS.md"), &mine("AGENTS.md"), account_id).await;
                self.ensure_shared_config_dir_symlink(&shared("commands"), &mine("commands"), account_id, None).await;
                self.ensure_shared_config_dir_symlink(&shared("rules"), &mine("rules"), account_id, None).await;
            }
            ManagedAgent::Claude => {
                let system = self.system_claude_dir();
                let shared = |name: &str| join(&[&system, name]);
                self.seed_claude_config(home).await?;
                if same_path(home, &system).await {
                    return Ok(()); // the "shared" home IS this account's
                }
                self.ensure_symlink(&shared("skills"), &mine("skills")).await;
                self.ensure_symlink(&shared("plugins"), &mine("plugins")).await;
                // settings.json (user hooks + permissions + the daemon's managed hook) is account-agnostic (the managed hook command
                // is identical for every home), so share one file. The daemon's hook installer writes THROUGH the symlink
                // (`write_file_atomic` realpaths its target), keeping the share intact.
                self.ensure_shared_file_symlink(&shared("settings.json"), &mine("settings.json")).await;
                // Conversation history lives in projects/: share it so every account sees (and appends to) the same "resume session"
                // list.
                self.ensure_shared_dir_symlink(&shared("projects"), &mine("projects"), account_id).await;
                // The global instructions and slash commands.
                self.ensure_shared_user_file_symlink(&shared("CLAUDE.md"), &mine("CLAUDE.md"), account_id).await;
                self.ensure_shared_config_dir_symlink(&shared("commands"), &mine("commands"), account_id, None).await;
            }
            ManagedAgent::Codex => {
                let system = self.system_codex_home();
                let shared = |name: &str| join(&[&system, name]);
                if same_path(home, &system).await {
                    return Ok(()); // the "shared" home IS this account's
                }
                // config.toml (MCPs, model defaults, project trust) and hooks.json hold no identity (auth.json carries that), so
                // share them live. Both are written by the daemon's hook installer, which follows the symlink.
                self.ensure_shared_file_symlink(&shared("config.toml"), &mine("config.toml")).await;
                self.ensure_shared_file_symlink(&shared("hooks.json"), &mine("hooks.json")).await;
                self.ensure_shared_dir_symlink(&shared("sessions"), &mine("sessions"), account_id).await;
                for marker in [".personality_migration", ".sandbox_migration"] {
                    copy_if_missing(&shared(marker), &mine(marker)).await;
                }
                // User skills. Codex writes its bundled skills into `<CODEX_HOME>/skills/.system` at every start,
                // so an account that has run holds a real `skills/` with at least that in it; the merge drops the account's `.system`
                // when the shared dir has one (Codex re-creates it, through the link, on the next start) and never loses a user skill.
                self.ensure_shared_config_dir_symlink(&shared("skills"), &mine("skills"), account_id, Some(".system")).await;
                // …and the global instruction file, which Codex reads from `$CODEX_HOME/AGENTS.md`.
                self.ensure_shared_user_file_symlink(&shared("AGENTS.md"), &mine("AGENTS.md"), account_id).await;
            }
        }
        Ok(())
    }

    /// Share a user-authored config DIR (Claude/Grok `commands/`, Grok `rules/`, Codex `skills/`).
    ///
    /// - The shared dir is created (0700) when absent, so the link never dangles and an item the owner adds later is seen by every
    ///   account at once. It is only created inside an agent home that exists.
    /// - A real dir already in the account home is merged into the shared one first (`merge_keeping_both`): nothing is ever dropped
    ///   but an identical duplicate; on a name collision both are kept, the account's copy renamed `<name>-<accountId prefix>`.
    ///   `bundled_dir` names a CLI-owned entry that is discarded instead when the shared dir already has it.
    /// - Only a dir the merge emptied is replaced by the link; leftovers (a move that failed) leave the account's dir in place, to be
    ///   tried again.
    /// - A wrong symlink is replaced (removing a link removes no data); a regular file where a dir belongs is left alone.
    async fn ensure_shared_config_dir_symlink(&self, target: &str, link_path: &str, account_id: &str, bundled_dir: Option<&str>) {
        let shared = fs::stat(target).await.ok();
        if shared.as_ref().is_some_and(|shared| !shared.is_directory()) {
            self.warn(&format!("shared config {target} is not a directory; not linking {link_path}"));
            return;
        }
        if shared.is_none() {
            if !fs::stat(&dirname(target)).await.is_ok_and(|parent| parent.is_directory()) {
                return; // agent home not set up
            }
            if let Err(e) = fs::mkdir(target, MkdirOptions::new().mode(0o700)).await
                && e.code() != Some("EEXIST")
            {
                self.warn(&format!("creating shared dir {target} failed: {e}"));
                return;
            }
        }
        if let Ok(st) = fs::lstat(link_path).await {
            if st.is_symbolic_link() {
                if !self.drop_wrong_link(target, link_path).await {
                    return;
                }
            } else if st.is_directory() {
                if same_path(link_path, target).await {
                    return; // the "shared" dir IS this account's (a system home set to it)
                }
                self.merge_keeping_both(link_path, target, account_id, bundled_dir).await;
                if !is_empty_dir(link_path).await {
                    self.warn(&format!("could not merge all of {link_path} into {target}; left in place"));
                    return;
                }
                let _ = fs::rm(link_path, RmOptions::RECURSIVE_FORCE).await;
            } else {
                self.warn(&format!("{link_path} is not a directory; not linking it to {target}"));
                return;
            }
        }
        if let Err(e) = fs::symlink(target, link_path).await {
            self.warn(&format!("shared config dir symlink {link_path} failed: {e}"));
        }
    }

    /// Removes the link at `link_path`; `false` when it already is the shared one.
    async fn drop_wrong_link(&self, target: &str, link_path: &str) -> bool {
        let current = fs::readlink(link_path).await.ok();
        if current.as_deref() == Some(target) {
            return false; // already shared
        }
        self.warn(&format!("replacing the link {link_path} -> {} with the shared {target}", current.as_deref().unwrap_or("?")));
        let _ = fs::rm(link_path, RmOptions::FORCE).await;
        true
    }

    /// Move every entry of the account's `src` dir into the shared `dst` dir, one level deep (a skill dir or a command file is one item:
    /// never merged file-by-file with another item of the same name):
    /// - absent in `dst` → moved;
    /// - present and byte-for-byte identical → the account's duplicate dropped;
    /// - present and different → both kept, the account's renamed `<name>-<id8>` (before the extension for a file:
    ///   `review-1a2b3c4d.md`);
    /// - `bundled_dir` (Codex's `.system`) → the account's copy dropped when `dst` has one, else moved like any other entry.
    async fn merge_keeping_both(&self, src: &str, dst: &str, account_id: &str, bundled_dir: Option<&str>) {
        let Ok(entries) = fs::readdir_types(src).await else { return };
        for e in entries {
            // `src` must still be the account's own real dir: through a link to `dst` every entry would compare equal to itself and be
            // removed as a duplicate.
            if !fs::lstat(src).await.is_ok_and(|stats| stats.is_directory()) {
                return;
            }
            let s = join(&[src, &e.name]);
            let d = join(&[dst, &e.name]);
            let existing = fs::lstat(&d).await.is_ok();
            if existing && same_path(&s, &d).await {
                continue;
            }
            if !existing {
                if let Err(err) = move_entry(&s, &d).await {
                    self.warn(&format!("moving {s} to {d} failed: {err}"));
                }
                continue;
            }
            if Some(e.name.as_str()) == bundled_dir || same_tree(&s, &d).await {
                let _ = fs::rm(&s, RmOptions::RECURSIVE_FORCE).await;
                continue;
            }
            let is_file = !e.is_directory();
            let renamed = free_name(dst, &suffixed_name(&e.name, &format!("-{}", account_prefix(account_id)), is_file), is_file).await;
            let kept = join(&[dst, &renamed]);
            if let Err(err) = move_entry(&s, &kept).await {
                self.warn(&format!("moving {s} to {kept} failed: {err}"));
            }
        }
    }

    /// Share a user-authored config FILE (Claude `CLAUDE.md`, Grok `AGENTS.md`). Unlike `ensure_shared_file_symlink`
    /// (daemon-written files, where a stale home copy is simply replaced) this file is the owner's text, so an account's own copy is
    /// never deleted unread:
    ///
    /// - no shared file yet → the account's file is MOVED to the shared path;
    /// - both exist, identical → the account's duplicate is dropped;
    /// - both exist, different → the shared one wins and the account's is kept beside it as `<name>.account-<id8>.bak` (a name no CLI
    ///   loads).
    ///
    /// The link is made even while the shared file does not exist. That dangling link is deliberate: every CLI reads it as a missing
    /// file (probed on 2026-09-28 against Claude Code 2.1.280 and Grok 1.0.34 with strace: the open/stat answers ENOENT and startup
    /// carries on), and the file appears in every account the moment the owner (or a session, writing through the link) creates it.
    /// Only made inside an agent home that exists.
    async fn ensure_shared_user_file_symlink(&self, target: &str, link_path: &str, account_id: &str) {
        if !fs::stat(&dirname(target)).await.is_ok_and(|parent| parent.is_directory()) {
            return; // agent home not set up
        }
        if let Ok(st) = fs::lstat(link_path).await {
            if st.is_symbolic_link() {
                if !self.drop_wrong_link(target, link_path).await {
                    return;
                }
            } else if st.is_file() {
                if same_path(link_path, target).await {
                    return; // the "shared" file IS this account's
                }
                if let Err(e) = self.merge_user_file(target, link_path, account_id).await {
                    self.warn(&format!("could not merge {link_path} into {target}; left in place: {e}"));
                    return;
                }
            } else {
                self.warn(&format!("{link_path} is not a file; not linking it to {target}"));
                return;
            }
        }
        if let Err(e) = fs::symlink(target, link_path).await {
            self.warn(&format!("shared file symlink {link_path} failed: {e}"));
        }
    }

    async fn merge_user_file(&self, target: &str, link_path: &str, account_id: &str) -> Result<()> {
        // Followed: a shared file that is itself a link (a dotfiles repo) counts as the file it names.
        if fs::stat(target).await.is_err() {
            // Never onto a dangling link at `target`: move_entry refuses an existing name.
            return move_entry(link_path, target).await;
        }
        if same_file_content(link_path, target).await {
            return fs::rm(link_path, RmOptions::FORCE).await;
        }
        let dir = dirname(target);
        let backup = free_name(&dir, &format!("{}.account-{}.bak", basename(target), account_prefix(account_id)), true).await;
        let backup = join(&[&dir, &backup]);
        move_entry(link_path, &backup).await?;
        self.warn(&format!("{link_path} differed from the shared {target}; the account's copy was kept as {backup}"));
        Ok(())
    }

    /// Share a conversation-history DIR (Claude projects/, Codex sessions/). If the home already has its own, best-effort merge its
    /// contents into the shared store ([`Self::merge_into`]), then replace it with the symlink.
    async fn ensure_shared_dir_symlink(&self, target: &str, link_path: &str, account_id: &str) {
        if fs::lstat(target).await.is_err() {
            return; // no shared store yet
        }
        if let Ok(st) = fs::lstat(link_path).await {
            if st.is_symbolic_link() {
                if fs::readlink(link_path).await.is_ok_and(|current| current == target) {
                    return; // already shared
                }
                let _ = fs::rm(link_path, RmOptions::FORCE).await;
            } else if st.is_directory() {
                if same_path(link_path, target).await {
                    return; // the "shared" store IS this account's
                }
                self.merge_into(link_path, target, account_id).await;
                if !is_empty_dir(link_path).await {
                    return; // un-mergeable leftovers: leave as-is
                }
                let _ = fs::rm(link_path, RmOptions::RECURSIVE_FORCE).await;
            } else {
                return; // a regular file where a dir is expected: leave it
            }
        }
        if let Err(e) = fs::symlink(target, link_path).await {
            self.warn(&format!("shared dir symlink {link_path} failed: {e}"));
        }
    }

    /// Seed `<home>/.claude.json`. First seed copies the system config minus identity (oauthAccount/userID) with onboarding forced true;
    /// later launches only refresh the MCP list, preserving the identity/state Claude has since written.
    async fn seed_claude_config(&self, home: &str) -> Result<()> {
        let Ok(sys) = read_json(&self.system_claude_config_file()).await else { return Ok(()) }; // no system config to seed from
        let home_file = join(&[home, ".claude.json"]);
        let existing = match fs::read_file_to_string(&home_file).await {
            Ok(text) if str16::trim(&text).is_empty() => Some(Value::Null),
            Ok(text) => json::parse(&text).ok().filter(Value::is_object),
            Err(error) if error.code() == Some("ENOENT") => Some(Value::Null), // first seed
            Err(_) => None,
        };
        // It holds the account's identity: never seeded over, and the error is not logged, since a parser's quotes the file.
        let Some(existing) = existing else {
            self.warn(&format!("{home_file} could not be read as a JSON object, so it was left as it is."));
            return Ok(());
        };
        let mut next = Map::new();
        if existing.as_object().is_none_or(Map::is_empty) {
            json::spread(&mut next, &sys);
            json::delete(&mut next, "oauthAccount");
            json::delete(&mut next, "userID");
        } else {
            json::spread(&mut next, &existing);
            let servers = |config: &Value| config.get("mcpServers").filter(|servers| !servers.is_null()).cloned();
            next.insert("mcpServers".into(), servers(&sys).or_else(|| servers(&existing)).unwrap_or_else(|| json!({})));
        }
        next.insert("hasCompletedOnboarding".into(), json!(true));
        let serialized = json::stringify(&next);
        if json::stringify(&existing) == serialized {
            return Ok(()); // idempotent: no write churn
        }
        write_file_atomic(&home_file, &serialized, 0o600, true, WriteFileAtomicOptions::default()).await
    }

    async fn ensure_symlink(&self, target: &str, link_path: &str) {
        if fs::lstat(link_path).await.is_ok() {
            return; // already present (symlink or real dir): leave it
        }
        if fs::lstat(target).await.is_err() {
            return; // only link to something that exists
        }
        if let Err(e) = fs::symlink(target, link_path).await {
            self.warn(&format!("symlink {link_path} failed: {e}"));
        }
    }

    /// Recursively move everything from `src` into `dst`: move whole entries the store lacks, and for a directory that exists on both
    /// sides recurse so differently-named session files inside a shared project dir all land in the store. Any other same-named entry stays
    /// as the store has it: an identical one is dropped from `src`, and one that differs is kept beside the store's as
    /// `<name>.account-<id8>.bak`. An entry the store links to stays. A directory with an entry that was not moved is kept. Answers
    /// whether everything was moved.
    fn merge_into<'a>(&'a self, src: &'a str, dst: &'a str, account_id: &'a str) -> LocalBoxFuture<'a, bool> {
        Box::pin(async move {
            let Ok(entries) = fs::readdir_types(src).await else { return false };
            let _ = fs::mkdir(dst, MkdirOptions::RECURSIVE).await;
            let mut moved = true;
            for e in entries {
                let s = join(&[src, &e.name]);
                let d = join(&[dst, &e.name]);
                match fs::lstat(&d).await {
                    // Move the whole entry.
                    Err(_) => {
                        if let Err(error) = move_entry(&s, &d).await {
                            self.warn(&format!("moving {s} to {d} failed: {error}"));
                            moved = false;
                        }
                    }
                    Ok(stats) if e.is_directory() && stats.is_directory() => {
                        if self.merge_into(&s, &d, account_id).await {
                            let _ = fs::rm(&s, RmOptions::RECURSIVE_FORCE).await; // drop the emptied subtree
                        } else {
                            moved = false;
                        }
                    }
                    Ok(_) if same_tree(&s, &d).await => {
                        let _ = fs::rm(&s, RmOptions::FORCE).await;
                    }
                    // The store's entry is a link to this one: moving it would break the link.
                    Ok(stats) if stats.is_symbolic_link() && same_path(&s, &d).await => moved = false,
                    Ok(_) => {
                        let name = format!("{}.account-{}.bak", e.name, account_prefix(account_id));
                        let backup = join(&[dst, &free_name(dst, &name, true).await]);
                        match move_entry(&s, &backup).await {
                            Ok(()) => self.warn(&format!("{s} differed from the shared {d}; the account's copy was kept as {backup}")),
                            Err(error) => {
                                self.warn(&format!("moving {s} to {backup} failed: {error}"));
                                moved = false;
                            }
                        }
                    }
                }
            }
            moved
        })
    }

    /// Like `ensure_symlink`, but for daemon-written shared config FILES (settings.json, config.toml, hooks.json): replace a stale
    /// regular file or wrong symlink so the home always points at the single shared source. Never touches a directory.
    async fn ensure_shared_file_symlink(&self, target: &str, link_path: &str) {
        if fs::lstat(target).await.is_err() {
            return; // no system file to share yet
        }
        if let Ok(st) = fs::lstat(link_path).await {
            if st.is_symbolic_link() && fs::readlink(link_path).await.is_ok_and(|current| current == target) {
                return; // already correct
            }
            if st.is_directory() {
                return; // never replace a directory
            }
            let _ = fs::rm(link_path, RmOptions::FORCE).await;
        }
        if let Err(e) = fs::symlink(target, link_path).await {
            self.warn(&format!("shared symlink {link_path} failed: {e}"));
        }
    }

    /// Records whether the account's login must be renewed by the user.
    pub async fn mark_needs_reauth(&self, id: &str, value: bool) -> Result<()> {
        {
            let mut index = self.index.borrow_mut();
            match index.accounts.iter_mut().find(|account| account.id == id) {
                Some(record) if record.needs_reauth != value => record.needs_reauth = value,
                _ => return Ok(()),
            }
        }
        self.persist().await?;
        self.emit_changed();
        Ok(())
    }

    /// Refreshes the due accounts now and every `REFRESH_INTERVAL_MS`; a second call is a no-op.
    pub fn start_refresher(&self, get_live_account_ids: LiveAccountIds) {
        if self.refresh_timer.borrow().is_some() {
            return;
        }
        *self.live_account_ids.borrow_mut() = Some(get_live_account_ids.clone());
        let me = self.me.clone();
        let run = move || {
            let Some(me) = me.upgrade() else { return };
            let live = get_live_account_ids();
            rt::spawn(async move { me.refresh_due_accounts(&live).await }).detach();
        };
        *self.refresh_timer.borrow_mut() = Some(set_interval(REFRESH_INTERVAL_MS, run.clone()).unref());
        run(); // once on start (after reattach, callers pass current live ids)
    }

    /// Ends the hourly refresh; a refresh in flight finishes.
    pub fn stop_refresher(&self) {
        let timer = self.refresh_timer.take();
        if let Some(timer) = timer {
            timer.clear();
        }
    }

    /// Refresh one managed account now, for the box token broker, through the same single refresher,
    /// dedupe and `invalid_grant` → `needsReauth` handling as the hourly loop. `allow_held` lets the refresh go ahead while a
    /// host-local session holds the account; the broker passes it only for a CLI shown to adopt a daemon-refreshed credential file
    /// before it spends its own copy of the refresh token. De-duped per account: a refresh token is single-use. Starts now, and
    /// finishes whether or not the promise is awaited.
    pub fn refresh_now(&self, agent: ManagedAgent, id: &str, options: RefreshNowOptions) -> Promise<Result<AccountRefreshOutcome>> {
        if let Some(in_flight) = self.refreshing.borrow().get(id) {
            return in_flight.clone();
        }
        let Some(me) = self.me.upgrade() else { return Promise::resolved(Ok(AccountRefreshOutcome::Unavailable)) };
        let account = id.to_owned();
        let run = rt::spawn(async move {
            let outcome = me.run_refresh(agent, &account, options).await;
            // As in a `finally`, whatever the refresh did.
            me.refresh_login_status(&account).await;
            me.refreshing.borrow_mut().shift_remove(&account);
            outcome
        });
        if !run.is_settled() {
            self.refreshing.borrow_mut().insert(id.to_owned(), run.clone());
        }
        run
    }

    /// Access-token expiry in unix ms, or `None` if unknown. Claude stores it in `.credentials.json`; Codex embeds it in the
    /// access-token JWT `exp` (seconds).
    async fn read_expiry(&self, agent: ManagedAgent, id: &str) -> Option<i64> {
        let creds = read_json(&join(&[&self.home_path(agent.as_str(), id), credential_filename(agent)])).await.ok()?;
        match agent {
            ManagedAgent::Claude => json::get_num(&creds, &["claudeAiOauth", "expiresAt"]).map(|at| at as i64),
            ManagedAgent::Grok => grok_auth_entry(&creds)?.get("expires_at")?.as_str().and_then(date::parse_ms),
            ManagedAgent::Codex => {
                let claims = json::get_str(&creds, &["tokens", "access_token"]).and_then(decode_jwt_payload)?;
                claims.get("exp").and_then(json::num).map(|exp| (exp * 1000.0) as i64)
            }
        }
    }

    /// A managed Codex account's current login, read-only, for a daemon-side call to the ChatGPT backend:
    /// the access token, the ChatGPT account id, the token's expiry and the plan its claims name. `None` when the
    /// account is not a Codex one, its home is not its own, or its `auth.json` has no usable access token. Renewing it is
    /// [`AgentAccountsService::refresh_now`]'s alone; the caller never writes the file.
    pub async fn codex_login(&self, id: &str) -> Option<CodexLogin> {
        self.get_record(id).filter(|record| record.agent == ManagedAgent::Codex)?;
        let home = self.home_path("codex", id);
        assert_owned_account_home(&self.opts.accounts_dir, "codex", id, &home).await.ok()?;
        let parsed = read_json(&join(&[&home, credential_filename(ManagedAgent::Codex)])).await.ok()?;
        let access_token = json::get_str(&parsed, &["tokens", "access_token"]).filter(|token| !token.is_empty())?;
        let exp = decode_jwt_payload(access_token).and_then(|claims| claims.get("exp").and_then(json::num));
        Some(CodexLogin {
            access_token: access_token.to_owned(),
            chatgpt_account_id: parse_codex_identity(&parsed).account_id,
            expires_at: exp.filter(|exp| exp.is_finite()).map(|exp| (exp * 1000.0) as i64),
            plan: parse_codex_plan(&parsed),
        })
    }

    async fn run_refresh(&self, agent: ManagedAgent, id: &str, options: RefreshNowOptions) -> Result<AccountRefreshOutcome> {
        if self.get_record(id).is_none_or(|record| record.agent != agent) {
            return Ok(AccountRefreshOutcome::Unavailable);
        }
        let home = self.home_path(agent.as_str(), id);
        assert_owned_account_home(&self.opts.accounts_dir, agent.as_str(), id, &home).await?;
        let creds_path = join(&[&home, credential_filename(agent)]);
        let Ok(creds) = read_json(&creds_path).await else { return Ok(AccountRefreshOutcome::Unavailable) };
        // A session took the account since the snapshot.
        let live = self.live_account_ids.borrow().clone();
        if !options.allow_held && live.is_some_and(|live| live().contains(id)) {
            return Ok(AccountRefreshOutcome::Held);
        }
        // An empty one (a logged-out keychain export, an access-token-only file; Codex needs the field to parse its auth.json, so a file
        // without a refresh token has `""`) is none: never posted.
        let Some(refresh_token) = stored_refresh_token(agent, &creds) else { return Ok(AccountRefreshOutcome::Unavailable) };
        let refreshed = match agent {
            ManagedAgent::Claude => {
                refresh_claude_token(&refresh_token).await?.map(|out| Ok(merge_claude_refreshed_creds(&creds, &out, (self.opts.now)())))
            }
            ManagedAgent::Grok => refresh_grok_token(&refresh_token).await?.map(|out| merge_grok_refreshed_auth(&creds, &out, (self.opts.now)())),
            ManagedAgent::Codex => refresh_codex_token(&refresh_token).await?.map(|out| Ok(merge_codex_refreshed_tokens(&creds, &out))),
        };
        match refreshed {
            Ok(merged) => {
                let merged = json::stringify(&merged?);
                // The account was deleted while the token endpoint answered: saving would re-create its home.
                if self.removing.borrow().contains(id) || self.get_record(id).is_none() {
                    return Ok(AccountRefreshOutcome::Unavailable);
                }
                // Replaced by rename: the old refresh token is already spent, so a crash mid-save must not lose the file, and a running
                // CLI (Codex reloads it before refreshing, Grok reads it through `GROK_AUTH_PATH` or its home) never sees a torn one.
                let saving =
                    rt::spawn(async move { write_file_atomic(&creds_path, &merged, 0o600, true, WriteFileAtomicOptions { durable: true }).await });
                self.saving_logins.borrow_mut().insert(id.to_owned(), saving.clone());
                let saved = saving.await;
                self.saving_logins.borrow_mut().shift_remove(id);
                saved?;
                if self.get_record(id).is_some_and(|record| record.needs_reauth) {
                    self.mark_needs_reauth(id, false).await?;
                }
                Ok(AccountRefreshOutcome::Refreshed)
            }
            Err(refusal) if refusal.invalid_grant => {
                if rotated_meanwhile(agent, &creds_path, &refresh_token).await {
                    return Ok(AccountRefreshOutcome::Refreshed);
                }
                self.mark_needs_reauth(id, true).await?;
                Ok(AccountRefreshOutcome::InvalidGrant)
            }
            Err(_) => Ok(AccountRefreshOutcome::Failed),
        }
    }

    /// Refresh-and-persist before displaying an idle account's usage, so viewing a rarely-used account never strands an expiring
    /// token. Accounts with a live session are left to their own CLI (that's the single-use-token race gate).
    pub async fn ensure_fresh_for_usage(&self, agent: ManagedAgent, id: &str, live: &IndexSet<String>) -> Result<()> {
        // `live` is a snapshot: a session could start for this account during the refresh below and its CLI could rotate the same
        // single-use refresh token. The window is sub-second; worst case one side gets invalid_grant and the account is flagged
        // needsReauth (recoverable by re-import), not silent data loss. The intra-daemon `refreshing` guard covers the common case.
        self.refresh_login_status(id).await;
        if live.contains(id) {
            return Ok(());
        }
        if self.get_record(id).is_none_or(|record| record.agent != agent) {
            return Ok(());
        }
        if self.read_expiry(agent, id).await.is_some_and(|exp| exp > (self.opts.now)() + REFRESH_MARGIN_MS) {
            return Ok(());
        }
        self.refresh_now(agent, id, RefreshNowOptions::default()).await?;
        Ok(())
    }

    async fn refresh_due_accounts(&self, live: &IndexSet<String>) {
        self.refresh_login_statuses().await;
        let now = (self.opts.now)();
        let mut expiries: IndexMap<String, Option<i64>> = IndexMap::new();
        // Also the ones imported meanwhile: one without an entry would count as due.
        loop {
            let next = self.index.borrow().accounts.iter().find(|account| !expiries.contains_key(&account.id)).cloned();
            let Some(account) = next else { break };
            let expiry = self.read_expiry(account.agent, &account.id).await;
            expiries.insert(account.id, expiry);
        }
        let accounts = self.index.borrow().accounts.clone();
        for account in select_accounts_to_refresh(&accounts, live, &expiries, now, REFRESH_MARGIN_MS) {
            self.refresh_due_account(&account, RefreshNowOptions::default()).await;
        }
        // Held accounts too, ahead of their CLIs, while above the floor: a box launch (or a CLI after a long idle) never finds one run
        // down to where only the holder may renew it.
        let accounts = self.index.borrow().accounts.clone();
        for account in select_held_accounts_to_refresh(&accounts, live, &expiries, now) {
            if account.agent == ManagedAgent::Claude && self.claude_refresh_lock_held(&account.id).await {
                continue; // its CLI is refreshing
            }
            self.refresh_due_account(&account, RefreshNowOptions { allow_held: true }).await;
        }
    }

    /// One account that cannot be refreshed (its home is gone) must not stop the others.
    async fn refresh_due_account(&self, account: &AgentAccountRecord, options: RefreshNowOptions) {
        if let Err(e) = self.refresh_now(account.agent, &account.id, options).await {
            self.warn(&format!("account refresh failed for {}/{}: {e}", account.agent, account.id));
        }
    }

    /// Whether a Claude CLI holds its refresh lock in the account's home right now (a fresh lock dir).
    async fn claude_refresh_lock_held(&self, id: &str) -> bool {
        for path in claude_refresh_lock_paths(&self.home_path("claude", id)) {
            if let Ok(stats) = fs::lstat(&path).await
                && (self.opts.now)() as f64 - stats.mtime_ms() < CLAUDE_REFRESH_LOCK_STALE_MS as f64
            {
                return true;
            }
        }
        false
    }

    async fn persist(&self) -> Result<()> {
        let mut file = json::to_value(&*self.index.borrow());
        if let Some(accounts) = file.get_mut("accounts").and_then(Value::as_array_mut) {
            accounts.extend(self.unusable_records.borrow().iter().cloned());
        }
        let index = json::stringify_pretty(&file, 2);
        write_file_atomic(&self.opts.index_file, &index, 0o600, false, WriteFileAtomicOptions { durable: true }).await
    }

    fn emit_changed(&self) {
        self.events.emit(&self.list());
    }
}

async fn read_blob(input: &ImportAccountInput) -> Result<String> {
    let from = input.from.as_deref().map(str16::trim).filter(|from| !from.is_empty());
    if let Some(content) = &input.content {
        if from.is_some() {
            return refuse("Provide either uploaded content or a host path, not both.");
        }
        if str16::trim(content).is_empty() {
            return refuse("Uploaded credentials file is empty.");
        }
        return Ok(content.clone());
    }
    match from.filter(|from| is_absolute(from)) {
        Some(from) => fs::read_file_to_string(from).await,
        None => refuse("A credential file (upload) or an absolute host path is required."),
    }
}

/// Whether an `invalid_grant` answered a refresh token the file no longer holds: a host CLI renewed the account while this refresh was
/// in flight (both posted the same single-use token) and wrote its login: a refresh that happened, not a login that expired.
async fn rotated_meanwhile(agent: ManagedAgent, creds_path: &str, posted: &str) -> bool {
    let current = read_json(creds_path).await.ok().and_then(|creds| stored_refresh_token(agent, &creds));
    current.is_some_and(|current| current != posted)
}

/// The refresh token a credential file holds (each CLI's own field), or `None`.
fn stored_refresh_token(agent: ManagedAgent, creds: &Value) -> Option<String> {
    let value = match agent {
        ManagedAgent::Claude => json::get_str(creds, &["claudeAiOauth", "refreshToken"]),
        ManagedAgent::Grok => grok_auth_entry(creds)?.get("refresh_token").and_then(Value::as_str),
        ManagedAgent::Codex => json::get_str(creds, &["tokens", "refresh_token"]),
    };
    value.filter(|token| !token.is_empty()).map(str::to_owned)
}

/// The first file under `src` (relative path) whose namesake under `dst` has different bytes, or `None` when every shared name holds the
/// same content. Symlinks are not followed.
fn first_differing_file<'a>(src: &'a str, dst: &'a str, rel: &'a str) -> LocalBoxFuture<'a, Result<Option<String>>> {
    Box::pin(async move {
        for entry in fs::readdir_types(&join(&[src, rel])).await.unwrap_or_default() {
            let path = join(&[rel, &entry.name]);
            let Ok(other) = fs::lstat(&join(&[dst, &path])).await else { continue };
            if entry.is_directory() {
                if !other.is_directory() {
                    return Ok(Some(path));
                }
                let nested = first_differing_file(src, dst, &path).await?;
                if nested.is_some() {
                    return Ok(nested);
                }
            } else if entry.is_file() {
                if !other.is_file() {
                    return Ok(Some(path));
                }
                if fs::read_file(&join(&[src, &path])).await? != fs::read_file(&join(&[dst, &path])).await? {
                    return Ok(Some(path));
                }
            }
        }
        Ok(None)
    })
}

async fn copy_if_missing(src: &str, dst: &str) {
    if fs::lstat(dst).await.is_ok() {
        return;
    }
    let _ = fs::copy_file(src, dst, 0).await; // src may not exist: fine
}

/// Whether the directory can be listed and holds nothing.
async fn is_empty_dir(dir: &str) -> bool {
    fs::readdir(dir).await.is_ok_and(|names| names.is_empty())
}

/// The first 8 characters of an account id, filename-safe (ids are UUIDs).
fn account_prefix(account_id: &str) -> String {
    re!("[^A-Za-z0-9_-]", "g").replace(&str16::slice(account_id, 0, 8), "_")
}

/// `review.md` + `-x` → `review-x.md` for a file; `my-skill` + `-x` → `my-skill-x` for a dir or a dotfile.
fn suffixed_name(name: &str, suffix: &str, is_file: bool) -> String {
    let ext = if is_file { extname(name) } else { String::new() };
    match name.strip_suffix(ext.as_str()) {
        Some(stem) if !ext.is_empty() && !stem.is_empty() => format!("{stem}{suffix}{ext}"),
        _ => format!("{name}{suffix}"),
    }
}

/// `name` if nothing in `dir` holds it, else `name` with `-2`, `-3`, … before its extension.
async fn free_name(dir: &str, name: &str, is_file: bool) -> String {
    let mut n = 1;
    loop {
        let candidate = if n == 1 { name.to_owned() } else { suffixed_name(name, &format!("-{n}"), is_file) };
        if fs::lstat(&join(&[dir, &candidate])).await.is_err() {
            return candidate;
        }
        n += 1;
    }
}

/// Rename, or copy-then-remove across filesystems. Never overwrites `dst` (EEXIST): `rename(2)` silently replaces a file, so a
/// non-directory is hard-linked into place first (a link never replaces), then unlinked. A directory rename cannot replace anything but an
/// empty directory.
async fn move_entry(src: &str, dst: &str) -> Result<()> {
    let is_directory = fs::lstat(src).await?.is_directory();
    let moved = async {
        if is_directory {
            return fs::rename(src, dst).await;
        }
        fs::link(src, dst).await?;
        fs::unlink(src).await
    };
    let Err(e) = moved.await else { return Ok(()) };
    if e.code() != Some("EXDEV") && !(e.code() == Some("EPERM") && !is_directory) {
        return Err(e);
    }
    // Copied beside `dst` first: a copy cut short under the final name would pass for the whole entry.
    let staged = format!("{dst}.{}.tmp", crypto::random_uuid());
    let copied = async {
        fs::cp(src, &staged, CpOptions::new().recursive(true).verbatim_symlinks(true).preserve_timestamps(true)).await?;
        if fs::lstat(dst).await.is_ok() {
            return Err(Error::new(format!("{dst} was created meanwhile")));
        }
        fs::rename(&staged, dst).await
    };
    if let Err(e) = copied.await {
        let _ = fs::rm(&staged, RmOptions::RECURSIVE_FORCE).await;
        return Err(e);
    }
    fs::rm(src, RmOptions::RECURSIVE_FORCE).await
}

/// Both paths name the same file or directory (same device and inode, links followed).
async fn same_path(a: &str, b: &str) -> bool {
    match (fs::stat(a).await, fs::stat(b).await) {
        (Ok(a), Ok(b)) => a.dev == b.dev && a.ino == b.ino,
        _ => false,
    }
}

/// Two files' bytes, links followed.
async fn same_file_content(a: &str, b: &str) -> bool {
    match (fs::read_file(a).await, fs::read_file(b).await) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Same kind and same bytes, recursively (a symlink compares by its target text). `false` when either cannot be read.
fn same_tree<'a>(a: &'a str, b: &'a str) -> LocalBoxFuture<'a, bool> {
    Box::pin(async move {
        let (Ok(sa), Ok(sb)) = (fs::lstat(a).await, fs::lstat(b).await) else { return false };
        if sa.is_symbolic_link() || sb.is_symbolic_link() {
            return sa.is_symbolic_link()
                && sb.is_symbolic_link()
                && matches!((fs::readlink(a).await, fs::readlink(b).await), (Ok(a), Ok(b)) if a == b);
        }
        if sa.is_file() && sb.is_file() {
            return sa.size == sb.size && same_file_content(a, b).await;
        }
        if sa.is_directory() && sb.is_directory() {
            let (Ok(ea), Ok(eb)) = (fs::readdir(a).await, fs::readdir(b).await) else { return false };
            if ea.len() != eb.len() {
                return false;
            }
            for name in &ea {
                if !eb.contains(name) || !same_tree(&join(&[a, name]), &join(&[b, name])).await {
                    return false;
                }
            }
            return true;
        }
        false
    })
}

#[cfg(test)]
#[path = "agent_accounts_test.rs"]
mod agent_accounts_test;
