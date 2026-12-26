//! Port of apps/daemon/src/secrets/service.ts
//!
//! Secrets management: the named secrets store, `<appdir>/daemon/secrets.json` (always 0600).
//!
//! A secret is global or belongs to one project; a project secret follows its repo (`repo_key`) to every clone, like a saved prompt. Values reach only
//! the run engine (`runs.rs`, through [`SecretsService::resolve_for_run`]) and are never logged or answered: every summary carries names, scopes and
//! allowed commands. Only the owner (the `user` principal) changes a secret or its allowed commands; the one other writer is "Always allow" on an
//! approval card the owner answered ([`SecretsService::remember_command`], reached only through the daemon-internal approved-run port).
//!
//! Durability: a file that does not parse is moved aside to `.corrupt-<stamp>` and the store starts empty; a file of a version this build does not know
//! (a newer build's), one that cannot even be read, or a corrupt one that cannot be moved is never written over, and every mutation answers 503
//! `SECRETS_UNAVAILABLE`. Writes are chained and atomic, and the mode is forced back to 0600 after every write. Records this build cannot read are
//! written back verbatim.
use indexmap::IndexMap;
use orq_api_5::api_pkg::{SecretRunShape, SecretSummary, SecretsChangedPayload, SecretsErrorCode, SecretsListResponse};
use orq_api_agent_chat_13::api_pkg::agent_chat::principal::CallerPrincipal;
use orq_config_3::config_pkg::{SecretsFile, StoredSecret, create_default_secrets_file};
use orq_root_3::git::{GitOriginReader, GitService};
use rt::console::console;
use rt::json::Value;
use rt::{ErrorClass, Promise, Result};
use serde_json::Map;
use std::borrow::Cow;
use std::cell::RefCell;
use std::fmt;
use std::rc::{Rc, Weak};

/// A refusal of the secrets store, the run engine or their routes. The message never quotes a value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecretsError {
    /// The HTTP status.
    pub status: i64,
    pub code: SecretsErrorCode,
    pub message: String,
}
impl SecretsError {
    pub fn new(status: i64, code: SecretsErrorCode, message: impl Into<String>) -> Self {
        Self { status, code, message: message.into() }
    }
}
impl ErrorClass for SecretsError {
    fn name(&self) -> Cow<'static, str> {
        "SecretsError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.as_str().into())
    }
    fn props(&self) -> Map<String, Value> {
        Map::from_iter([("status".into(), self.status.into())])
    }
}

/// `warn` and `error` are used.
pub use rt::console::Logger as SecretsLogger;

/// What [`SecretsService::new`] takes. `None` takes the default.
#[derive(Clone)]
pub struct SecretsServiceOptions {
    /// `secrets_store_path(base_dir)`.
    pub file: String,
    /// A project secret's path must be exactly `<workspacesDir>/<workspace>/<project>`…
    pub workspaces_dir: Rc<dyn Fn() -> String>,
    /// …and must realpath inside this sandbox root.
    pub fs_root: Rc<dyn Fn() -> String>,
    /// Default: a [`GitService`] of this host.
    pub git: Option<Rc<dyn GitOriginReader>>,
    /// Whether the plugin is on: every change is refused (409 `SECRETS_DISABLED`) while it is off.
    pub enabled: Rc<dyn Fn() -> bool>,
    /// `(machine_id)`: a machine's name now, for the summaries (`None` when unknown).
    pub machine_name: Option<Rc<dyn Fn(&str) -> Option<String>>>,
    /// After every change: names only.
    pub publish: Option<Rc<dyn Fn(SecretsChangedPayload)>>,
    /// Default `console`.
    pub logger: Option<Rc<dyn SecretsLogger>>,
    /// Epoch ms (default: the clock).
    pub now: Option<Rc<dyn Fn() -> i64>>,
}

/// The secrets one run receives, resolved for its project: name → value (host-only).
#[derive(Clone, Default)]
pub struct ResolvedRunSecrets {
    pub secrets: Vec<StoredSecret>,
    pub values: IndexMap<String, String>,
}
/// Names only: a value never reaches a log line or a failed assertion.
impl fmt::Debug for ResolvedRunSecrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolvedRunSecrets").field("names", &self.values.keys().collect::<Vec<_>>()).finish_non_exhaustive()
    }
}

/// The store. Shared as `Rc<SecretsService>`.
///
/// `body` arguments are the request body as sent (`Value::Null` when there is none); they are validated here. A change is queued behind the earlier ones
/// when its future is first polled, and then runs to its end even if that future is dropped. To start one without awaiting it: `rt::spawn`.
pub struct SecretsService {
    /// For the queued work that outlives a call.
    this: Weak<Self>,
    options: SecretsServiceOptions,
    logger: Rc<dyn SecretsLogger>,
    git: Rc<dyn GitOriginReader>,
    now: Rc<dyn Fn() -> i64>,
    /// Replaced whole by each saved change: clone the `Rc` out before calling anything.
    data: RefCell<Rc<SecretsFile>>,
    /// Every change runs alone, read to write: two at once never compute from the same old data.
    queue: RefCell<Promise<()>>,
    blocked_reason: RefCell<Option<String>>,
}

impl SecretsService {
    /// An empty store; [`SecretsService::load`] reads the file.
    pub fn new(options: SecretsServiceOptions) -> Rc<Self> {
        let logger = options.logger.clone().unwrap_or_else(console);
        let git = options.git.clone().unwrap_or_else(|| GitService::new());
        let now = options.now.clone().unwrap_or_else(|| Rc::new(rt::time::now_ms));
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            options,
            logger,
            git,
            now,
            data: RefCell::new(Rc::new(create_default_secrets_file())),
            queue: RefCell::new(Promise::resolved(())),
            blocked_reason: RefCell::new(None),
        })
    }

    /// Read the file. Never fails: a file that cannot be used is moved aside, or the store becomes read-only ([`SecretsService::blocked`]).
    pub async fn load(&self) {
        todo!()
    }

    /// Why changes are refused this run, or `None`.
    pub fn blocked(&self) -> Option<String> {
        self.blocked_reason.borrow().clone()
    }

    /// Waits for every write started so far.
    pub async fn flush(&self) {
        todo!()
    }

    // Reads

    /// The project's secrets (its folder's and its repo's) and the global ones; without a project (null or ""), the global ones.
    pub async fn list(&self, project_path: &Value) -> Result<SecretsListResponse> {
        todo!()
    }

    /// The secrets `names` resolve to for a run in `project_path` (`None`: a caller with no project, the global ones only): the project's own first (its
    /// folder's, then its repo's), else the global one. 404 `SECRET_NOT_FOUND` naming every name that resolves to none.
    pub async fn resolve_for_run(&self, names: &[String], project_path: Option<&str>) -> Result<ResolvedRunSecrets> {
        todo!()
    }

    /// Whether every secret has an allowed command that lets `run` go without a card (`secret_allowed_command_allows`).
    pub fn allows(&self, secrets: &[StoredSecret], run: &SecretRunShape) -> bool {
        todo!()
    }

    /// The summary of one secret (by id), or `None`.
    pub fn get(&self, id: &str) -> Option<SecretSummary> {
        todo!()
    }

    // Changes (the owner)

    /// Add a secret (`CreateSecretRequest`).
    pub async fn create(&self, body: &Value, principal: &CallerPrincipal) -> Result<SecretSummary> {
        todo!()
    }

    /// Rename a secret, replace its value, or both (`UpdateSecretRequest`).
    pub async fn update(&self, id: &str, body: &Value, principal: &CallerPrincipal) -> Result<SecretSummary> {
        todo!()
    }

    /// Delete a secret.
    pub async fn remove(&self, id: &str, principal: &CallerPrincipal) -> Result<()> {
        todo!()
    }

    /// Allow a command (`AddSecretAllowedCommandRequest`); one that is already there is left as it is.
    pub async fn add_allowed(&self, id: &str, body: &Value, principal: &CallerPrincipal) -> Result<SecretSummary> {
        todo!()
    }

    /// Change an allowed command (`UpdateSecretAllowedCommandRequest`).
    pub async fn update_allowed(&self, id: &str, entry_id: &str, body: &Value, principal: &CallerPrincipal) -> Result<SecretSummary> {
        todo!()
    }

    /// Remove an allowed command.
    pub async fn remove_allowed(&self, id: &str, entry_id: &str, principal: &CallerPrincipal) -> Result<SecretSummary> {
        todo!()
    }

    // Changes (the run engine)

    /// "Always allow" on an approval card the owner answered: exactly this run (its command, machine, directory and plain variable names, all literal)
    /// becomes an allowed command of each secret, pinned to the run's project folder for a secret that reached it through its repo. One that is already
    /// there is left as it is. Only the daemon-internal approved-run port calls this. Answers whether it is kept for every secret (false: the plugin is
    /// off, the store is read-only or failed to save, or a secret is at its limit).
    pub async fn remember_command(&self, secret_ids: &[String], run: &SecretRunShape) -> bool {
        todo!()
    }

    /// Stamp `last_used_at` on the allowed commands that let `run` go. A failed write is ignored.
    pub async fn mark_used(&self, secret_ids: &[String], run: &SecretRunShape) {
        todo!()
    }

    /// The stored form of a secret's project, as saved prompts store theirs: exactly `<workspacesDir>/<workspace>/<project>`, realpath'd inside the
    /// sandbox root, an existing directory; spelled as `ProjectSummary.path` (the raw join, symlinks not resolved). Anything but a string is refused.
    pub async fn resolve_project_path(&self, value: &Value) -> Result<String> {
        todo!()
    }
}

/// A refusal as the routes answer it; anything unexpected is a fixed 500 (its own message only logged by name).
pub fn to_secrets_error(error: &rt::Error) -> SecretsError {
    match error.downcast_ref::<SecretsError>() {
        Some(own) => own.clone(),
        None => SecretsError::new(500, SecretsErrorCode::SecretsError, "Something went wrong with secrets; nothing changed."),
    }
}
