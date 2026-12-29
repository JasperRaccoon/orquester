//! One agent's usage over its System login and every managed account, and what keeps it current: the chats' live readings and the
//! transcript watchers.
use crate::daemon_index::usage_head::aggregate_worst_account_usage;
use indexmap::IndexMap;
use orq_agent_chat_3::agent_chat::session_router::ChatAwareSessionManager;
use orq_agent_chat_4::agent_chat::summary::ThreadUsageReading;
use orq_api_5::api_pkg::{AgentAccountAgent, AgentUsage, UsageAccount};
use orq_api_agent_chat_3::api_pkg::agent_chat::adapter_types::AccountHomeKind;
use orq_root_2::usage_tokens::UsageTokensScanner;
use orq_root_4::agent_accounts::{AgentAccountsService, ManagedAgent};
use orq_root_4::usage_sources::{
    ClaudeSourceOptions, ClaudeSourceState, ClaudeUsageSource, CodexSourceOptions, GrokSourceOptions, ShouldHideSystemUsageOptions, UsageSource,
    claude_live_usage_from_windows, create_claude_source, create_codex_source, create_grok_source, should_hide_system_usage,
};
use orq_root_4::usage_state::UsageStateFile;
use orq_root_5::usage::UsageService;
use rt::fs::{self, WatchOptions};
use rt::path::join;
use rt::time::{Timer, now_ms, set_timeout};
use rt::{Result, console, env, spawn};
use std::cell::RefCell;
use std::rc::Rc;

pub(super) struct AccountUsage {
    pub userhome: String,
    pub grok_cli_home: String,
    pub agent_accounts: Rc<AgentAccountsService>,
    pub sessions: Rc<ChatAwareSessionManager>,
    /// Each Claude source's last reading and endpoint timing, persisted: a restart shows the last numbers at once and never re-asks the
    /// rate-limited usage endpoint inside its window.
    pub state: Rc<UsageStateFile>,
    // Each source keeps its rate-limit backoff (429/Retry-After) and last good reading, so it MUST outlive a single recompute: a fresh one
    // per recompute would hammer the usage endpoints and drop the last known values. Keyed by home, "" for the System account.
    pub claude: RefCell<IndexMap<String, Rc<ClaudeUsageSource>>>,
    pub codex: RefCell<IndexMap<String, UsageSource>>,
    pub grok: RefCell<IndexMap<String, UsageSource>>,
}

impl AccountUsage {
    fn claude_source(&self, home: Option<&str>) -> Rc<ClaudeUsageSource> {
        let key = home.unwrap_or("");
        if let Some(source) = self.claude.borrow().get(key) {
            return source.clone();
        }
        let source = create_claude_source(ClaudeSourceOptions {
            userhome: self.userhome.clone(),
            now: Rc::new(now_ms),
            claude_home: home.map(str::to_owned),
            logger: Some(console::console()),
            state: Some(ClaudeSourceState { store: self.state.clone(), key: format!("claude:{key}") }),
        });
        self.claude.borrow_mut().insert(key.to_owned(), source.clone());
        source
    }

    fn codex_source(&self, home: Option<&str>) -> UsageSource {
        let accounts = self.agent_accounts.clone();
        create_codex_source(CodexSourceOptions {
            userhome: self.userhome.clone(),
            now: Rc::new(now_ms),
            codex_home: home.map(str::to_owned),
            // Every managed home links its sessions/ to the System one.
            shared_sessions: Some(Rc::new(move || accounts.list().accounts.iter().any(|account| account.agent == AgentAccountAgent::Codex))),
            logger: Some(console::console()),
        })
    }

    /// Grok System is the CLI login only. Managed homes are polled per account through their auth file, so they are NOT on the System
    /// chain.
    fn grok_source(&self, home: Option<&str>) -> UsageSource {
        create_grok_source(GrokSourceOptions {
            grok_home: self.grok_cli_home.clone(),
            auth_file: home.filter(|home| !home.is_empty()).map(|home| join(&[home, "auth.json"])),
            now: Rc::new(now_ms),
            logger: Some(console::console()),
        })
    }

    /// The one source of an agent's account; `None` is the System one.
    fn source(&self, agent: AgentAccountAgent, home: Option<&str>) -> UsageSource {
        let sources = match agent {
            AgentAccountAgent::Claude => return self.claude_source(home).as_source(),
            AgentAccountAgent::Codex => &self.codex,
            AgentAccountAgent::Grok => &self.grok,
        };
        let key = home.unwrap_or("");
        if let Some(source) = sources.borrow().get(key) {
            return source.clone();
        }
        let source = if agent == AgentAccountAgent::Codex { self.codex_source(home) } else { self.grok_source(home) };
        sources.borrow_mut().insert(key.to_owned(), source.clone());
        source
    }

    /// One agent's reading over its System login and its managed accounts.
    pub async fn read(self: Rc<Self>, agent: AgentAccountAgent) -> Result<Option<AgentUsage>> {
        let managed: Vec<_> = self.agent_accounts.list().accounts.into_iter().filter(|account| account.agent == agent).collect();
        // With managed accounts present, drop the System row when its credentials are expired (nothing refreshes them: a permanent "—") or
        // it is the same login as a managed account (a duplicate row). Skipping the fetch also avoids double-polling one account.
        let hide_system = !managed.is_empty()
            && should_hide_system_usage(
                managed_agent(agent),
                &ShouldHideSystemUsageOptions {
                    userhome: self.userhome.clone(),
                    now: now_ms(),
                    claude_home: None,
                    codex_home: None,
                    grok_home: (agent == AgentAccountAgent::Grok).then(|| self.grok_cli_home.clone()),
                    managed_homes: managed.iter().map(|account| self.agent_accounts.home_path(agent.as_str(), &account.id)).collect(),
                },
            )
            .await;
        let base = if hide_system { None } else { (self.source(agent, None))().await? };
        // No managed accounts: the System reading is the whole story (Grok already attaches a labeled account row from the credential email
        // when known).
        if managed.is_empty() {
            return Ok(base);
        }
        let mut accounts = Vec::new();
        // Only host-local sessions refresh their account, never those in a box.
        let live = self.sessions.host_local_account_ids();
        for account in managed {
            // Keep an idle account's token warm so its usage never renders stale.
            let _ = self.agent_accounts.ensure_fresh_for_usage(managed_agent(agent), &account.id, &live).await;
            let home = self.agent_accounts.home_path(agent.as_str(), &account.id);
            let usage = (self.source(agent, Some(&home)))().await.ok().flatten();
            let current = self.agent_accounts.list().accounts.into_iter().find(|candidate| candidate.id == account.id).unwrap_or_else(|| account.clone());
            let known = usage.is_some();
            let usage = usage.unwrap_or_default();
            accounts.push(UsageAccount {
                id: account.id,
                label: Some(account.label),
                available: usage.available,
                stale: !known || usage.stale,
                plan: usage.plan,
                session: usage.session,
                weekly: usage.weekly,
                scoped_windows: usage.scoped_windows,
                last_known: usage.last_known,
                login_expires_at: current.login_expires_at.or(usage.login_expires_at),
                needs_reauth: Some(current.needs_reauth || usage.needs_reauth == Some(true)),
                as_of: usage.as_of,
            });
        }
        // Strip any accounts the Grok source may have attached: the aggregate rebuilds the labeled list from the managed ones (+ System).
        let base = base.map(|base| AgentUsage { accounts: None, ..base });
        Ok(Some(aggregate_worst_account_usage(agent.as_str(), base.as_ref(), accounts, now_ms())))
    }

    /// Hand a Claude chat's own windows to its account's source. True when they changed what is shown.
    pub fn ingest_live(&self, reading: &ThreadUsageReading) -> bool {
        let limits = &reading.limits;
        let mut home = None;
        if limits.home == AccountHomeKind::Account {
            let accounts = self.agent_accounts.list().accounts;
            if !accounts.iter().any(|account| account.agent == AgentAccountAgent::Claude && account.id == limits.account_id) {
                return false;
            }
            home = Some(self.agent_accounts.home_path("claude", &limits.account_id));
        }
        let Some(live) = claude_live_usage_from_windows(&limits.windows, &limits.observed_at) else { return false };
        self.claude_source(home.as_deref()).ingest_live(live)
    }
}

const fn managed_agent(agent: AgentAccountAgent) -> ManagedAgent {
    match agent {
        AgentAccountAgent::Claude => ManagedAgent::Claude,
        AgentAccountAgent::Codex => ManagedAgent::Codex,
        AgentAccountAgent::Grok => ManagedAgent::Grok,
    }
}

/// Recompute usage when a transcript changes. With dozens of live agent sessions the watchers fire continuously: the debounce is coarse
/// and the transcript scan goes through the scanner's rate-limited entry point.
pub(super) fn watch_transcripts(userhome: &str, usage: &Rc<UsageService>, usage_tokens: &Rc<UsageTokensScanner>) {
    let debounce: Rc<RefCell<Option<Timer>>> = Rc::default();
    let nudge = {
        let (usage, usage_tokens) = (usage.clone(), usage_tokens.clone());
        move || {
            if let Some(timer) = debounce.borrow_mut().take() {
                timer.clear();
            }
            let (usage, usage_tokens) = (usage.clone(), usage_tokens.clone());
            let timer = set_timeout(5_000, move || {
                spawn(async move { usage.recompute().await }).detach();
                usage_tokens.request_recompute();
            });
            *debounce.borrow_mut() = Some(timer.unref());
        }
    };
    // Only the transcript roots: claude writes debug/statsig/todo files all over its config dir, and those must not trigger scans.
    let claude_config = env::truthy("CLAUDE_CONFIG_DIR").unwrap_or_else(|| join(&[userhome, ".claude"]));
    // The config dir while projects/ doesn't exist yet (first run): a watch can't attach to a missing dir, and transcripts would otherwise
    // go unwatched until a restart.
    let claude_projects = join(&[&claude_config, "projects"]);
    let codex_home = env::truthy("CODEX_HOME").unwrap_or_else(|| join(&[userhome, ".codex"]));
    let claude = if fs::sync::exists(&claude_projects) { claude_projects } else { claude_config };
    for dir in [join(&[&codex_home, "sessions"]), claude] {
        let nudge = nudge.clone();
        // The dir may not exist yet; the poll still covers it.
        let Ok(watcher) = fs::watch(&dir, WatchOptions { recursive: true, ..Default::default() }, move |_| nudge()) else { continue };
        let closing = watcher.clone();
        watcher.on_error(move |error| {
            console::warn(&format!("Usage watcher disabled for {dir}: {error:?}"));
            closing.close();
        });
    }
}
