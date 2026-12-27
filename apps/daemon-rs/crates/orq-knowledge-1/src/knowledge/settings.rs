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
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    KNOWLEDGE_CONCURRENCY_MIN, KNOWLEDGE_DEFAULT_SETTINGS, KnowledgeErrorCode, KnowledgeSettings, PluginId, SYSTEM_ACCOUNT_ID, knowledge_legacy_account_id,
    knowledge_legacy_account_policy,
};
use orq_config_3::config_pkg::{ACCOUNT_POLICY_SCHEMA, AccountPolicy, PluginState, stored_knowledge_settings};
use orq_knowledge_linking_1::knowledge::ports::KnowledgeSettingsPort;
use orq_knowledge_linking_1::knowledge::store::errors::KnowledgeLogger;
use orq_root_4::agent_accounts::AgentAccountsService;
use rt::events::{Emitter, Subscription};
use rt::json::{self, Map, Value};
use rt::{Error, ErrorClass, Result, str16};
use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::Rc;

/// What the settings need from `PluginsService` (which implements it).
pub use orq_html_preview_1::plugins::plugins_service::PluginSettingsHost as KnowledgeSettingsPlugins;

/// Longest model id accepted, in UTF-16 units (ids are short; this only bounds what is stored).
pub const KNOWLEDGE_MODEL_MAX: usize = 200;

/// `Number.MAX_SAFE_INTEGER`.
const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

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
    fn own_keys(&self) -> &'static [&'static str] {
        &["status", "code", "name"]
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
    let fields = stored_knowledge_settings(&PluginState { settings: stored.cloned(), ..PluginState::default() });
    let concurrency = fields.concurrency.filter(|concurrency| (KNOWLEDGE_CONCURRENCY_MIN..=MAX_SAFE_INTEGER).contains(concurrency));
    let account_id = fields.account_id;
    // Not stale: no `accountId`, or the one this build writes beside the policy.
    let current = |policy: &AccountPolicy| account_id.as_ref().is_none_or(|id| id.as_deref() == knowledge_legacy_account_id(policy));
    let account_policy = fields
        .account_policy
        .filter(current)
        .unwrap_or_else(|| knowledge_legacy_account_policy(account_id.as_ref().and_then(Option::as_deref), claude_account_ids));
    KnowledgeSettings {
        account_id: knowledge_legacy_account_id(&account_policy).map(str::to_owned),
        account_policy,
        model: fields.model.unwrap_or_else(|| KNOWLEDGE_DEFAULT_SETTINGS.model.clone()),
        concurrency: concurrency.unwrap_or(KNOWLEDGE_DEFAULT_SETTINGS.concurrency),
        relink: fields.relink.unwrap_or(KNOWLEDGE_DEFAULT_SETTINGS.relink),
    }
}

/// The settings. Its reads (`enabled`, `get`, `on_change`) are its [`KnowledgeSettingsPort`].
pub struct KnowledgeSettingsService {
    options: KnowledgeSettingsServiceOptions,
    listeners: Emitter<()>,
    /// [`Self::key`] as last told to the listeners.
    snapshot: RefCell<String>,
    following: RefCell<Option<Subscription>>,
}
impl KnowledgeSettingsService {
    /// Follows the plugins service from here on.
    pub fn new(options: KnowledgeSettingsServiceOptions) -> Rc<Self> {
        let plugins = options.plugins.clone();
        let settings = Rc::new(Self { options, listeners: Emitter::new(), snapshot: RefCell::default(), following: RefCell::default() });
        settings.snapshot.replace(settings.key());
        let weak = Rc::downgrade(&settings);
        let subscription = plugins.on_changed(Rc::new(move || {
            if let Some(settings) = weak.upgrade() {
                settings.publish_if_changed();
            }
        }));
        settings.following.replace(Some(subscription));
        settings
    }
    /// Stop following the plugins service.
    pub fn dispose(&self) {
        if let Some(subscription) = self.following.take() {
            subscription.off();
        }
        self.listeners.remove_all();
    }
    fn claude_account_ids(&self) -> Vec<String> {
        self.options.accounts.accounts().into_iter().filter(|account| account.agent == "claude").map(|account| account.id).collect()
    }
    /// Validate and store a partial update; fields absent from `body` keep their value, and keys this build does not know are ignored. Resolves the settings
    /// as stored. Refused with [`KnowledgeSettingsError`] (400): `KNOWLEDGE_INVALID`, or `KNOWLEDGE_UNKNOWN_ACCOUNT` for a policy account of another agent, or
    /// a legacy `accountId` that is no Claude account. A request without a body is `Value::Null`.
    pub async fn update(&self, body: &Value) -> Result<KnowledgeSettings> {
        let patch = self.validate(body)?;
        if !patch.is_empty() {
            self.options.plugins.update_plugin_settings(PluginId::KnowledgeGraph, patch).await?;
            self.publish_if_changed();
        }
        Ok(self.get())
    }

    /// The stored-settings patch (a key set to `None` is removed from the record).
    fn validate(&self, body: &Value) -> Result<IndexMap<String, Option<Value>>> {
        let Some(input) = body.as_object() else {
            return Err(invalid("Send a JSON object with accountPolicy, model, concurrency and/or relink."));
        };
        let mut patch = IndexMap::new();
        if let Some(policy) = input.get("accountPolicy") {
            let policy = self.validate_policy(policy)?;
            // What a build that predates policies runs instead (see the module comment).
            let legacy = knowledge_legacy_account_id(&json::from_ref(&policy)?).map(Value::from);
            patch.insert("accountPolicy".to_owned(), Some(policy));
            patch.insert("accountId".to_owned(), Some(legacy.unwrap_or_default()));
        } else if let Some(account_id) = input.get("accountId") {
            // An older client's single account: stored alone, so the record means what it chose.
            match account_id {
                Value::Null => {}
                Value::String(id) if !str16::trim(id).is_empty() => self.check_account(id, false)?,
                _ => return Err(invalid("`accountId` must be null (automatic) or a Claude account id.")),
            }
            patch.insert("accountId".to_owned(), Some(account_id.clone()));
            patch.insert("accountPolicy".to_owned(), None);
        }
        if let Some(model) = input.get("model") {
            let stored = match model {
                Value::Null => Value::Null,
                Value::String(model) if !str16::trim(model).is_empty() => {
                    let model = str16::trim(model);
                    if str16::len(model) > KNOWLEDGE_MODEL_MAX {
                        return Err(invalid(format!("`model` is longer than {KNOWLEDGE_MODEL_MAX} characters.")));
                    }
                    model.into()
                }
                _ => return Err(invalid("`model` must be null (the default) or a model name.")),
            };
            patch.insert("model".to_owned(), Some(stored));
        }
        if let Some(concurrency) = input.get("concurrency") {
            let Some(concurrency) = json::int(concurrency).filter(|concurrency| (KNOWLEDGE_CONCURRENCY_MIN..=MAX_SAFE_INTEGER).contains(concurrency)) else {
                return Err(invalid(format!("`concurrency` must be a whole number of at least {KNOWLEDGE_CONCURRENCY_MIN}.")));
            };
            patch.insert("concurrency".to_owned(), Some(concurrency.into()));
        }
        if let Some(relink) = input.get("relink") {
            if !relink.is_boolean() {
                return Err(invalid("`relink` must be true or false."));
            }
            patch.insert("relink".to_owned(), Some(relink.clone()));
        }
        Ok(patch)
    }

    /// The workflow Agent block's policy schema (its defaults filled, unknown keys kept), each listed account once. As in a workflow, an id no account has is
    /// accepted (the selector skips it at run time); only another agent's account is refused.
    fn validate_policy(&self, value: &Value) -> Result<Value> {
        if !value.is_object() {
            return Err(invalid("`accountPolicy` must be an account policy object."));
        }
        let mut policy = ACCOUNT_POLICY_SCHEMA.safe_parse(value).map_err(|error| {
            let issue = error.first();
            let place = issue.filter(|issue| !issue.path.is_empty()).map_or_else(String::new, |issue| format!(".{}", issue.path_join(".")));
            let message = issue.map_or("is not an account policy", |issue| &issue.message);
            invalid(format!("`accountPolicy{place}`: {message}."))
        })?;
        if let Some(Value::Array(accounts)) = policy.get_mut("accounts") {
            let mut once: Vec<Value> = Vec::with_capacity(accounts.len());
            for id in accounts.drain(..) {
                if !once.contains(&id) {
                    once.push(id);
                }
            }
            for id in once.iter().filter_map(Value::as_str).filter(|id| *id != SYSTEM_ACCOUNT_ID) {
                self.check_account(id, true)?;
            }
            *accounts = once;
        }
        Ok(policy)
    }

    /// Refuses `KNOWLEDGE_UNKNOWN_ACCOUNT` when `id` is another agent's account, or no account's unless `allow_unknown`.
    fn check_account(&self, id: &str, allow_unknown: bool) -> Result<()> {
        let account = self.options.accounts.accounts().into_iter().find(|candidate| candidate.id == id);
        let shown = json::quote(&str16::slice(id, 0, 100));
        match account {
            None if allow_unknown => Ok(()),
            None => Err(unknown_account(format!("There is no agent account {shown}."))),
            Some(account) if account.agent != "claude" => {
                Err(unknown_account(format!("The account {shown} is a {} account; indexing runs on Claude accounts.", account.agent)))
            }
            Some(_) => Ok(()),
        }
    }

    fn key(&self) -> String {
        json::stringify(&(self.enabled(), self.get()))
    }

    fn publish_if_changed(&self) {
        let next = self.key();
        if next == *self.snapshot.borrow() {
            return;
        }
        self.snapshot.replace(next);
        self.listeners.emit(&());
    }
}
impl KnowledgeSettingsPort for KnowledgeSettingsService {
    fn enabled(&self) -> bool {
        self.options.plugins.is_enabled(PluginId::KnowledgeGraph)
    }
    fn get(&self) -> KnowledgeSettings {
        knowledge_settings_from(self.options.plugins.plugin_settings(PluginId::KnowledgeGraph).as_ref(), &self.claude_account_ids())
    }
    /// Called when the plugin is turned on or off, or its settings change.
    fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription {
        self.listeners.on(move |()| listener())
    }
}

fn invalid(message: impl Into<String>) -> Error {
    KnowledgeSettingsError::new(400, KnowledgeErrorCode::Invalid, message).into()
}

fn unknown_account(message: impl Into<String>) -> Error {
    KnowledgeSettingsError::new(400, KnowledgeErrorCode::UnknownAccount, message).into()
}

#[cfg(test)]
#[path = "settings_test.rs"]
mod settings_test;
