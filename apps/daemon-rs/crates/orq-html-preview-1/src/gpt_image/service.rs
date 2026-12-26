//! Port of apps/daemon/src/gpt-image/service.ts
//!
//! The GPT Image plugin's daemon service (design `docs/superpowers/specs/2026-11-10-gpt-image-plugin-design.md` §5–§8, §10–§11): its settings, whether
//! `generate_image` is advertised, and one generation from account choice to project file.
//!
//! - **Settings** live in the plugin's `settings` in plugins.json (`stored_gpt_image_settings` reads them field by field; `update_plugin_settings` merges
//!   a change, keeping unknown keys).
//! - **Availability** (`tools_available`): the plugin is on and at least one Codex account is eligible (`accounts.rs`). Recomputed when plugins or accounts
//!   change; listeners hear a flip.
//! - **One call:** the candidates (`auto`: every eligible account, failing over once on an exhausted limit or a plan refusal; a pinned account alone), at
//!   most [`PER_ACCOUNT_CONCURRENCY`] calls in flight per account (the rest wait in order), the whole call bounded by [`GENERATE_TIMEOUT_MS`]. A 401
//!   renews the login once through `refresh_now`; a 401 with a fresh token flags the account `needs_reauth`.
//!
//! Storing the image as a thread attachment is the tool's (`store_chat_image`); this service writes the project copy only.
use super::accounts::GptImageAccountsPort;
use super::tool_port::{GptImageToolInput, GptImageToolPort, GptImageToolResult};
use super::upstream::{AbortableSleep, UpstreamDeps};
use crate::plugins::plugins_service::PluginSettingsHost;
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{GptImageSettings, GptImageSettingsResponse};
use rt::abort::AbortSignal;
use rt::console::Logger;
use rt::events::{Emitter, Subscription};
use rt::fetch::FetchFn;
use rt::{ErrorClass, Result};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// The whole call (queue wait, renewals, retries) is aborted after this.
pub const GENERATE_TIMEOUT_MS: i64 = 5 * 60_000;
/// Calls in flight per account; the rest wait in order.
pub const PER_ACCOUNT_CONCURRENCY: usize = 2;
/// At most this many reference images (the edits endpoint's cap).
pub const MAX_REFERENCE_IMAGES: usize = 5;
/// A prompt longer than this (UTF-16 units) is refused before anything is sent.
pub const MAX_PROMPT_CHARS: usize = 32_000;

rt::string_enum! {
    /// A [`GptImageSettingsError`]'s `code`.
    pub enum GptImageSettingsErrorCode {
        GptImageInvalid = "GPT_IMAGE_INVALID",
        GptImageUnknownAccount = "GPT_IMAGE_UNKNOWN_ACCOUNT",
    }
}

/// A refused settings change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GptImageSettingsError {
    pub code: GptImageSettingsErrorCode,
    pub message: String,
}
impl GptImageSettingsError {
    /// The route's status.
    pub const STATUS: u16 = 400;
    /// `new GptImageSettingsError(code, message)`.
    pub fn new(code: GptImageSettingsErrorCode, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }
}
impl ErrorClass for GptImageSettingsError {
    fn name(&self) -> Cow<'static, str> {
        "GptImageSettingsError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.as_str().to_owned())
    }
    fn props(&self) -> Map<String, Value> {
        Map::from_iter([("status".to_owned(), Self::STATUS.into())])
    }
}

/// What [`GptImageService::new`] takes.
#[derive(Clone)]
pub struct GptImageServiceDeps {
    /// The `PluginsService`.
    pub plugins: Rc<dyn PluginSettingsHost>,
    /// The `AgentAccountsService`; its `on_changed` is TS's `events`.
    pub accounts: Rc<dyn GptImageAccountsPort>,
    /// The workspaces sandbox root (read per call: `PUT /api/config/daemon` moves it).
    pub fs_root: Rc<dyn Fn() -> String>,
    /// The global `fetch` when `None`.
    pub fetch: Option<FetchFn>,
    /// Unix ms; `now_ms` when `None`.
    pub now: Option<Rc<dyn Fn() -> i64>>,
    /// A real timer when `None`.
    pub sleep: Option<AbortableSleep>,
    /// Only `warn` and `error` are used; nothing is logged without it.
    pub logger: Option<Rc<dyn Logger>>,
}
impl GptImageServiceDeps {
    /// The real network and clock, no logger.
    pub fn new(plugins: Rc<dyn PluginSettingsHost>, accounts: Rc<dyn GptImageAccountsPort>, fs_root: Rc<dyn Fn() -> String>) -> Self {
        Self { plugins, accounts, fs_root, fetch: None, now: None, sleep: None, logger: None }
    }
}

/// The GPT Image plugin's service.
pub struct GptImageService {
    /// For the plan reads an account change starts.
    me: Weak<Self>,
    deps: GptImageServiceDeps,
    upstream: UpstreamDeps,
    /// Account id → the plan its token names (read at start, on account changes, on each use).
    plans: RefCell<IndexMap<String, Option<String>>>,
    /// Accounts the endpoint answered with a plan refusal: blocked as Free until the next account change.
    refused_plans: RefCell<IndexSet<String>>,
    listeners: Emitter<()>,
    available: Cell<bool>,
    unsubscribe: RefCell<Vec<Subscription>>,
}

impl GptImageService {
    pub fn new(deps: GptImageServiceDeps) -> Rc<Self> {
        todo!()
    }

    // Lifecycle and availability

    /// Follow the plugin and the accounts from now on (after `PluginsService::start`); resolves once the plans were read.
    pub async fn start(&self) {
        todo!()
    }

    /// Stops following, and forgets every listener.
    pub fn stop(&self) {
        todo!()
    }

    /// Whether `generate_image` is advertised now: the plugin is on and an account can make images.
    pub fn tools_available(&self) -> bool {
        self.available.get()
    }

    /// Calls `listener` when the availability flipped, until `off()`.
    pub fn on_tools_change(&self, listener: impl Fn() + 'static) -> Subscription {
        self.listeners.on(move |()| listener())
    }

    /// Re-read every Codex account's plan from its token (never its refresh token), then recompute.
    pub async fn refresh_plans(&self) {
        todo!()
    }

    // Settings

    /// The stored settings over the defaults.
    pub fn settings(&self) -> GptImageSettings {
        todo!()
    }

    /// The settings and what the pane needs to show them.
    pub fn settings_response(&self) -> GptImageSettingsResponse {
        todo!()
    }

    /// `PUT`: a partial [`GptImageSettings`] (`Value::Null` for no body). `account` must be `"auto"` or an existing Codex account's id; a project `saveTo`
    /// needs a safe relative folder (`is_safe_gpt_image_folder`). Refuses with a [`GptImageSettingsError`].
    pub async fn update_settings(&self, body: &Value) -> Result<GptImageSettingsResponse> {
        todo!()
    }
}

#[async_trait(?Send)]
impl GptImageToolPort for GptImageService {
    async fn generate(&self, input: GptImageToolInput, signal: AbortSignal) -> Result<GptImageToolResult> {
        todo!()
    }
}
