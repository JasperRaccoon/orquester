//! Port of apps/daemon/src/usage-sources.ts
use crate::agent_account_identity::{claude_login_status, decode_jwt_payload, parse_codex_identity, parse_grok_identity};
use crate::usage_parse::{
    CLAUDE_SESSION_WINDOW_MINUTES, CLAUDE_WEEKLY_WINDOW_MINUTES, ClaudeCreds, CodexTokenCount, claude_plan_label, current_scoped_windows, current_session_window,
    current_window, find_last_codex_token_count, parse_claude_usage, parse_codex_usage, parse_codex_wham_usage, parse_grok_billing,
};
use orq_adapter_claude_1::agent_host::adapters::claude::usage::{CLAUDE_SESSION_WINDOW_ID, CLAUDE_WEEKLY_WINDOW_ID};
use orq_api_5::api_pkg::{AgentUsage, ProviderUsageWindow, UsageAccount, UsageLastKnown, UsageWindow};
use orq_config_3::config_pkg::{AgentAccountAgent, UsageChip, UsagePrefs, parse_app_config};
use rt::abort::AbortSignal;
use rt::console::Logger;
use rt::http::HeadersInit;
use rt::fetch::{RequestInit, Response};
use rt::fs::FileHandle;
use rt::path::join;
use rt::{LocalBoxFuture, Result, date, env, fs, json, num, str16};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::cell::{Cell, RefCell};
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
    let read = async { Ok::<_, rt::Error>(parse_app_config(&json::parse(&fs::read_file_to_string(app_config_file).await?)?)?.usage) };
    // ENOENT / corrupt: defaults (enabled).
    read.await.unwrap_or_else(|_| UsagePrefs { enabled: true, agents: Default::default(), chip: UsageChip::Busiest })
}

/// Agents and accounts are read one after the other: a hung request must not hold up the others' readings.
const USAGE_REQUEST_TIMEOUT_MS: i64 = 15_000;

/// Backoff from a 429, honoring Retry-After (seconds) with a floor.
fn retry_after_ms(res: &Response, floor_ms: i64) -> f64 {
    let floor_ms = floor_ms as f64;
    let secs = res.header("retry-after").map_or(0.0, num::number);
    if secs.is_finite() && secs > 0.0 { (secs * 1000.0).max(floor_ms) } else { floor_ms }
}

/// `opts.home || process.env[name] || join(userhome, dir)`.
fn home_or(home: Option<&str>, name: &str, userhome: &str, dir: &str) -> String {
    let given = json::non_empty(home).map(str::to_owned).or_else(|| env::get(name).filter(|v| !v.is_empty()));
    given.unwrap_or_else(|| join(&[userhome, dir]))
}

/// `JSON.parse(await readFile(file, "utf8"))`.
async fn read_json(file: &str) -> Result<Value> {
    json::parse(&fs::read_file_to_string(file).await?)
}
/// Anthropic's usage endpoint answers ~1 request per 5 minutes per account (429, `retry-after: 300`).
const CLAUDE_USAGE_MIN_INTERVAL_MS: i64 = 5 * 60_000;
/// A live reading (off a model response) this recent makes a poll pointless.
const CLAUDE_LIVE_FRESH_MS: i64 = 5 * 60_000;
/// A reading older than this is served greyed.
const USAGE_STALE_AFTER_MS: i64 = 15 * 60_000;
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
    /// The login the rest is about ([`claude_login_identity`]); `None` while unknown.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
}

/// The account and organization a `.claude.json` names as signed in, or `None` when it names none.
async fn claude_login_identity(config_file: &str) -> Option<String> {
    let config = read_json(config_file).await.ok()?;
    let login = |key: &str| json::get_str(&config, &["oauthAccount", key]);
    let account = login("accountUuid").filter(|id| !id.is_empty())?;
    Some(login("organizationUuid").map_or_else(|| account.to_owned(), |organization| format!("{account}/{organization}")))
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
    let observed_at = date::parse_ms(observed_at)?;
    let window = |id: &str, window_minutes: f64| {
        let found = windows.iter().find(|w| w.id == id).filter(|w| w.used_percent.is_finite())?;
        Some(UsageWindow {
            percent: found.used_percent.clamp(0.0, 100.0),
            resets_at: found.resets_at.clone().filter(|at| !at.is_empty()),
            window_minutes: Some(window_minutes),
            ..Default::default()
        })
    };
    let session = window(CLAUDE_SESSION_WINDOW_ID, CLAUDE_SESSION_WINDOW_MINUTES);
    let weekly = window(CLAUDE_WEEKLY_WINDOW_ID, CLAUDE_WEEKLY_WINDOW_MINUTES);
    if session.is_none() && weekly.is_none() {
        return None;
    }
    Some(ClaudeLiveUsage { session: session.map(Some), weekly: weekly.map(Some), observed_at })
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
    config_file: String,
    record: RefCell<ClaudeUsageRecord>,
}
impl ClaudeUsageSource {
    /// The current reading, asked of the endpoint when it is due. `None`: not signed in, and nothing was ever read.
    pub async fn read(&self) -> Result<Option<AgentUsage>> {
        // A login disappearing must not erase the last successful reading.
        let parsed = read_json(&self.creds_file).await.unwrap_or(Value::Null);
        let account = claude_login_identity(&self.config_file).await;
        let held = self.record.borrow().clone();
        if account.is_some() && account != held.account {
            // Another login's numbers and endpoint timing say nothing about this one.
            let kept = if held.account.is_none() { held } else { ClaudeUsageRecord::default() };
            self.save(ClaudeUsageRecord { account, ..kept });
        }
        let oauth_str = |key: &str| json::get_str(&parsed, &["claudeAiOauth", key]).map(str::to_owned);
        let access_token = oauth_str("accessToken").filter(|t| !t.is_empty());
        if access_token.is_none() && self.record.borrow().last_good.is_none() {
            return Ok(None);
        }
        let login = claude_login_status(&parsed);

        // Keep an account with credentials or saved readings visible. Historical numbers are separate from the current windows used
        // by quota selection.
        let creds = ClaudeCreds { subscription_type: oauth_str("subscriptionType"), rate_limit_tier: oauth_str("rateLimitTier") };
        let now = (self.opts.now)();
        let expired = access_token.is_none() || json::get_num(&parsed, &["claudeAiOauth", "expiresAt"]).is_some_and(|at| at <= now as f64);
        // Serving last-known numbers: drop any window whose reset has since passed: a frozen pre-reset reading (e.g. weekly 100%)
        // must not outlive its window. The 5h one refills to 0% instead, so an idle account keeps its bar.
        let serve = || {
            let record = self.record.borrow();
            let Some(good) = &record.last_good else {
                return Ok(Some(AgentUsage {
                    id: "claude".into(),
                    available: true,
                    stale: true,
                    login_expires_at: login.login_expires_at.clone(),
                    needs_reauth: Some(login.needs_reauth),
                    plan: claude_plan_label(&creds),
                    ..Default::default()
                }));
            };
            let as_of_ms = good.as_of.as_deref().map_or(f64::NAN, date::parse);
            let old = !as_of_ms.is_finite() || now as f64 - as_of_ms > USAGE_STALE_AFTER_MS as f64;
            let stale = record.failed || expired || old;
            let last_known = || UsageLastKnown {
                session: good.session.clone(),
                weekly: good.weekly.clone(),
                scoped_windows: good.scoped_windows.clone(),
                as_of: good.as_of.clone(),
            };
            Ok(Some(AgentUsage {
                login_expires_at: login.login_expires_at.clone().or_else(|| good.login_expires_at.clone()),
                needs_reauth: Some(login.needs_reauth),
                plan: good.plan.clone().or_else(|| claude_plan_label(&creds)),
                stale,
                last_known: if stale { Some(last_known()) } else { good.last_known.clone() },
                session: current_session_window(good.session.as_ref(), now),
                weekly: current_window(good.weekly.as_ref(), now),
                scoped_windows: current_scoped_windows(good.scoped_windows.as_deref(), now),
                ..good.clone()
            }))
        };

        // Asked recently, backing off, fed live a moment ago, or the token is expired until Claude Code refreshes it: serve what is
        // held.
        // The interval holds with nothing to show too: asking again inside it is only a 429.
        // A stamp in the future (the clock moved back) is not believed.
        let (since_fetch, since_live, retry_at, has_good) = {
            let record = self.record.borrow();
            (now.saturating_sub(record.last_fetch_at), now.saturating_sub(record.live_at), record.retry_at, record.last_good.is_some())
        };
        if (0..CLAUDE_USAGE_MIN_INTERVAL_MS).contains(&since_fetch) {
            return serve();
        }
        if has_good && (0..CLAUDE_LIVE_FRESH_MS).contains(&since_live) {
            return serve();
        }
        if (now as f64) < retry_at && retry_at - now as f64 <= CLAUDE_MAX_RETRY_AFTER_MS as f64 {
            return serve();
        }
        let Some(access_token) = access_token.filter(|_| !expired) else { return serve() };

        self.record.borrow_mut().last_fetch_at = now;
        let account = self.record.borrow().account.clone();
        let asked: Result<()> = async {
            let init = RequestInit {
                headers: [
                    ("Authorization", format!("Bearer {access_token}")),
                    ("anthropic-beta", "oauth-2025-04-20".into()),
                    ("User-Agent", "claude-code/2.1.0".into()),
                    ("Accept", "application/json".into()),
                ]
                .into(),
                signal: Some(AbortSignal::timeout(USAGE_REQUEST_TIMEOUT_MS)),
                ..Default::default()
            };
            let res = rt::fetch(CLAUDE_USAGE_URL, init).await?;
            if res.status() == 429 {
                // Floor at the endpoint's own window, persisted: a restart must not re-ask.
                let wait = retry_after_ms(&res, CLAUDE_USAGE_MIN_INTERVAL_MS).min(CLAUDE_MAX_RETRY_AFTER_MS as f64);
                self.settle(&account, |held| ClaudeUsageRecord { retry_at: now as f64 + wait, failed: true, ..held });
                self.warn("usage: claude usage endpoint rate-limited (429); backing off");
                return Ok(());
            }
            if !res.ok() {
                self.settle(&account, |held| ClaudeUsageRecord { retry_at: (now + 60_000) as f64, failed: true, ..held }); // brief backoff on 5xx/other
                return Ok(());
            }
            let agent = parse_claude_usage(&res.json().await?, &creds, now);
            if agent.available {
                let last_good = Some(AgentUsage { as_of: Some(date::iso(now)), ..agent });
                self.settle(&account, |held| ClaudeUsageRecord { last_good, retry_at: 0.0, failed: false, ..held });
                return Ok(());
            }
            self.settle(&account, |held| held);
            Ok(()) // 200 but unparseable: still signed in, no number yet
        }
        .await;
        if let Err(err) = asked {
            self.warn(&format!("usage: claude fetch failed: {err}"));
            self.settle(&account, |held| ClaudeUsageRecord { retry_at: (now + 60_000) as f64, failed: true, ..held });
        }
        serve()
    }

    /// Takes the endpoint's answer for `account`. One that arrives after the home changed to another login is not about that one.
    fn settle(&self, account: &Option<String>, answer: impl FnOnce(ClaudeUsageRecord) -> ClaudeUsageRecord) {
        let held = self.record.borrow().clone();
        if account.is_none() || *account == held.account {
            self.save(answer(held));
        }
    }

    fn save(&self, next: ClaudeUsageRecord) {
        *self.record.borrow_mut() = next.clone();
        if let Some(state) = &self.opts.state {
            state.store.set(&state.key, next);
        }
    }

    fn warn(&self, line: &str) {
        if let Some(logger) = &self.opts.logger {
            logger.warn(line);
        }
    }

    /// Take a live reading (a chat thread's `rate_limit_event`). Older than what is held: ignored (`false`).
    pub fn ingest_live(&self, reading: ClaudeLiveUsage) -> bool {
        let held = self.record.borrow().clone();
        let good = held.last_good.clone();
        let as_of_ms = good.as_ref().and_then(|g| g.as_of.as_deref()).map_or(f64::NAN, date::parse);
        if as_of_ms.is_finite() && reading.observed_at as f64 <= as_of_ms {
            return false;
        }
        if reading.session.is_none() && reading.weekly.is_none() {
            return false;
        }
        let good = good.unwrap_or_else(|| AgentUsage { id: "claude".into(), ..Default::default() });
        self.save(ClaudeUsageRecord {
            last_good: Some(AgentUsage {
                available: true,
                stale: false,
                session: reading.session.unwrap_or_else(|| good.session.clone()),
                weekly: reading.weekly.unwrap_or_else(|| good.weekly.clone()),
                as_of: Some(date::iso(reading.observed_at)),
                ..good
            }),
            live_at: reading.observed_at,
            failed: false,
            ..held
        });
        true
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
    let claude_home = home_or(opts.claude_home.as_deref(), "CLAUDE_CONFIG_DIR", &opts.userhome, ".claude");
    // Beside `~/.claude`, not in it, unless a config dir is set.
    let config_file = join(&[&home_or(opts.claude_home.as_deref(), "CLAUDE_CONFIG_DIR", &opts.userhome, ""), ".claude.json"]);
    let record = opts.state.as_ref().and_then(|state| state.store.get(&state.key)).unwrap_or_default();
    Rc::new(ClaudeUsageSource { opts, creds_file: join(&[&claude_home, ".credentials.json"]), config_file, record: RefCell::new(record) })
}

struct GrokCredential {
    token: String,
    user_id: Option<String>,
    /// Display label (email) when the credential file carries one.
    email: Option<String>,
    /// ms epoch, or `None` when the file carries no parseable expiry.
    expires_at_ms: Option<i64>,
}

async fn from_grok_auth_json(file: &str) -> Option<GrokCredential> {
    let auth = read_json(file).await.ok()?;
    // Keyed by issuer::client-id; prefer the auth.x.ai (SuperGrok) entry.
    let mut entries = auth.as_object()?.iter().filter(|(_, v)| json::get_str(v, &["key"]).is_some_and(|k| !k.is_empty())).peekable();
    let first = entries.peek().map(|(_, v)| *v);
    let acct = entries.find(|(k, _)| k.contains("auth.x.ai")).map(|(_, v)| v).or(first)?;
    let idn = parse_grok_identity(&auth);
    Some(GrokCredential {
        token: json::get_str(acct, &["key"])?.to_owned(),
        user_id: idn.user_id.or_else(|| json::get_str(acct, &["user_id"]).filter(|id| !id.is_empty()).map(str::to_owned)),
        email: idn.email,
        expires_at_ms: json::get_str(acct, &["expires_at"]).and_then(date::parse_ms),
    })
}

/// Attach a single labeled account row so the usage panel matches Claude/Codex.
fn with_grok_account_label(agent: AgentUsage, email: Option<&str>) -> AgentUsage {
    let Some(email) = email else { return agent };
    let row = UsageAccount {
        id: "grok".into(),
        label: Some(email.to_owned()),
        available: agent.available,
        stale: agent.stale,
        plan: agent.plan.clone(),
        session: agent.session.clone(),
        weekly: agent.weekly.clone(),
        as_of: agent.as_of.clone(),
        ..Default::default()
    };
    AgentUsage { accounts: Some(vec![row]), ..agent }
}

/// Signed in, no number yet.
fn updating(id: &str) -> AgentUsage {
    AgentUsage { id: id.into(), available: true, stale: true, ..Default::default() }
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
    let source = Rc::new(GrokSource { opts, state: RefCell::default() });
    Rc::new(move || {
        let source = source.clone();
        Box::pin(async move { Ok(source.read().await) })
    })
}

#[derive(Default)]
struct GrokState {
    /// The endpoint's last answer, and the login (email) it was for.
    last_good: Option<(AgentUsage, Option<String>)>,
    backoff_until: f64,
    /// (token prefix, userId) resolved from GET /user when the credential file lacks one; a rotated credential re-resolves.
    resolved_user: Option<(String, String)>,
}

struct GrokSource {
    opts: GrokSourceOptions,
    state: RefCell<GrokState>,
}
impl GrokSource {
    async fn read(&self) -> Option<AgentUsage> {
        let auth_file = json::non_empty(self.opts.auth_file.as_deref()).map_or_else(|| join(&[&self.opts.grok_home, "auth.json"]), str::to_owned);
        let cred = from_grok_auth_json(&auth_file).await?; // genuinely not linked/logged in

        let signed_in = || {
            let last_known = match &self.state.borrow().last_good {
                Some((good, email)) if *email == cred.email => {
                    AgentUsage { stale: true, session: None, weekly: current_window(good.weekly.as_ref(), (self.opts.now)()), ..good.clone() }
                }
                _ => updating("grok"),
            };
            with_grok_account_label(last_known, cred.email.as_deref())
        };

        let now = (self.opts.now)();
        if (now as f64) < self.state.borrow().backoff_until {
            return Some(signed_in());
        }
        // Expired token: the accounts refresher (or the CLI) refreshes it, never us: skip the fetch, a 401 with a stale bearer would
        // just churn.
        if cred.expires_at_ms.is_some_and(|at| at <= now) {
            return Some(signed_in());
        }

        match self.ask(&cred, now).await {
            Ok(Some(agent)) => Some(agent),
            Ok(None) => Some(signed_in()),
            Err(err) => {
                self.warn(&format!("usage: grok fetch failed: {err}"));
                self.state.borrow_mut().backoff_until = (now + 60_000) as f64;
                Some(signed_in())
            }
        }
    }

    /// The endpoint's reading; `None` when it gave none.
    async fn ask(&self, cred: &GrokCredential, now: i64) -> Result<Option<AgentUsage>> {
        let mut user_id = cred.user_id.clone();
        let token_key = str16::slice(&cred.token, 0, 24).into_owned();
        if user_id.is_none() {
            let resolved = self.state.borrow().resolved_user.clone().filter(|(key, _)| *key == token_key);
            if let Some((_, resolved)) = resolved {
                user_id = Some(resolved);
            } else {
                let ures = rt::fetch(GROK_USER_URL, asking(grok_headers(cred, None))).await?;
                if ures.ok() {
                    let u = ures.json().await?;
                    if let Some(id) = json::get_str(&u, &["userId"]).filter(|id| !id.is_empty()) {
                        user_id = Some(id.to_owned());
                        self.state.borrow_mut().resolved_user = Some((token_key, id.to_owned()));
                    }
                }
            }
        }
        let res = rt::fetch(GROK_BILLING_URL, asking(grok_headers(cred, user_id.as_deref()))).await?;
        if res.status() == 429 {
            self.state.borrow_mut().backoff_until = now as f64 + retry_after_ms(&res, 5 * 60_000);
            self.warn("usage: grok billing endpoint rate-limited (429); backing off");
            return Ok(None);
        }
        if !res.ok() {
            self.state.borrow_mut().backoff_until = (now + 60_000) as f64;
            return Ok(None);
        }
        let agent = parse_grok_billing(&res.json().await?, now);
        if !agent.available {
            return Ok(None); // 200 but unparseable: still linked, no number yet
        }
        self.state.borrow_mut().last_good = Some((agent.clone(), cred.email.clone()));
        Ok(Some(with_grok_account_label(agent, cred.email.as_deref())))
    }

    fn warn(&self, line: &str) {
        if let Some(logger) = &self.opts.logger {
            logger.warn(line);
        }
    }
}

/// A GET with these headers and the usage requests' time limit.
fn asking(headers: HeadersInit) -> RequestInit {
    RequestInit { headers, signal: Some(AbortSignal::timeout(USAGE_REQUEST_TIMEOUT_MS)), ..Default::default() }
}

fn grok_headers(cred: &GrokCredential, user_id: Option<&str>) -> HeadersInit {
    let mut headers = vec![
        ("Authorization", format!("Bearer {}", cred.token)),
        ("X-XAI-Token-Auth", "xai-grok-cli".into()),
        ("x-grok-client-version", GROK_CLIENT_VERSION.into()),
        ("x-grok-client-identifier", "grok-shell".into()),
        ("User-Agent", "xai-grok-cli".into()),
        ("Accept", "application/json".into()),
    ];
    if let Some(user_id) = user_id.filter(|id| !id.is_empty()) {
        headers.push(("x-userid", user_id.to_owned()));
    }
    headers.into()
}

/// Rollout log paths under a Codex sessions dir, newest (by mtime) first.
async fn rollouts_newest_first(sessions_dir: &str) -> Vec<String> {
    let Ok(entries) = fs::readdir_recursive(sessions_dir).await else { return vec![] }; // no sessions dir yet
    let mut files = Vec::new();
    for rel in entries {
        if !rel.ends_with(".jsonl") || !rel.contains("rollout-") {
            continue;
        }
        let full = join(&[sessions_dir, &rel]);
        if let Ok(s) = fs::stat(&full).await {
            files.push((full, s.mtime_ms()));
        }
    }
    rt::sort::sort_by_num(&mut files, |a, b| b.1 - a.1);
    files.into_iter().map(|(full, _)| full).collect()
}

/// The newest token count of a rollout, dated by the file's mtime when its line has no time. Read newest complete JSONL lines first,
/// without loading a long rollout's history. Keep an unfinished line as bytes until its start is found, so chunk boundaries
/// cannot split UTF-8 or turn part of a large JSON record into another record.
async fn last_codex_rate_limits(path: &str) -> Result<Option<CodexTokenCount>> {
    let file = fs::open(path, "r").await?;
    let found = scan_codex_rate_limits(&file).await;
    // As in a `finally`: a failing close hides the read's own error.
    file.close().await?;
    found
}

async fn scan_codex_rate_limits(file: &FileHandle) -> Result<Option<CodexTokenCount>> {
    let stat = file.stat().await?;
    let mut position = stat.size;
    // Pieces of the line crossing a chunk boundary, newest piece first. Join once when complete; repeatedly prepending a giant line
    // would be quadratic.
    let mut pending: Vec<Vec<u8>> = Vec::new();
    while position > 0 {
        let start = (position - 64 * 1024).max(0);
        let length = (position - start) as usize;
        let mut chunk: Vec<u8> = Vec::with_capacity(length);
        while chunk.len() < length {
            let read = file.read_up_to(length - chunk.len(), Some(start + chunk.len() as i64)).await?;
            if read.is_empty() {
                break; // the rollout may have been truncated
            }
            chunk.extend(read);
        }
        position = start;
        let newline = chunk.iter().position(|b| *b == b'\n');
        if newline.is_none() && position > 0 {
            pending.push(chunk);
            continue;
        }
        let split = if position > 0 { newline.map_or(0, |at| at + 1) } else { 0 };
        let mut complete = chunk[split..].to_vec();
        pending.iter().rev().for_each(|piece| complete.extend(piece));
        let text = rt::buffer::to_utf8(&complete);
        if let Some(found) = find_last_codex_token_count(&text.split('\n').collect::<Vec<_>>()) {
            let at = if found.at.is_finite() { found.at } else { stat.mtime_ms() };
            return Ok(Some(CodexTokenCount { at, ..found }));
        }
        pending.clear();
        if split > 0 {
            chunk.truncate(split);
            pending.push(chunk);
        }
    }
    Ok(None)
}

/// The newest reading in a Codex home's rollout logs, dated when it was logged; `None` when there is none.
async fn newest_codex_log_reading(codex_home: &str, now: i64) -> Option<AgentUsage> {
    // A brand-new session writes its rollout file BEFORE the first token_count event, so the newest-by-mtime file may carry no usage
    // yet. Scan recent files newest-first and use the first that has a real reading.
    for file in rollouts_newest_first(&join(&[codex_home, "sessions"])).await.iter().take(8) {
        let Ok(Some(logged)) = last_codex_rate_limits(file).await else { continue };
        let agent = parse_codex_usage(&logged.rate_limits, now);
        if agent.available {
            let at = (logged.at as i64).min(now);
            return Some(AgentUsage { stale: now - at > USAGE_STALE_AFTER_MS, as_of: Some(date::iso(at)), ..agent });
        }
    }
    None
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
    let same = |a: &Option<String>, b: &Option<String>| a.as_deref().is_some_and(|a| !a.is_empty()) && a == b;
    match agent {
        AgentAccountAgent::Claude => {
            let home = home_or(opts.claude_home.as_deref(), "CLAUDE_CONFIG_DIR", &opts.userhome, ".claude");
            let Ok(creds) = read_json(&join(&[&home, ".credentials.json"])).await else { return false };
            json::get_num(&creds, &["claudeAiOauth", "expiresAt"]).is_some_and(|at| at <= opts.now as f64)
        }
        AgentAccountAgent::Grok => {
            // System for Grok is the CLI login only (managed homes are polled separately).
            let home = home_or(opts.grok_home.as_deref(), "GROK_HOME", &opts.userhome, ".grok");
            let Some(sys) = from_grok_auth_json(&join(&[&home, "auth.json"])).await else { return true }; // nothing to show on System
            if sys.expires_at_ms.is_some_and(|at| at <= opts.now) {
                return true;
            }
            if sys.email.is_none() && sys.user_id.is_none() {
                return false;
            }
            for managed_home in &opts.managed_homes {
                let Some(managed) = from_grok_auth_json(&join(&[managed_home, "auth.json"])).await else { continue };
                if same(&sys.email, &managed.email) || same(&sys.user_id, &managed.user_id) {
                    return true;
                }
            }
            false
        }
        AgentAccountAgent::Codex => {
            let home = home_or(opts.codex_home.as_deref(), "CODEX_HOME", &opts.userhome, ".codex");
            let Ok(auth) = read_json(&join(&[&home, "auth.json"])).await else { return false };
            let claims = json::get_str(&auth, &["tokens", "access_token"]).and_then(decode_jwt_payload);
            if claims.as_ref().and_then(|c| c.get("exp")).and_then(json::num).is_some_and(|exp| exp * 1000.0 <= opts.now as f64) {
                return true;
            }

            let sys = parse_codex_identity(&auth);
            let empty = |v: &Option<String>| v.as_deref().is_none_or(str::is_empty);
            if empty(&sys.account_id) && empty(&sys.email) {
                return false;
            }
            for managed_home in &opts.managed_homes {
                let Ok(managed) = read_json(&join(&[managed_home, "auth.json"])).await else { continue };
                let idn = parse_codex_identity(&managed);
                if same(&sys.account_id, &idn.account_id) || same(&sys.email, &idn.email) {
                    return true;
                }
            }
            false
        }
    }
}

/// What [`create_codex_source`] takes.
#[derive(Clone)]
pub struct CodexSourceOptions {
    pub userhome: String,
    pub now: Rc<dyn Fn() -> i64>,
    /// `$CODEX_HOME`, else `<userhome>/.codex`, when `None` or empty.
    pub codex_home: Option<String>,
    /// True while other accounts' sessions are logged in this home's `sessions/` too. A rollout does not say whose quota it reports,
    /// so none is read then.
    pub shared_sessions: Option<Rc<dyn Fn() -> bool>>,
    pub logger: Option<Rc<dyn Logger>>,
}

/// The usage source of a Codex home: the ChatGPT backend's endpoint, else the newest rollout log's last reading.
pub fn create_codex_source(opts: CodexSourceOptions) -> UsageSource {
    let codex_home = home_or(opts.codex_home.as_deref(), "CODEX_HOME", &opts.userhome, ".codex");
    let auth_file = join(&[&codex_home, "auth.json"]);
    let source = Rc::new(CodexSource { opts, codex_home, auth_file, last_good: RefCell::default(), backoff_until: Cell::new(0.0) });
    Rc::new(move || {
        let source = source.clone();
        Box::pin(async move { source.read().await })
    })
}

struct CodexSource {
    opts: CodexSourceOptions,
    codex_home: String,
    auth_file: String,
    /// The endpoint's last answer, and the login (account id) it was for.
    last_good: RefCell<Option<(AgentUsage, Option<String>)>>,
    backoff_until: Cell<f64>,
}
impl CodexSource {
    async fn from_logs(&self, now: i64) -> Option<AgentUsage> {
        if self.opts.shared_sessions.as_ref().is_some_and(|shared| shared()) {
            return None;
        }
        newest_codex_log_reading(&self.codex_home, now).await
    }

    /// The newer of the logs' reading and the endpoint's last answer.
    async fn last_known(&self, api_key: bool, account_id: Option<&str>, now: i64) -> AgentUsage {
        let logged = if api_key { None } else { self.from_logs(now).await };
        let last_good = self.last_good.borrow().clone().filter(|(_, id)| id.as_deref() == account_id).map(|(good, _)| good);
        if let Some(logged) = logged
            && logged.as_of > last_good.as_ref().and_then(|good| good.as_of.clone())
        {
            return logged;
        }
        let Some(good) = last_good else { return updating("codex") };
        let current = |window: &Option<UsageWindow>| current_window(window.as_ref(), now);
        AgentUsage { stale: true, session: current(&good.session), weekly: current(&good.weekly), ..good }
    }

    async fn read(&self) -> Result<Option<AgentUsage>> {
        let now = (self.opts.now)();
        // auth.json missing/unreadable: still try the rollout logs (a session may have logged token_count events even without a usable
        // oauth token here).
        let Ok(auth) = read_json(&self.auth_file).await else { return Ok(self.from_logs(now).await) };
        let api_key = json::truthy_opt(auth.get("OPENAI_API_KEY")) || json::get_str(&auth, &["auth_mode"]) == Some("apikey");
        let Some(access_token) = json::get_str(&auth, &["tokens", "access_token"]).filter(|t| !t.is_empty()) else {
            if api_key {
                return Ok(None); // no subscription quota
            }
            // Signed in but no usable reading yet: present + updating (not "not logged in").
            return Ok(self.from_logs(now).await.or_else(|| json::truthy(&auth).then(|| updating("codex"))));
        };
        let account_id = json::get_str(&auth, &["tokens", "account_id"]);
        if (now as f64) >= self.backoff_until.get() {
            match self.ask(access_token, account_id, now).await {
                Ok(Some(agent)) => return Ok(Some(agent)),
                Ok(None) => {}
                Err(err) => {
                    self.warn(&format!("usage: codex fetch failed: {err}"));
                    self.backoff_until.set((now + 60_000) as f64);
                }
            }
        }
        Ok(Some(self.last_known(api_key, account_id, now).await))
    }

    /// The endpoint's reading; `None` when it gave none.
    async fn ask(&self, access_token: &str, account_id: Option<&str>, now: i64) -> Result<Option<AgentUsage>> {
        let mut headers = vec![
            ("Authorization", format!("Bearer {access_token}")),
            ("User-Agent", "codex-cli".into()),
            ("OpenAI-Beta", "codex-1".into()),
            ("originator", "Codex Desktop".into()),
            ("Accept", "application/json".into()),
        ];
        if let Some(account_id) = account_id.filter(|id| !id.is_empty()) {
            headers.push(("ChatGPT-Account-Id", account_id.to_owned()));
        }
        let res = rt::fetch(CODEX_USAGE_URL, asking(headers.into())).await?;
        if res.status() == 429 {
            self.backoff_until.set(now as f64 + retry_after_ms(&res, 5 * 60_000));
            self.warn("usage: codex usage endpoint rate-limited (429); backing off");
            return Ok(None);
        }
        if !res.ok() {
            self.backoff_until.set((now + 60_000) as f64);
            return Ok(None);
        }
        let agent = parse_codex_wham_usage(&res.json().await?, now);
        if !agent.available {
            return Ok(None);
        }
        *self.last_good.borrow_mut() = Some((agent.clone(), account_id.map(str::to_owned)));
        Ok(Some(agent))
    }

    fn warn(&self, line: &str) {
        if let Some(logger) = &self.opts.logger {
            logger.warn(line);
        }
    }
}

#[cfg(test)]
#[path = "usage_sources_test.rs"]
mod usage_sources_test;

#[cfg(test)]
#[path = "usage_sources_check.rs"]
mod usage_sources_check;

#[cfg(test)]
#[path = "usage_system_visibility_test.rs"]
mod usage_system_visibility_test;
