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
use super::accounts::{
    CandidateAccounts, CodexAccountView, CredentialsForOptions, GptImageAccountsPort, account_block, account_info, active_account_id, candidate_accounts,
    codex_account_views, credentials_for, needs_sign_in,
};
use super::errors::{DISABLED_MESSAGE, FREE_PLAN_MESSAGE, GptImageError, GptImageErrorCode, needs_sign_in_message, quota_message};
use super::storage::{PlannedSave, PlannedSaveInput, SaveIntoProjectInput, planned_save, prompt_slug, save_into_project};
use super::tool_port::{GptImageToolInput, GptImageToolPort, GptImageToolResult};
use super::upstream::{AbortableSleep, ImageRequestInput, UpstreamDeps, UpstreamError, UpstreamFailure, UpstreamImage, post_image_request};
use crate::plugins::plugins_service::PluginSettingsHost;
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    AgentAccount, AgentAccountAgent, ChatImageMimeType, GPT_IMAGE_DEFAULT_PROJECT_FOLDER, GPT_IMAGE_DEFAULT_SETTINGS, GptImageSaveTo, GptImageSettings,
    GptImageSettingsResponse, PluginId,
};
use orq_config_3::config_pkg::{PluginState, StoredGptImageSaveTo, is_safe_gpt_image_folder, stored_gpt_image_settings};
use orq_mcp_5::mcp::chat_images::sniff_image;
use rt::abort::AbortSignal;
use rt::console::Logger;
use rt::events::{Emitter, Subscription};
use rt::fetch::FetchFn;
use rt::promise::Deferred;
use rt::{Error, ErrorClass, Result, json, str16};
use serde_json::{Map, Value, json};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::{Rc, Weak};

#[cfg(test)]
#[path = "service_test.rs"]
mod service_test;

/// The whole call (queue wait, renewals, retries) is aborted after this.
pub const GENERATE_TIMEOUT_MS: i64 = 5 * 60_000;
/// Calls in flight per account; the rest wait in order.
pub const PER_ACCOUNT_CONCURRENCY: usize = 2;
/// At most this many reference images (the edits endpoint's cap).
pub const MAX_REFERENCE_IMAGES: usize = 5;
/// A prompt longer than this (UTF-16 units) is refused before anything is sent.
pub const MAX_PROMPT_CHARS: usize = 32_000;

fn extension(mime_type: ChatImageMimeType) -> &'static str {
    match mime_type {
        ChatImageMimeType::Png => ".png",
        ChatImageMimeType::Jpeg => ".jpg",
        ChatImageMimeType::Webp => ".webp",
        ChatImageMimeType::Gif => ".gif",
    }
}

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

async fn abortable_sleep(ms: i64, signal: AbortSignal) -> Result<()> {
    signal.throw_if_aborted()?;
    let done = Deferred::new();
    let promise = done.promise();
    let (wake, reject) = (done.clone(), done);
    let timer = rt::time::set_timeout(ms, move || _ = wake.resolve(Ok(())));
    let id = signal.on_abort(move |reason| {
        timer.clear();
        reject.reject(reason.clone());
    });
    let slept = promise.await;
    signal.off(id);
    slept
}

/// A FIFO gate of `limit` slots; a waiter leaves the queue when its signal aborts.
struct Gate {
    limit: usize,
    active: Cell<usize>,
    next: Cell<u64>,
    waiting: RefCell<VecDeque<(u64, Deferred<Result<()>>)>>,
}
impl Gate {
    fn new(limit: usize) -> Rc<Self> {
        Rc::new(Self { limit, active: Cell::new(0), next: Cell::new(0), waiting: RefCell::default() })
    }

    async fn run<T>(self: &Rc<Self>, signal: &AbortSignal, work: impl Future<Output = Result<T>>) -> Result<T> {
        if self.active.get() >= self.limit {
            signal.throw_if_aborted()?;
            let id = self.next.replace(self.next.get() + 1);
            let turn = Deferred::new();
            self.waiting.borrow_mut().push_back((id, turn.clone()));
            let (me, left) = (Rc::downgrade(self), turn.clone());
            let on_abort = signal.on_abort(move |reason| {
                if let Some(me) = me.upgrade() {
                    me.waiting.borrow_mut().retain(|(waiter, _)| *waiter != id);
                }
                left.reject(reason.clone());
            });
            let started = turn.promise().await;
            signal.off(on_abort);
            started?;
        } else {
            self.active.set(self.active.get() + 1);
        }
        let done = work.await;
        // The slot passes straight to the next waiter (so `active` never dips under a busy gate). One whose signal aborted has left the queue.
        let next = self.waiting.borrow_mut().pop_front();
        match next {
            Some((_, turn)) => _ = turn.resolve(Ok(())),
            None => self.active.set(self.active.get() - 1),
        }
        done
    }
}

/// The GPT Image plugin's service.
pub struct GptImageService {
    /// For the plan reads an account change starts, and the calls, which outlive their callers.
    me: Weak<Self>,
    deps: GptImageServiceDeps,
    upstream: UpstreamDeps,
    /// Account id → the plan its token names (read at start, on account changes, on each use).
    plans: RefCell<IndexMap<String, Option<String>>>,
    /// Accounts the endpoint answered with a plan refusal: blocked as Free until the next account change.
    refused_plans: RefCell<IndexSet<String>>,
    gates: RefCell<IndexMap<String, Rc<Gate>>>,
    listeners: Emitter<()>,
    available: Cell<bool>,
    unsubscribe: RefCell<Vec<Subscription>>,
}

impl GptImageService {
    pub fn new(deps: GptImageServiceDeps) -> Rc<Self> {
        let upstream = UpstreamDeps {
            fetch: deps.fetch.clone().unwrap_or_else(rt::fetch::global_fetch),
            sleep: deps.sleep.clone().unwrap_or_else(|| Rc::new(|ms, signal| Box::pin(abortable_sleep(ms, signal)))),
            now: deps.now.clone().unwrap_or_else(|| Rc::new(rt::time::now_ms)),
            logger: deps.logger.clone(),
        };
        Rc::new_cyclic(|me| Self {
            me: me.clone(),
            deps,
            upstream,
            plans: RefCell::default(),
            refused_plans: RefCell::default(),
            gates: RefCell::default(),
            listeners: Emitter::new(),
            available: Cell::new(false),
            unsubscribe: RefCell::default(),
        })
    }

    fn now(&self) -> i64 {
        (self.upstream.now)()
    }

    fn warn(&self, line: &str) {
        if let Some(logger) = &self.deps.logger {
            logger.warn(line);
        }
    }

    fn error(&self, line: &str) {
        if let Some(logger) = &self.deps.logger {
            logger.error(line);
        }
    }

    // Lifecycle and availability

    /// Follow the plugin and the accounts from now on (after `PluginsService::start`); resolves once the plans were read.
    pub async fn start(&self) {
        let me = self.me.clone();
        let plugins = self.deps.plugins.on_changed(Rc::new(move || {
            if let Some(me) = me.upgrade() {
                me.recompute();
            }
        }));
        self.unsubscribe.borrow_mut().push(plugins);
        let me = self.me.clone();
        let accounts = self.deps.accounts.on_changed(Rc::new(move || {
            if let Some(me) = me.upgrade() {
                me.refused_plans.borrow_mut().clear();
                rt::spawn(async move { me.refresh_plans().await }).detach();
            }
        }));
        self.unsubscribe.borrow_mut().extend(accounts);
        self.refresh_plans().await;
    }

    /// Stops following, and forgets every listener.
    pub fn stop(&self) {
        self.unsubscribe.take().iter().for_each(Subscription::off);
        self.listeners.remove_all();
    }

    /// Whether `generate_image` is advertised now: the plugin is on and an account can make images.
    pub fn tools_available(&self) -> bool {
        self.available.get()
    }

    /// Calls `listener` when the availability flipped, until `off()`.
    pub fn on_tools_change(&self, listener: impl Fn() + 'static) -> Subscription {
        self.listeners.on(move |()| listener())
    }

    fn enabled(&self) -> bool {
        self.deps.plugins.is_enabled(PluginId::GptImage)
    }

    fn views(&self) -> Vec<CodexAccountView> {
        let mut views = codex_account_views(&self.deps.accounts.list(), &self.plans.borrow());
        let refused = self.refused_plans.borrow();
        for view in views.iter_mut().filter(|view| refused.contains(&view.id)) {
            view.plan = Some("free".to_owned());
        }
        views
    }

    fn recompute(&self) {
        let next = self.enabled() && self.views().iter().any(|view| account_block(view).is_none());
        if self.available.replace(next) != next {
            self.listeners.emit(&());
        }
    }

    /// Re-read every Codex account's plan from its token (never its refresh token), then recompute.
    pub async fn refresh_plans(&self) {
        let is_codex = |account: &AgentAccount| account.agent == AgentAccountAgent::Codex;
        let codex: Vec<String> = self.deps.accounts.list().into_iter().filter(is_codex).map(|account| account.id).collect();
        self.plans.borrow_mut().retain(|id, _| codex.contains(id));
        for id in codex {
            let login = self.deps.accounts.codex_login(&id).await.ok().flatten();
            self.plans.borrow_mut().insert(id, login.and_then(|login| login.plan));
        }
        self.recompute();
    }

    // Settings

    /// The stored settings over the defaults.
    pub fn settings(&self) -> GptImageSettings {
        let stored = stored_gpt_image_settings(&PluginState { settings: self.deps.plugins.plugin_settings(PluginId::GptImage), ..Default::default() });
        let save_to = match stored.save_to {
            Some(StoredGptImageSaveTo::Project { folder }) => {
                GptImageSaveTo::Project { folder: folder.unwrap_or_else(|| GPT_IMAGE_DEFAULT_PROJECT_FOLDER.to_owned()) }
            }
            _ => GPT_IMAGE_DEFAULT_SETTINGS.save_to.clone(),
        };
        GptImageSettings { account: stored.account.unwrap_or_else(|| GPT_IMAGE_DEFAULT_SETTINGS.account.clone()), save_to }
    }

    /// The settings and what the pane needs to show them.
    pub fn settings_response(&self) -> GptImageSettingsResponse {
        let settings = self.settings();
        let views = self.views();
        let active_account_id = active_account_id(&views, &settings.account);
        GptImageSettingsResponse { settings, accounts: views.iter().map(account_info).collect(), active_account_id }
    }

    /// `PUT`: a partial [`GptImageSettings`] (`Value::Null` for no body). `account` must be `"auto"` or an existing Codex account's id; a project `saveTo`
    /// needs a safe relative folder (`is_safe_gpt_image_folder`). Refuses with a [`GptImageSettingsError`].
    pub async fn update_settings(&self, body: &Value) -> Result<GptImageSettingsResponse> {
        let invalid = |message: &str| Err(GptImageSettingsError::new(GptImageSettingsErrorCode::GptImageInvalid, message).into());
        let Some(record) = body.as_object() else { return invalid("Send a JSON object.") };
        let mut patch = IndexMap::new();
        if let Some(account) = record.get("account") {
            let Some(id) = account.as_str().filter(|id| !id.is_empty()) else {
                return invalid("account must be \"auto\" or a Codex account id.");
            };
            if id != "auto" && !self.deps.accounts.list().iter().any(|account| account.agent == AgentAccountAgent::Codex && account.id == id) {
                return Err(GptImageSettingsError::new(GptImageSettingsErrorCode::GptImageUnknownAccount, "No Codex account has that id.").into());
            }
            patch.insert("account".to_owned(), Some(account.clone()));
        }
        if let Some(save_to) = record.get("saveTo") {
            let Some(save_to) = save_to.as_object() else {
                return invalid("saveTo must be {kind: \"chat\"} or {kind: \"project\", folder}.");
            };
            let stored = match save_to.get("kind").and_then(Value::as_str) {
                Some("chat") => json!({ "kind": "chat" }),
                Some("project") => {
                    let folder = match save_to.get("folder") {
                        None => Some(GPT_IMAGE_DEFAULT_PROJECT_FOLDER),
                        Some(folder) => folder.as_str().map(str16::trim),
                    };
                    let Some(folder) = folder.filter(|folder| is_safe_gpt_image_folder(folder)) else {
                        return invalid("The folder must be a path inside the project, like assets/generated (no leading /, no ..).");
                    };
                    json!({ "kind": "project", "folder": folder.trim_end_matches('/') })
                }
                _ => return invalid("saveTo.kind must be \"chat\" or \"project\"."),
            };
            patch.insert("saveTo".to_owned(), Some(stored));
        }
        if !patch.is_empty() {
            self.deps.plugins.update_plugin_settings(PluginId::GptImage, patch).await?;
        }
        Ok(self.settings_response())
    }

    // generate_image

    fn gate(&self, account_id: &str) -> Rc<Gate> {
        self.gates.borrow_mut().entry(account_id.to_owned()).or_insert_with(|| Gate::new(PER_ACCOUNT_CONCURRENCY)).clone()
    }

    async fn generate_now(&self, input: GptImageToolInput, signal: AbortSignal) -> Result<GptImageToolResult> {
        let refuse = |code, message: &str| Err(GptImageError::new(code, message).into());
        if !self.enabled() {
            return refuse(GptImageErrorCode::GptImageDisabled, DISABLED_MESSAGE);
        }
        let prompt = str16::trim(&input.prompt).to_owned();
        if prompt.is_empty() {
            return refuse(GptImageErrorCode::InvalidArgument, "prompt: say what to make or change.");
        }
        if str16::len(&prompt) > MAX_PROMPT_CHARS {
            return refuse(GptImageErrorCode::InvalidArgument, &format!("prompt: at most {MAX_PROMPT_CHARS} characters."));
        }
        if input.images.len() > MAX_REFERENCE_IMAGES {
            return refuse(GptImageErrorCode::InvalidArgument, &format!("images: at most {MAX_REFERENCE_IMAGES}."));
        }
        let settings = self.settings();
        // A save_as outside the project is refused before anything is sent.
        let save = planned_save(PlannedSaveInput {
            save_as: input.save_as.as_deref(),
            setting: &settings.save_to,
            project_path: &input.project_path,
            in_box: input.in_box,
        })?;
        let CandidateAccounts { candidates: mut tries, pinned } = candidate_accounts(&self.views(), &settings.account)?;
        tries.truncate(if pinned { 1 } else { 2 });

        let timeout = AbortSignal::timeout(GENERATE_TIMEOUT_MS);
        let call_signal = AbortSignal::any(&[signal.clone(), timeout.clone()]);
        let request = ImageRequestInput { prompt: prompt.clone(), images: input.images, transparent: input.transparent };
        let (image, account) = match self.first_that_answers(&tries, pinned, &request, &call_signal).await {
            Ok(Some(made)) => made,
            Ok(None) => return refuse(GptImageErrorCode::GptImageUnexpected, "Unexpected response from ChatGPT."),
            Err(error) => {
                // A login flagged on the way (needs signing in) may leave no account that can make images.
                self.recompute();
                if signal.aborted() {
                    return refuse(GptImageErrorCode::Cancelled, "The call was cancelled.");
                }
                if timeout.aborted() {
                    return refuse(GptImageErrorCode::GptImageTimeout, "The image took longer than 5 minutes. Try again, perhaps with a simpler prompt.");
                }
                return Err(match tries.last() {
                    Some(last) => self.refusal(error, last)?.into(),
                    None => error,
                });
            }
        };

        let Some(sniffed) = sniff_image(&image.bytes) else {
            self.warn(&format!("gpt-image: the image endpoint sent {} bytes that are no PNG, JPEG, WebP or GIF", image.bytes.len()));
            return refuse(GptImageErrorCode::GptImageUnexpected, "Unexpected response from ChatGPT.");
        };
        let ext = extension(sniffed.mime_type);
        let (width, height) = sniffed.width.zip(sniffed.height).unzip();
        let mut result = GptImageToolResult {
            bytes: image.bytes.clone(),
            mime_type: sniffed.mime_type,
            name: format!("{}{ext}", prompt_slug(&prompt)),
            width,
            height,
            transparent: image.background.map_or(input.transparent, |background| background == "transparent"),
            revised_prompt: image.revised_prompt,
            account: account.label,
            path: None,
            relative_path: None,
            note: None,
        };
        let (project_path, target) = match save {
            PlannedSave::Chat { reason } => {
                result.note = reason;
                return Ok(result);
            }
            PlannedSave::Project { project_path, target } => (project_path, target),
        };
        let fs_root = (self.deps.fs_root)();
        match save_into_project(SaveIntoProjectInput { fs_root, project_path, target, prompt, bytes: image.bytes, ext: ext.to_owned() }).await {
            Ok(written) => {
                result.path = Some(written.path);
                result.relative_path = Some(written.relative_path);
            }
            Err(error) if error.is::<GptImageError>() => {
                let why = error.message().strip_prefix("save_as: ").unwrap_or(error.message());
                result.note = Some(format!("Not written into the project: {why}"));
            }
            Err(error) => {
                self.error(&format!("gpt-image: the project copy could not be written {}", error.message()));
                result.note = Some("Not written into the project: the file could not be written. The image is kept with the chat.".to_owned());
            }
        }
        Ok(result)
    }

    /// The image of the first account that makes it, and that account: the next one is tried only after an exhausted limit or a plan refusal, never when
    /// the account is pinned.
    async fn first_that_answers(
        &self,
        tries: &[CodexAccountView],
        pinned: bool,
        request: &ImageRequestInput,
        signal: &AbortSignal,
    ) -> Result<Option<(UpstreamImage, CodexAccountView)>> {
        for (index, account) in tries.iter().enumerate() {
            let error = match self.gate(&account.id).run(signal, self.call_with(account, request, signal)).await {
                Ok(image) => return Ok(Some((image, account.clone()))),
                Err(error) => error,
            };
            let failure = error.downcast_ref::<UpstreamError>().map(|error| &error.failure);
            let Some(failure @ (UpstreamFailure::Quota { .. } | UpstreamFailure::FreePlan)) = failure.filter(|_| !pinned && index + 1 < tries.len()) else {
                return Err(error);
            };
            if *failure == UpstreamFailure::FreePlan {
                self.refused_plans.borrow_mut().insert(account.id.clone());
            }
            self.warn(&format!("gpt-image: {} answered {}; trying the next account", account.label, failure.kind()));
        }
        Ok(None)
    }

    /// One account's call: its login (renewed when due), the request, one renewal after a 401.
    async fn call_with(&self, account: &CodexAccountView, request: &ImageRequestInput, signal: &AbortSignal) -> Result<UpstreamImage> {
        let accounts = &*self.deps.accounts;
        let refused = |answer: &Result<UpstreamImage>| {
            let error = answer.as_ref().err().and_then(|error| error.downcast_ref::<UpstreamError>());
            error.is_some_and(|error| error.failure == UpstreamFailure::Auth)
        };
        let login = credentials_for(accounts, account, self.now(), CredentialsForOptions::default()).await?;
        self.note_plan(&account.id, &login.plan);
        let answer = post_image_request(&self.upstream, &login.credentials, request, signal).await;
        if !refused(&answer) {
            return answer;
        }
        if login.refreshed {
            return Err(needs_sign_in(accounts, account).await);
        }
        // The token was refused before it was due: renew it once.
        let login = credentials_for(accounts, account, self.now(), CredentialsForOptions { force: true }).await?;
        self.note_plan(&account.id, &login.plan);
        let answer = post_image_request(&self.upstream, &login.credentials, request, signal).await;
        if refused(&answer) {
            return Err(needs_sign_in(accounts, account).await);
        }
        answer
    }

    fn note_plan(&self, id: &str, plan: &Option<String>) {
        if self.plans.borrow().get(id) == Some(plan) {
            return;
        }
        self.plans.borrow_mut().insert(id.to_owned(), plan.clone());
        self.recompute();
    }

    /// The §11 refusal for a failed call. Fails as [`quota_message`] does.
    fn refusal(&self, error: Error, account: &CodexAccountView) -> Result<GptImageError> {
        if let Some(refused) = error.downcast_ref::<GptImageError>() {
            return Ok(refused.clone());
        }
        let Some(UpstreamError { failure }) = error.downcast_ref::<UpstreamError>() else {
            self.error(&format!("gpt-image: a call failed {}", error.message()));
            return Ok(GptImageError::new(GptImageErrorCode::GptImageUnavailable, "ChatGPT could not be reached. Try again in a minute."));
        };
        let (code, message) = match failure {
            UpstreamFailure::Quota { resets_at } => (GptImageErrorCode::GptImageQuota, quota_message(&account.label, *resets_at)?),
            UpstreamFailure::FreePlan => {
                self.refused_plans.borrow_mut().insert(account.id.clone());
                self.recompute();
                (GptImageErrorCode::GptImageFreePlan, FREE_PLAN_MESSAGE.to_owned())
            }
            UpstreamFailure::Safety { message } => (GptImageErrorCode::GptImageRefused, format!("ChatGPT refused this image: {message}")),
            UpstreamFailure::Invalid { message } => (GptImageErrorCode::GptImageInvalid, format!("ChatGPT refused the request: {message}")),
            UpstreamFailure::Auth => (GptImageErrorCode::GptImageNeedsSignIn, needs_sign_in_message(&account.label)),
            UpstreamFailure::Transient { status, .. } => {
                let status = status.map(|status| format!(" (HTTP {status})")).unwrap_or_default();
                let message = format!("ChatGPT's image service is not answering right now{status}. Try again in a minute.");
                (GptImageErrorCode::GptImageUnavailable, message)
            }
            UpstreamFailure::Unexpected { status } => {
                self.warn(&format!("gpt-image: unexpected HTTP {status} from the image endpoint"));
                (GptImageErrorCode::GptImageUnexpected, "Unexpected response from ChatGPT.".to_owned())
            }
        };
        Ok(GptImageError::new(code, message))
    }
}

#[async_trait(?Send)]
impl GptImageToolPort for GptImageService {
    async fn generate(&self, input: GptImageToolInput, signal: AbortSignal) -> Result<GptImageToolResult> {
        let me = self.me.clone();
        // It runs to its end, awaited or not.
        rt::spawn(async move {
            match me.upgrade() {
                Some(me) => me.generate_now(input, signal).await,
                None => Err(Error::new("The GPT Image service is gone.")),
            }
        })
        .await
    }
}
