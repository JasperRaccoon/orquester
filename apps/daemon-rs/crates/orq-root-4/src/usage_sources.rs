//! Port of apps/daemon/src/usage-sources.ts
use orq_api_5::api_pkg::{AgentUsage, ProviderUsageWindow, UsageWindow};
use orq_config_3::config_pkg::{AgentAccountAgent, UsagePrefs};
use rt::console::Logger;
use rt::{LocalBoxFuture, Result};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::rc::Rc;

const CLAUDE_USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
const CODEX_USAGE_URL: &str = "https://chatgpt.com/backend-api/wham/usage";
const GROK_BILLING_URL: &str = "https://cli-chat-proxy.grok.com/v1/billing?format=credits";
const GROK_USER_URL: &str = "https://cli-chat-proxy.grok.com/v1/user";
// cli-chat-proxy enforces the first-party client headers (426 without them); pinned to a grok CLI release: bump alongside grok
// releases.
const GROK_CLIENT_VERSION: &str = "0.2.118";

/// TS `() => Promise<AgentUsage | null>`: one login's usage reading, `None` when there is no login. It keeps its backoff and last
/// good reading, so it must outlive a single recompute.
pub type UsageSource = Rc<dyn Fn() -> LocalBoxFuture<'static, Result<Option<AgentUsage>>>>;

/// The usage preferences of `app-config.json`; the defaults (enabled) when it cannot be read.
pub async fn read_usage_prefs(app_config_file: &str) -> UsagePrefs {
    todo!()
}

/// Anthropic's usage endpoint answers ~1 request per 5 minutes per account (429, `retry-after: 300`).
const CLAUDE_USAGE_MIN_INTERVAL_MS: i64 = 5 * 60_000;
/// A live reading (off a model response) this recent makes a poll pointless.
const CLAUDE_LIVE_FRESH_MS: i64 = 5 * 60_000;
/// A reading older than this is served greyed.
const CLAUDE_USAGE_STALE_AFTER_MS: i64 = 15 * 60_000;
/// A `Retry-After` longer than this is not believed.
const CLAUDE_MAX_RETRY_AFTER_MS: i64 = 24 * 60 * 60_000;

/// What one Claude usage source remembers, persisted ([`ClaudeUsageStateStore`]) so a daemon restart neither starts blank nor
/// re-asks an endpoint the previous process asked a minute ago, which was a 429 and five minutes of "usage updating…" after every
/// deploy.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ClaudeUsageRecord {
    /// The last good reading (`asOf` stamped).
    pub last_good: Option<AgentUsage>,
    /// When the endpoint was last asked (ms epoch), whatever it answered.
    #[serde(with = "rt::serde_ext::int")]
    pub last_fetch_at: i64,
    /// Not before this (ms epoch): a 429's `Retry-After`, or a short pause after a failure.
    pub retry_at: f64,
    /// When the last live reading arrived (ms epoch).
    #[serde(with = "rt::serde_ext::int")]
    pub live_at: i64,
    /// The last attempt failed with nothing newer since: the reading is served greyed.
    pub failed: bool,
}

/// Where the Claude sources keep their [`ClaudeUsageRecord`]s.
pub trait ClaudeUsageStateStore {
    fn get(&self, key: &str) -> Option<ClaudeUsageRecord>;
    fn set(&self, key: &str, record: ClaudeUsageRecord);
}

/// A live reading of an account's windows, off its own model responses.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ClaudeLiveUsage {
    /// `None`: not carried, left as it was; `Some(None)`: there is none.
    pub session: Option<Option<UsageWindow>>,
    /// As `session`.
    pub weekly: Option<Option<UsageWindow>>,
    /// When the reading was taken (ms epoch).
    pub observed_at: i64,
}

/// A chat thread's live windows (the host's `ProviderUsageWindow`s, Claude's ids) as a [`ClaudeLiveUsage`]: only the two account
/// windows, a window the reading does not carry is left as it was. `None` when the reading carries neither or its time does not
/// parse.
pub fn claude_live_usage_from_windows(windows: &[ProviderUsageWindow], observed_at: &str) -> Option<ClaudeLiveUsage> {
    todo!()
}

/// Persisted state of a [`ClaudeUsageSource`], under `key`.
#[derive(Clone)]
pub struct ClaudeSourceState {
    pub store: Rc<dyn ClaudeUsageStateStore>,
    pub key: String,
}

/// What [`create_claude_source`] takes.
#[derive(Clone)]
pub struct ClaudeSourceOptions {
    pub userhome: String,
    pub now: Rc<dyn Fn() -> i64>,
    /// `$CLAUDE_CONFIG_DIR`, else `<userhome>/.claude`, when `None` or empty.
    pub claude_home: Option<String>,
    pub logger: Option<Rc<dyn Logger>>,
    /// `None`: in memory only.
    pub state: Option<ClaudeSourceState>,
}

/// The usage source of one Claude login. TS's is a function with an `ingestLive` property: `source()` is
/// [`ClaudeUsageSource::read`], and [`ClaudeUsageSource::as_source`] is it as a [`UsageSource`].
pub struct ClaudeUsageSource {
    opts: ClaudeSourceOptions,
    creds_file: String,
    record: RefCell<ClaudeUsageRecord>,
}
impl ClaudeUsageSource {
    /// The current reading, asked of the endpoint when it is due. `None`: not signed in, and nothing was ever read.
    pub async fn read(&self) -> Result<Option<AgentUsage>> {
        todo!()
    }

    /// Take a live reading (a chat thread's `rate_limit_event`). Older than what is held: ignored (`false`).
    pub fn ingest_live(&self, reading: ClaudeLiveUsage) -> bool {
        todo!()
    }

    /// [`ClaudeUsageSource::read`] as a function.
    pub fn as_source(self: &Rc<Self>) -> UsageSource {
        let me = self.clone();
        Rc::new(move || {
            let me = me.clone();
            Box::pin(async move { me.read().await })
        })
    }
}

/// The usage source of a Claude home (the System login's when none is given).
pub fn create_claude_source(opts: ClaudeSourceOptions) -> Rc<ClaudeUsageSource> {
    todo!()
}

/// What [`create_grok_source`] takes.
#[derive(Clone)]
pub struct GrokSourceOptions {
    /// The grok CLI home (`GROK_HOME` || `~/.grok`).
    pub grok_home: String,
    /// When set, ONLY this managed-home `auth.json` is used (per-account poll).
    pub auth_file: Option<String>,
    pub now: Rc<dyn Fn() -> i64>,
    pub logger: Option<Rc<dyn Logger>>,
}

/// Grok Build subscription usage via the first-party billing endpoint (the one behind the grok CLI's /usage command). Undocumented
/// and reverse-engineered (an accepted risk), so every failure path degrades to signed-in/stale rather than breaking the widget.
pub fn create_grok_source(opts: GrokSourceOptions) -> UsageSource {
    todo!()
}

/// The options of [`should_hide_system_usage`]. A home that is `None` or empty is the agent's own default one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShouldHideSystemUsageOptions {
    pub userhome: String,
    /// Epoch ms.
    pub now: i64,
    pub claude_home: Option<String>,
    pub codex_home: Option<String>,
    pub grok_home: Option<String>,
    pub managed_homes: Vec<String>,
}

/// Should the System (daemon-HOME) reading be hidden from the usage panel when managed accounts exist? Two cases make the row pure
/// noise:
///  - expired system credentials: nothing in the daemon refreshes the system login (only the user's own CLI does), so the row is a
///    permanent "—";
///  - the system login IS one of the managed accounts (typical after importing the system auth.json), so the row duplicates that
///    account's numbers.
///
/// Identity comparison is Codex/Grok (email / account_id); Claude credentials carry no identity, so Claude only gets the expiry
/// rule. Missing/unreadable credentials never hide: the source already reports null.
pub async fn should_hide_system_usage(agent: AgentAccountAgent, opts: &ShouldHideSystemUsageOptions) -> bool {
    todo!()
}

/// What [`create_codex_source`] takes.
#[derive(Clone)]
pub struct CodexSourceOptions {
    pub userhome: String,
    pub now: Rc<dyn Fn() -> i64>,
    /// `$CODEX_HOME`, else `<userhome>/.codex`, when `None` or empty.
    pub codex_home: Option<String>,
    pub logger: Option<Rc<dyn Logger>>,
}

/// The usage source of a Codex home: the ChatGPT backend's endpoint, else the newest rollout log's last reading.
pub fn create_codex_source(opts: CodexSourceOptions) -> UsageSource {
    todo!()
}
