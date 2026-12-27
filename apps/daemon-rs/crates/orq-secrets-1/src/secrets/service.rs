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
use indexmap::IndexSet;
use orq_api_5::api_pkg::{
    SECRET_MIN_MASKED_LENGTH, SecretAllowedCommand, SecretAllowedCommandSource, SecretRunShape, SecretSummary, SecretsChangedPayload, SecretsErrorCode,
    SecretsListResponse, normalize_secret_command, secret_allowed_command_allows, secret_command_problem, secret_env_names_problem, secret_name_problem,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::principal::CallerPrincipal;
use orq_config_3::config_pkg::fs::assert_inside_fs_root;
use orq_config_3::config_pkg::{
    SECRET_ALLOWED_COMMANDS_MAX, SECRET_ALLOWED_ID_PATTERN, SECRET_ID_PATTERN, SECRET_MAX_VALUE_BYTES, SECRETS_MAX, SecretsFile, StoredSecret,
    StoredSecretAllowedCommand, create_default_secrets_file, parse_secrets_file, secret_scope_key, serialize_secrets_file,
};
use orq_root_1::agent_hooks::{WriteFileAtomicOptions, write_file_atomic};
use orq_root_3::git::{GitOriginReader, GitService};
use orq_root_3::recent_projects::describe_project_path;
use orq_root_3::workflows::git_remote::remote_url::repo_key_of;
use rt::console::console;
use rt::json::{self, Value};
use rt::path::{is_absolute, join};
use rt::promise::Deferred;
use rt::{Error, ErrorClass, Promise, Result, date, fs, str16};
use serde_json::Map;
use std::borrow::Cow;
use std::cell::RefCell;
use std::cmp::Ordering;
use std::fmt;
use std::future::Future;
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
    fn own_keys(&self) -> &'static [&'static str] {
        &["status", "code", "name"]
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

const OWNER_ONLY: &str = "Only you can change secrets and their allowed commands, in the Secrets panel.";

/// `sec_…` or `cmd_…`.
fn new_id(prefix: &str) -> String {
    format!("{prefix}_{}", rt::base64::encode_url(rt::crypto::random_bytes(12)))
}

/// The first `max` characters (TS's default: 120).
fn excerpt(value: &str, max: usize) -> String {
    if str16::len(value) > max { format!("{}…", str16::slice(value, 0, max as i64)) } else { value.to_owned() }
}

fn fields_of(input: &Value) -> Result<&Map<String, Value>> {
    input.as_object().ok_or_else(|| invalid("The request body must be a JSON object."))
}

pub(super) fn refused(status: i64, code: SecretsErrorCode, message: impl Into<String>) -> Error {
    SecretsError::new(status, code, message).into()
}

pub(super) fn invalid(message: impl Into<String>) -> Error {
    refused(400, SecretsErrorCode::InvalidRequest, message)
}

fn check_value(value: Option<&Value>) -> Result<String> {
    let Some(value) = value.and_then(Value::as_str).filter(|value| !value.is_empty()) else {
        return Err(invalid("Enter the secret's value."));
    };
    if value.len() > SECRET_MAX_VALUE_BYTES {
        return Err(invalid(format!("A secret's value is at most {} KiB.", SECRET_MAX_VALUE_BYTES / 1024)));
    }
    Ok(value.to_owned())
}

fn check_name(value: Option<&Value>) -> Result<String> {
    let value = value.and_then(Value::as_str).ok_or_else(|| invalid("name must be a string."))?;
    match secret_name_problem(value) {
        Some(problem) => Err(invalid(format!("{}: {problem}", excerpt(value, 70)))),
        None => Ok(value.to_owned()),
    }
}

fn check_command(value: Option<&Value>) -> Result<String> {
    let value = value.and_then(Value::as_str).ok_or_else(|| invalid("command must be a string."))?;
    match secret_command_problem(value) {
        Some(problem) => Err(invalid(problem)),
        None => Ok(normalize_secret_command(value)),
    }
}

fn check_cwd(value: Option<&Value>) -> Result<Option<String>> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(cwd)) if cwd.is_empty() => Ok(None),
        Some(Value::String(cwd)) if str16::len(cwd) <= 4096 && !cwd.contains('\0') => Ok(Some(cwd.clone())),
        Some(_) => Err(invalid("cwd must be a directory, or null for the default one.")),
    }
}

fn check_env_names(value: Option<&Value>) -> Result<Vec<String>> {
    let names: Option<IndexSet<String>> = match value {
        None | Some(Value::Null) => return Ok(vec![]),
        Some(value) => value.as_array().and_then(|names| names.iter().map(|name| name.as_str().map(str::to_owned)).collect()),
    };
    let names: Vec<String> = names.ok_or_else(|| invalid("envNames must be a list of variable names."))?.into_iter().collect();
    match secret_env_names_problem(&names) {
        Some(problem) => Err(invalid(problem)),
        None => Ok(names),
    }
}

fn same_names(a: &[String], b: &[String]) -> bool {
    a.len() == b.len() && a.iter().all(|name| b.contains(name))
}

fn check_machine_id(value: Option<&Value>) -> Result<Option<String>> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(id)) if !id.is_empty() && str16::len(id) <= 200 => Ok(Some(id.clone())),
        Some(_) => Err(invalid("machineId must be a machine id, or null for the Orquester host.")),
    }
}

/// `secret.repoKey ?? null`.
fn repo_key(secret: &StoredSecret) -> Option<&str> {
    secret.repo_key.as_ref()?.as_deref()
}

/// `entry.cwd ?? null`.
fn cwd_of(entry: &StoredSecretAllowedCommand) -> Option<&str> {
    entry.cwd.as_ref()?.as_deref()
}

/// A project secret of another folder than the run's.
fn via_repo(secret: &StoredSecret, run: &SecretRunShape) -> bool {
    secret.project_path.is_some() && secret.project_path != run.project_path
}

/// Allowed commands counted against the limit, the ones this build cannot read included.
fn command_count(secret: &StoredSecret) -> usize {
    secret.allowed.len() + secret.allowed_rejected.as_ref().map_or(0, Vec::len)
}

fn find<'f>(file: &'f mut SecretsFile, id: &str) -> Result<&'f mut StoredSecret> {
    let secret = if SECRET_ID_PATTERN.test(id) { file.secrets.iter_mut().find(|entry| entry.id == id) } else { None };
    secret.ok_or_else(|| refused(404, SecretsErrorCode::SecretNotFound, "No such secret (it may have been deleted)."))
}

/// The place of an allowed command in `secret.allowed`.
fn find_allowed(secret: &StoredSecret, entry_id: &str) -> Result<usize> {
    let entry = if SECRET_ALLOWED_ID_PATTERN.test(entry_id) { secret.allowed.iter().position(|item| item.id == entry_id) } else { None };
    entry.ok_or_else(|| refused(404, SecretsErrorCode::SecretNotFound, "No such allowed command (it may have been removed)."))
}

fn require_room_for_command(secret: &StoredSecret) -> Result<()> {
    if command_count(secret) >= SECRET_ALLOWED_COMMANDS_MAX {
        let message = format!("A secret allows at most {SECRET_ALLOWED_COMMANDS_MAX} commands; remove one first.");
        return Err(refused(409, SecretsErrorCode::SecretsFull, message));
    }
    Ok(())
}

fn require_owner(principal: &CallerPrincipal) -> Result<()> {
    if matches!(principal, CallerPrincipal::User) { Ok(()) } else { Err(refused(403, SecretsErrorCode::OwnerOnly, OWNER_ONLY)) }
}

/// The event of a changed secret.
fn changed(id: &str) -> SecretsChangedPayload {
    SecretsChangedPayload { id: id.to_owned(), deleted: None }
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
        *self.data.borrow_mut() = Rc::new(create_default_secrets_file());
        *self.blocked_reason.borrow_mut() = None;
        let file = &self.options.file;
        let text = match fs::read_file_to_string(file).await {
            Ok(text) => text,
            Err(error) if error.code() == Some("ENOENT") => return,
            Err(error) => return self.block(format!("secrets.json could not be read ({})", error.code().unwrap_or("unknown error"))),
        };
        let raw = json::parse(&text);
        // A newer build's file (another version): never moved aside or written over, read-only until it is back.
        if let Some(version) = raw.as_ref().ok().and_then(Value::as_object).and_then(|raw| raw.get("version"))
            && json::num(version).is_some_and(|version| version != 1.0)
        {
            return self.block(format!("secrets.json is version {}, which this build cannot read", json::string(version)));
        }
        match raw.and_then(|raw| parse_secrets_file(&raw)) {
            Ok(data) => *self.data.borrow_mut() = Rc::new(data),
            Err(error) => {
                // A JSON parse error names a position only: it never quotes a value.
                let detail = if error.name() == "SyntaxError" { "not JSON" } else { error.message() };
                let aside = format!("{file}.corrupt-{}", rt::re!(r"[:.]", "g").replace(&date::iso((self.now)()), "-"));
                if let Err(move_error) = fs::rename(file, &aside).await {
                    let code = move_error.code().unwrap_or("unknown error");
                    return self.block(format!("secrets.json is unreadable ({detail}) and could not be moved aside ({code})"));
                }
                *self.data.borrow_mut() = Rc::new(create_default_secrets_file());
                self.logger.warn(&format!("secrets.json is unreadable ({detail}); moved it to {aside} and started with no secrets."));
                return;
            }
        }
        let unread = self.data().rejected.len();
        if unread > 0 {
            self.logger.warn(&format!("secrets.json: {unread} secret(s) this build cannot read are not listed; they stay in the file untouched."));
        }
    }

    /// Why changes are refused this run, or `None`.
    pub fn blocked(&self) -> Option<String> {
        self.blocked_reason.borrow().clone()
    }

    /// Waits for every write started so far.
    pub async fn flush(&self) {
        let queue = self.queue.borrow().clone();
        queue.await;
    }

    /// Runs `run` once every change queued before it has ended, whatever became of them.
    async fn serial<T: Clone + 'static, F: Future<Output = T> + 'static>(&self, run: impl FnOnce(Rc<Self>) -> F + 'static) -> T {
        let this = self.this.upgrade().expect("a borrowed service is alive");
        let ended = Deferred::new();
        let earlier = self.queue.replace(ended.promise());
        rt::spawn(async move {
            earlier.await;
            let outcome = run(this).await;
            ended.resolve(());
            outcome
        })
        .await
    }

    /// The live data now.
    fn data(&self) -> Rc<SecretsFile> {
        self.data.borrow().clone()
    }

    // Reads

    /// The project's secrets (its folder's and its repo's) and the global ones; without a project (null or ""), the global ones.
    pub async fn list(&self, project_path: &Value) -> Result<SecretsListResponse> {
        let project = match project_path {
            Value::Null => None,
            Value::String(path) if path.is_empty() => None,
            path => Some(self.resolve_project_path(path).await?),
        };
        let project_repo_key = self.repository_key(project.as_deref()).await;
        let data = self.data();
        let listed = |secret: &&StoredSecret| {
            secret.project_path.is_none() || project.as_deref().is_some_and(|project| applies(secret, project, project_repo_key.as_deref()))
        };
        let mut secrets: Vec<SecretSummary> = data.secrets.iter().filter(listed).map(|secret| self.summary(secret)).collect();
        rt::sort::sort_by(&mut secrets, |a, b| match (a.project_path.is_none(), b.project_path.is_none()) {
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less,
            _ => str16::compare(&a.name, &b.name),
        });
        Ok(SecretsListResponse { secrets, project_repo_key })
    }

    /// The secrets `names` resolve to for a run in `project_path` (`None`: a caller with no project, the global ones only): the project's own first (its
    /// folder's, then its repo's), else the global one. 404 `SECRET_NOT_FOUND` naming every name that resolves to none.
    pub async fn resolve_for_run(&self, names: &[String], project_path: Option<&str>) -> Result<ResolvedRunSecrets> {
        let project = match project_path {
            Some(path) => self.resolve_project_path(&path.into()).await.ok(),
            None => None,
        };
        let project_repo_key = self.repository_key(project.as_deref()).await;
        let data = self.data();
        let mut resolved = ResolvedRunSecrets::default();
        let mut missing = vec![];
        for name in names {
            let first = |wanted: &dyn Fn(&StoredSecret) -> bool| data.secrets.iter().find(|secret| secret.name == *name && wanted(secret));
            let of_folder = || project.as_ref().and_then(|project| first(&|secret| secret.project_path.as_ref() == Some(project)));
            let of_repo = || {
                let key = project_repo_key.as_deref().filter(|_| project.is_some())?;
                first(&|secret| secret.project_path.is_some() && repo_key(secret) == Some(key))
            };
            match of_folder().or_else(of_repo).or_else(|| first(&|secret| secret.project_path.is_none())) {
                None => missing.push(excerpt(name, 70)),
                Some(found) if !resolved.secrets.iter().any(|secret| secret.id == found.id) => {
                    resolved.secrets.push(found.clone());
                    resolved.values.insert(name.clone(), found.value.clone());
                }
                Some(_) => {}
            }
        }
        if !missing.is_empty() {
            let message = format!(
                "No secret named {} for this project or global. list_secrets shows the names; the owner adds secrets in the Secrets panel.",
                missing.join(", ")
            );
            return Err(refused(404, SecretsErrorCode::SecretNotFound, message));
        }
        Ok(resolved)
    }

    /// Whether every secret has an allowed command that lets `run` go without a card (`secret_allowed_command_allows`).
    pub fn allows(&self, secrets: &[StoredSecret], run: &SecretRunShape) -> bool {
        !secrets.is_empty() && secrets.iter().all(|secret| self.allowed_by_entry(secret, run))
    }

    /// The summary of one secret (by id), or `None`.
    pub fn get(&self, id: &str) -> Option<SecretSummary> {
        self.data().secrets.iter().find(|entry| entry.id == id).map(|secret| self.summary(secret))
    }

    // Changes (the owner)

    /// Add a secret (`CreateSecretRequest`).
    pub async fn create(&self, body: &Value, principal: &CallerPrincipal) -> Result<SecretSummary> {
        let (body, principal) = (body.clone(), principal.clone());
        self.serial(async move |this| {
            require_owner(&principal)?;
            this.require_writable()?;
            let fields = fields_of(&body)?;
            let name = check_name(fields.get("name"))?;
            let value = check_value(fields.get("value"))?;
            let project_path = match fields.get("projectPath") {
                None | Some(Value::Null) => None,
                Some(path) => Some(this.resolve_project_path(path).await?),
            };
            let repo_key = this.repository_key(project_path.as_deref()).await;
            let data = this.data();
            if data.secrets.len() + data.rejected.len() >= SECRETS_MAX {
                return Err(refused(409, SecretsErrorCode::SecretsFull, format!("There are {SECRETS_MAX} secrets already; delete one first.")));
            }
            this.require_free_name(&name, project_path.as_deref(), repo_key.as_deref(), None)?;
            let at = date::iso((this.now)());
            let secret = StoredSecret {
                id: new_id("sec"),
                name,
                project_path,
                repo_key: Some(repo_key),
                value,
                created_at: at.clone(),
                updated_at: at,
                ..Default::default()
            };
            let mut next = (*data).clone();
            next.secrets.push(secret.clone());
            this.commit(next, vec![changed(&secret.id)]).await?;
            Ok(this.summary(&secret))
        })
        .await
    }

    /// Rename a secret, replace its value, or both (`UpdateSecretRequest`).
    pub async fn update(&self, id: &str, body: &Value, principal: &CallerPrincipal) -> Result<SecretSummary> {
        let (id, body, principal) = (id.to_owned(), body.clone(), principal.clone());
        self.serial(async move |this| {
            require_owner(&principal)?;
            this.require_writable()?;
            let fields = fields_of(&body)?;
            let (name, value) = (fields.get("name"), fields.get("value"));
            if name.is_none() && value.is_none() {
                return Err(invalid("Send a new name, a new value, or both."));
            }
            let mut next = (*this.data()).clone();
            let secret = find(&mut next, &id)?;
            if name.is_some() {
                let name = check_name(name)?;
                if name != secret.name {
                    this.require_free_name(&name, secret.project_path.as_deref(), repo_key(secret), Some(&secret.id))?;
                }
                secret.name = name;
            }
            if value.is_some() {
                secret.value = check_value(value)?;
            }
            secret.updated_at = date::iso((this.now)());
            let secret = secret.clone();
            this.commit(next, vec![changed(&id)]).await?;
            Ok(this.summary(&secret))
        })
        .await
    }

    /// Delete a secret.
    pub async fn remove(&self, id: &str, principal: &CallerPrincipal) -> Result<()> {
        let (id, principal) = (id.to_owned(), principal.clone());
        self.serial(async move |this| {
            require_owner(&principal)?;
            this.require_writable()?;
            let mut next = (*this.data()).clone();
            find(&mut next, &id)?;
            next.secrets.retain(|entry| entry.id != id);
            this.commit(next, vec![SecretsChangedPayload { id, deleted: Some(true) }]).await
        })
        .await
    }

    /// Allow a command (`AddSecretAllowedCommandRequest`); one that is already there is left as it is.
    pub async fn add_allowed(&self, id: &str, body: &Value, principal: &CallerPrincipal) -> Result<SecretSummary> {
        let (id, body, principal) = (id.to_owned(), body.clone(), principal.clone());
        self.serial(async move |this| {
            require_owner(&principal)?;
            this.require_writable()?;
            let fields = fields_of(&body)?;
            let command = check_command(fields.get("command"))?;
            let machine_id = check_machine_id(fields.get("machineId"))?;
            let cwd = check_cwd(fields.get("cwd"))?;
            let env_names = check_env_names(fields.get("envNames"))?;
            let mut next = (*this.data()).clone();
            let secret = find(&mut next, &id)?;
            let same = secret.allowed.iter().any(|entry| {
                entry.exact != Some(true)
                    && entry.project_path.is_none()
                    && entry.machine_id == machine_id
                    && entry.command == command
                    && cwd_of(entry) == cwd.as_deref()
                    && same_names(entry.env_names.as_deref().unwrap_or_default(), &env_names)
            });
            if same {
                return Ok(this.summary(secret));
            }
            require_room_for_command(secret)?;
            secret.allowed.push(StoredSecretAllowedCommand {
                id: new_id("cmd"),
                command,
                machine_id,
                cwd: Some(cwd),
                env_names: Some(env_names),
                created_at: date::iso((this.now)()),
                source: Some("user".into()),
                ..Default::default()
            });
            let secret = secret.clone();
            this.commit(next, vec![changed(&id)]).await?;
            Ok(this.summary(&secret))
        })
        .await
    }

    /// Change an allowed command (`UpdateSecretAllowedCommandRequest`).
    pub async fn update_allowed(&self, id: &str, entry_id: &str, body: &Value, principal: &CallerPrincipal) -> Result<SecretSummary> {
        let (id, entry_id, body, principal) = (id.to_owned(), entry_id.to_owned(), body.clone(), principal.clone());
        self.serial(async move |this| {
            require_owner(&principal)?;
            this.require_writable()?;
            let fields = fields_of(&body)?;
            let (command, machine_id, cwd, env_names) = (fields.get("command"), fields.get("machineId"), fields.get("cwd"), fields.get("envNames"));
            if command.is_none() && machine_id.is_none() && cwd.is_none() && env_names.is_none() {
                return Err(invalid("Send a new command, machine, directory or variables."));
            }
            let mut next = (*this.data()).clone();
            let secret = find(&mut next, &id)?;
            let at = find_allowed(secret, &entry_id)?;
            let entry = &mut secret.allowed[at];
            let before = (entry.command.clone(), cwd_of(entry).map(str::to_owned));
            if command.is_some() {
                entry.command = check_command(command)?;
            }
            if machine_id.is_some() {
                entry.machine_id = check_machine_id(machine_id)?;
            }
            if cwd.is_some() {
                entry.cwd = Some(check_cwd(cwd)?);
            }
            if env_names.is_some() {
                entry.env_names = Some(check_env_names(env_names)?);
            }
            entry.source = Some("user".into());
            // A remembered entry stays literal until the owner rewrites its command or directory: only then is a `*` in them the owner's own pattern.
            if entry.command != before.0 || cwd_of(entry) != before.1.as_deref() {
                entry.exact = None;
            }
            let secret = secret.clone();
            this.commit(next, vec![changed(&id)]).await?;
            Ok(this.summary(&secret))
        })
        .await
    }

    /// Remove an allowed command.
    pub async fn remove_allowed(&self, id: &str, entry_id: &str, principal: &CallerPrincipal) -> Result<SecretSummary> {
        let (id, entry_id, principal) = (id.to_owned(), entry_id.to_owned(), principal.clone());
        self.serial(async move |this| {
            require_owner(&principal)?;
            this.require_writable()?;
            let mut next = (*this.data()).clone();
            let secret = find(&mut next, &id)?;
            let at = find_allowed(secret, &entry_id)?;
            secret.allowed.remove(at);
            let secret = secret.clone();
            this.commit(next, vec![changed(&id)]).await?;
            Ok(this.summary(&secret))
        })
        .await
    }

    // Changes (the run engine)

    /// "Always allow" on an approval card the owner answered: exactly this run (its command, machine, directory and plain variable names, all literal)
    /// becomes an allowed command of each secret, pinned to the run's project folder for a secret that reached it through its repo. One that is already
    /// there is left as it is. Only the daemon-internal approved-run port calls this. Answers whether it is kept for every secret (false: the plugin is
    /// off, the store is read-only or failed to save, or a secret is at its limit).
    pub async fn remember_command(&self, secret_ids: &[String], run: &SecretRunShape) -> bool {
        let (secret_ids, run) = (secret_ids.to_vec(), run.clone());
        self.serial(async move |this| {
            if this.blocked().is_some() || !(this.options.enabled)() {
                return false;
            }
            let command = normalize_secret_command(&run.command);
            let env_names: Vec<String> = run.env_names.iter().cloned().collect::<IndexSet<_>>().into_iter().collect();
            let mut next = (*this.data()).clone();
            let mut events = vec![];
            let mut all = true;
            for id in &secret_ids {
                let Some(secret) = next.secrets.iter_mut().find(|entry| entry.id == *id) else {
                    all = false;
                    continue;
                };
                let pin = run.project_path.clone().filter(|_| via_repo(secret, &run));
                // Already allowed by an entry (the owner's pattern, or a remembered run with more variables): nothing to add.
                if this.allowed_by_entry(secret, &run) {
                    continue;
                }
                if command_count(secret) >= SECRET_ALLOWED_COMMANDS_MAX {
                    this.logger.warn(&format!(
                        "secrets: {} has {SECRET_ALLOWED_COMMANDS_MAX} allowed commands already; \"Always allow\" was not kept for it.",
                        secret.name
                    ));
                    all = false;
                    continue;
                }
                secret.allowed.push(StoredSecretAllowedCommand {
                    id: new_id("cmd"),
                    command: command.clone(),
                    machine_id: run.machine_id.clone(),
                    cwd: Some(run.cwd.clone()),
                    env_names: Some(env_names.clone()),
                    exact: Some(true),
                    project_path: pin,
                    created_at: date::iso((this.now)()),
                    source: Some("card".into()),
                    ..Default::default()
                });
                events.push(changed(id));
            }
            if events.is_empty() {
                return all;
            }
            this.commit(next, events).await.is_ok() && all
        })
        .await
    }

    /// Stamp `last_used_at` on the allowed commands that let `run` go. A failed write is ignored.
    pub async fn mark_used(&self, secret_ids: &[String], run: &SecretRunShape) {
        let (secret_ids, run) = (secret_ids.to_vec(), run.clone());
        self.serial(async move |this| {
            if this.blocked().is_some() {
                return;
            }
            let mut next = (*this.data()).clone();
            let at = date::iso((this.now)());
            let mut events = vec![];
            for id in &secret_ids {
                let Some(secret) = next.secrets.iter_mut().find(|entry| entry.id == *id) else { continue };
                let via_repo = via_repo(secret, &run);
                let mut used = false;
                for entry in &mut secret.allowed {
                    if secret_allowed_command_allows(&this.allowed_summary(entry), &run, via_repo) {
                        entry.last_used_at = Some(at.clone());
                        used = true;
                    }
                }
                if used {
                    events.push(changed(id));
                }
            }
            if !events.is_empty() {
                _ = this.commit(next, events).await;
            }
        })
        .await
    }

    /// The stored form of a secret's project, as saved prompts store theirs: exactly `<workspacesDir>/<workspace>/<project>`, realpath'd inside the
    /// sandbox root, an existing directory; spelled as `ProjectSummary.path` (the raw join, symlinks not resolved). Anything but a string is refused.
    pub async fn resolve_project_path(&self, value: &Value) -> Result<String> {
        let Some(value) = value.as_str().filter(|value| is_absolute(value)) else {
            return Err(invalid("projectPath must be an absolute project directory, or null for a global secret."));
        };
        let workspaces_dir = (self.options.workspaces_dir)();
        let Some(described) = describe_project_path(&workspaces_dir, value) else {
            return Err(invalid(format!("projectPath must be a project directory, <workspaces>/<workspace>/<project>: {}", excerpt(value, 120))));
        };
        let path = join(&[&workspaces_dir, &described.workspace, &described.name]);
        if assert_inside_fs_root(&(self.options.fs_root)(), &path).await.is_err() {
            return Err(invalid(format!("projectPath is outside the sandbox: {}", excerpt(value, 120))));
        }
        // Missing or unreadable: not a project.
        if !fs::stat(&path).await.is_ok_and(|stats| stats.is_directory()) {
            return Err(invalid(format!("projectPath is not an existing directory: {}", excerpt(value, 120))));
        }
        Ok(path)
    }

    // Internals

    fn summary(&self, secret: &StoredSecret) -> SecretSummary {
        SecretSummary {
            id: secret.id.clone(),
            name: secret.name.clone(),
            project_path: secret.project_path.clone(),
            repo_key: repo_key(secret).map(str::to_owned),
            created_at: secret.created_at.clone(),
            updated_at: secret.updated_at.clone(),
            short: (str16::len(&secret.value) < SECRET_MIN_MASKED_LENGTH).then_some(true),
            allowed: secret.allowed.iter().map(|entry| self.allowed_summary(entry)).collect(),
        }
    }

    fn allowed_summary(&self, entry: &StoredSecretAllowedCommand) -> SecretAllowedCommand {
        let machine_name = entry.machine_id.as_ref().and_then(|id| self.options.machine_name.as_ref()?(id));
        SecretAllowedCommand {
            id: entry.id.clone(),
            command: entry.command.clone(),
            machine_id: entry.machine_id.clone(),
            machine_name,
            cwd: cwd_of(entry).map(str::to_owned),
            env_names: entry.env_names.clone().unwrap_or_default(),
            exact: entry.exact.filter(|exact| *exact),
            project_path: entry.project_path.clone(),
            created_at: entry.created_at.clone(),
            source: if entry.source.as_deref() == Some("card") { SecretAllowedCommandSource::Card } else { SecretAllowedCommandSource::User },
            last_used_at: entry.last_used_at.clone(),
        }
    }

    /// Whether one of `secret`'s allowed commands lets `run` go without a card.
    fn allowed_by_entry(&self, secret: &StoredSecret, run: &SecretRunShape) -> bool {
        let via_repo = via_repo(secret, run);
        secret.allowed.iter().any(|entry| secret_allowed_command_allows(&self.allowed_summary(entry), run, via_repo))
    }

    fn require_free_name(&self, name: &str, project_path: Option<&str>, project_repo_key: Option<&str>, except: Option<&str>) -> Result<()> {
        let taken = self.data().secrets.iter().any(|secret| {
            if Some(secret.id.as_str()) == except || secret.name != name {
                return false;
            }
            match (project_path, secret.project_path.as_deref()) {
                (None, of) => of.is_none(),
                (Some(_), None) => false,
                (Some(project), Some(of)) => {
                    of == project
                        || (project_repo_key.is_some() && repo_key(secret) == project_repo_key)
                        || secret_scope_key(Some(of), repo_key(secret)) == secret_scope_key(Some(project), project_repo_key)
                }
            }
        });
        if taken {
            let scope = if project_path.is_none() { "global" } else { "project" };
            let message = format!("There is already a {scope} secret named {name}. Replace its value instead.");
            return Err(refused(409, SecretsErrorCode::SecretExists, message));
        }
        Ok(())
    }

    fn require_writable(&self) -> Result<()> {
        if !(self.options.enabled)() {
            return Err(refused(409, SecretsErrorCode::SecretsDisabled, "Secrets management is off. Turn it on in Settings → Plugins."));
        }
        if let Some(reason) = self.blocked() {
            let message = format!("Secrets are read-only: {reason}. Nothing is saved until the file is fixed and Orquester restarts.");
            return Err(refused(503, SecretsErrorCode::SecretsUnavailable, message));
        }
        Ok(())
    }

    fn block(&self, reason: String) {
        let line = format!("{reason}. Secrets are read-only until it is fixed and Orquester restarts.");
        *self.blocked_reason.borrow_mut() = Some(reason);
        self.logger.error(&line);
    }

    /// Persist `next` (inside [`Self::serial`]), then make it the live data and tell clients. A failed write changes nothing.
    async fn commit(&self, next: SecretsFile, changes: Vec<SecretsChangedPayload>) -> Result<()> {
        if let Some(reason) = self.blocked() {
            return Err(refused(503, SecretsErrorCode::SecretsUnavailable, format!("Secrets are read-only: {reason}.")));
        }
        let file = &self.options.file;
        let text = format!("{}\n", json::stringify_pretty(&serialize_secrets_file(&next), 2));
        let written = async {
            write_file_atomic(file, &text, 0o600, false, WriteFileAtomicOptions::default()).await?;
            fs::chmod(file, 0o600).await
        };
        if let Err(error) = written.await {
            self.logger.error(&format!("Failed to save secrets ({})", error.code().unwrap_or("unknown error")));
            return Err(refused(500, SecretsErrorCode::SecretsError, "The secrets could not be saved; nothing changed."));
        }
        *self.data.borrow_mut() = Rc::new(next);
        if let Some(publish) = &self.options.publish {
            changes.into_iter().for_each(|change| publish(change));
        }
        Ok(())
    }

    /// The project's repo identity: only a project that IS its repository's top level has one (as saved prompts).
    async fn repository_key(&self, project: Option<&str>) -> Option<String> {
        let project = project?;
        let top = self.git.top_level(project).await.ok()??;
        let real = |path: String| async move { fs::realpath(&path).await };
        let reals = rt::promise::all([real(top), real(project.to_owned())]).await.ok()?;
        if reals.first() != reals.last() {
            return None;
        }
        repo_key_of(&self.git.remote_url(project).await.ok()??)
    }
}

/// Whether a project secret applies to `project` (its folder, or a clone of its repo).
fn applies(secret: &StoredSecret, project: &str, project_repo_key: Option<&str>) -> bool {
    secret.project_path.as_deref() == Some(project) || repo_key(secret).is_some_and(|key| !key.is_empty() && Some(key) == project_repo_key)
}

/// A refusal as the routes answer it; anything unexpected is a fixed 500 (its own message only logged by name).
pub fn to_secrets_error(error: &rt::Error) -> SecretsError {
    match error.downcast_ref::<SecretsError>() {
        Some(own) => own.clone(),
        None => SecretsError::new(500, SecretsErrorCode::SecretsError, "Something went wrong with secrets; nothing changed."),
    }
}

#[cfg(test)]
#[path = "service_test.rs"]
mod service_test;
