//! Port of apps/daemon/src/knowledge/settings.ts
//!
//! The Knowledge Graph plugin's settings ([`KnowledgeSettings`]: the indexing account policy, model and concurrency), stored on the plugin's plugins.json
//! record as `settings` through `PluginsService` (its file queue, its broadcast), and [`KnowledgeSettingsPort`] over it.
//!
//! Reads are tolerant (a field of the wrong type or out of range reads as its default, the policy field by field; other keys in the object, including
//! another build's, are kept on write); writes are validated: concurrency within KNOWLEDGE_CONCURRENCY_MIN or more, `accountPolicy` by the workflow policy
//! schema with no listed account another agent's (an id no account has is kept, as a workflow keeps it, and the selector skips it), `model` null or a
//! non-empty string.
//!
//! Older builds read only `accountId`. A policy is therefore stored with the `accountId` that approximates it for them (`knowledge_legacy_account_id`: a
//! fixed order's first account, else null = automatic), and a legacy `accountId` update (an older client) drops the stored policy so the record means what
//! that client chose.
//!
//! A reader tells that an older build changed the account by the stored pair no longer matching. After a downgrade, an older build that rewrites
//! `accountId` twice and back to the first value (A→B→A) makes the pair match again, so the earlier policy comes back; this cannot be detected, since older
//! builds keep the keys they do not know.
use orq_api_5::api_pkg::{KnowledgeErrorCode, KnowledgeSettings};
use orq_knowledge_linking_1::knowledge::ports::KnowledgeSettingsPort;
use orq_knowledge_linking_1::knowledge::store::errors::KnowledgeLogger;
use orq_root_4::agent_accounts::AgentAccountsService;
use rt::events::Subscription;
use rt::json::{Map, Value};
use rt::{ErrorClass, Result};
use std::borrow::Cow;
use std::rc::Rc;

/// What the settings need from `PluginsService` (which implements it).
pub use orq_html_preview_1::plugins::plugins_service::PluginSettingsHost as KnowledgeSettingsPlugins;

/// Longest model id accepted, in UTF-16 units (ids are short; this only bounds what is stored).
pub const KNOWLEDGE_MODEL_MAX: usize = 200;

/// A refusal the settings routes answer: `status` with `{ code, message }`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KnowledgeSettingsError {
    /// 400, 404, 409 or 500.
    pub status: u16,
    pub code: KnowledgeErrorCode,
    pub message: String,
}
impl KnowledgeSettingsError {
    pub fn new(status: u16, code: KnowledgeErrorCode, message: impl Into<String>) -> Self {
        Self { status, code, message: message.into() }
    }
}
impl ErrorClass for KnowledgeSettingsError {
    fn name(&self) -> Cow<'static, str> {
        "KnowledgeSettingsError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.as_str().to_owned())
    }
    fn props(&self) -> Map<String, Value> {
        Map::from_iter([("status".to_owned(), self.status.into())])
    }
}

/// A managed account, as the settings read it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KnowledgeSettingsAccount {
    pub id: String,
    /// `"claude"`, `"codex"`, …
    pub agent: String,
}

/// What the settings need from `AgentAccountsService` (which implements it): the managed accounts, in their order.
pub trait KnowledgeSettingsAccounts {
    /// TS `list().accounts`.
    fn accounts(&self) -> Vec<KnowledgeSettingsAccount>;
}
impl KnowledgeSettingsAccounts for AgentAccountsService {
    fn accounts(&self) -> Vec<KnowledgeSettingsAccount> {
        let accounts = self.list().accounts;
        accounts.into_iter().map(|account| KnowledgeSettingsAccount { id: account.id, agent: account.agent.as_str().to_owned() }).collect()
    }
}

/// Options of [`KnowledgeSettingsService::new`].
#[derive(Clone)]
pub struct KnowledgeSettingsServiceOptions {
    pub plugins: Rc<dyn KnowledgeSettingsPlugins>,
    pub accounts: Rc<dyn KnowledgeSettingsAccounts>,
    /// `console` when `None`; only `warn` is used.
    pub logger: Option<Rc<dyn KnowledgeLogger>>,
}

/// The stored `settings` value (`None`: none), read field by field over the defaults. `claude_account_ids` (the host's Claude accounts, in their order) is
/// what a legacy `accountId` means as a policy.
///
/// The policy is the stored `accountPolicy`, unless the record carries none, or its `accountId` is no longer the one this build writes beside the policy
/// (`knowledge_legacy_account_id`): then a build that predates policies (whose only account setting is `accountId`) chose the account after the policy was
/// saved, and that later choice wins. Either way the legacy `accountId` maps exactly to what that build runs (`knowledge_legacy_account_policy`).
pub fn knowledge_settings_from(stored: Option<&Value>, claude_account_ids: &[String]) -> KnowledgeSettings {
    let _ = (stored, claude_account_ids);
    todo!()
}

/// The settings. Its reads (`enabled`, `get`, `on_change`) are its [`KnowledgeSettingsPort`].
pub struct KnowledgeSettingsService {
    _state: (),
}
impl KnowledgeSettingsService {
    /// Follows the plugins service from here on.
    pub fn new(options: KnowledgeSettingsServiceOptions) -> Rc<Self> {
        let _ = options;
        todo!()
    }
    /// Stop following the plugins service.
    pub fn dispose(&self) {
        todo!()
    }
    /// Validate and store a partial update; fields absent from `body` keep their value, and keys this build does not know are ignored. Resolves the settings
    /// as stored. Refused with [`KnowledgeSettingsError`] (400): `KNOWLEDGE_INVALID`, or `KNOWLEDGE_UNKNOWN_ACCOUNT` for a policy account of another agent, or
    /// a legacy `accountId` that is no Claude account. A request without a body is `Value::Null`.
    pub async fn update(&self, body: &Value) -> Result<KnowledgeSettings> {
        let _ = body;
        todo!()
    }
}
impl KnowledgeSettingsPort for KnowledgeSettingsService {
    fn enabled(&self) -> bool {
        todo!()
    }
    fn get(&self) -> KnowledgeSettings {
        todo!()
    }
    /// Called when the plugin is turned on or off, or its settings change.
    fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription {
        let _ = listener;
        todo!()
    }
}
