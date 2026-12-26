//! Port of apps/daemon/src/workflows/secrets.ts
//!
//! The secrets store, `<appdir>/daemon/workflow-secrets.json` (spec §5.7): `{version:1, global:{NAME:{value, updatedAt}},
//! workflows:{<id>:{NAME:{…}}}}`, always 0600. Names (`[A-Z][A-Z0-9_]{0,63}`), scope and `updatedAt` are all that ever leave this module over
//! the wire; values reach only the engine (`resolve`, a workflow's own secret shadowing a global one) and are never logged: no message here
//! quotes one.
//!
//! Durability follows the saved-prompts model: a file that does not parse (or names a version this build does not know) is moved aside to
//! `.corrupt-<stamp>` and the store starts empty; a file that cannot even be read, or a corrupt one that cannot be moved, is never written
//! over, and every mutation answers 503 `WORKFLOWS_UNAVAILABLE`. Writes are chained and atomic, each serializing the map when it runs, and the
//! mode is forced back to 0600 after every write.
use super::errors::{WorkflowError, excerpt_max};
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{WorkflowErrorCode, WorkflowSecretName, WorkflowSecretScope, WorkflowSecretsChangedPayload};
use orq_config_3::config_pkg::{
    WORKFLOW_SECRET_MAX_VALUE_BYTES, WORKFLOW_SECRET_NAME_PATTERN, WorkflowSecretEntry, WorkflowSecretsFile,
    create_default_workflow_secrets_file, parse_workflow_secrets_file, serialize_workflow_secrets_file,
};
use orq_root_1::agent_hooks::write_file_atomic;
use orq_root_3::workflows::sandbox::redact::MIN_REDACTED_SECRET_LENGTH;
use orq_workflows_1::workflows::contracts::{SecretResolver, SecretStore};
use rt::console::{Logger, console};
use rt::events::Emitter;
use rt::{Error, Promise, Result, date, fs, json, sort, str16};
use std::cell::RefCell;
use std::cmp::Ordering;
use std::rc::Rc;

/// What [`WorkflowSecretsService::new`] takes.
#[derive(Clone)]
pub struct WorkflowSecretsServiceOptions {
    /// `workflow_secrets_path(base_dir)`.
    pub file: String,
    /// `console` when `None`; only `warn` and `error` are used.
    pub logger: Option<Rc<dyn Logger>>,
}

/// The events of [`WorkflowSecretsService::lifecycle`].
#[derive(Clone, Default)]
pub struct WorkflowSecretsLifecycle {
    /// "changed", after each write; names are never included.
    pub changed: Emitter<WorkflowSecretsChangedPayload>,
}

/// What the spawned writes share with the store.
struct Inner {
    file: String,
    logger: Rc<dyn Logger>,
    data: RefCell<WorkflowSecretsFile>,
    /// The tail of the write chain.
    writes: RefCell<Promise<()>>,
    blocked_reason: RefCell<Option<String>>,
}

/// The workflow secrets. Shared as `Rc<WorkflowSecretsService>`, which coerces to `Rc<dyn SecretStore>` and `Rc<dyn SecretResolver>`.
pub struct WorkflowSecretsService {
    pub lifecycle: WorkflowSecretsLifecycle,
    inner: Rc<Inner>,
}

impl Inner {
    fn block(&self, reason: String) {
        self.logger.error(&format!("{reason}. Workflow secrets are read-only until it is fixed and the daemon restarts."));
        *self.blocked_reason.borrow_mut() = Some(reason);
    }

    async fn write(&self) {
        if self.blocked_reason.borrow().is_some() {
            return;
        }
        let content = format!("{}\n", json::stringify_pretty(&serialize_workflow_secrets_file(&self.data.borrow()), 2));
        let mut written = write_file_atomic(&self.file, &content, 0o600, false, Default::default()).await;
        if written.is_ok() {
            written = fs::chmod(&self.file, 0o600).await;
        }
        if let Err(error) = written {
            self.logger.error(&format!("Failed to persist workflow secrets ({})", code_of(&error)));
        }
    }
}

fn code_of(error: &Error) -> &str {
    error.code().unwrap_or("unknown error")
}

fn invalid(message: impl Into<String>) -> Error {
    WorkflowError::new(400, WorkflowErrorCode::SecretInvalid, message).into()
}

impl WorkflowSecretsService {
    /// An empty store; [`WorkflowSecretsService::load`] reads the file.
    pub fn new(options: WorkflowSecretsServiceOptions) -> Rc<Self> {
        let inner = Inner {
            file: options.file,
            logger: options.logger.unwrap_or_else(console),
            data: RefCell::new(create_default_workflow_secrets_file()),
            writes: RefCell::new(Promise::resolved(())),
            blocked_reason: RefCell::default(),
        };
        Rc::new(Self { lifecycle: WorkflowSecretsLifecycle::default(), inner: Rc::new(inner) })
    }

    /// Reads the file. Never fails: see the module's notes.
    pub async fn load(&self) {
        let inner = &self.inner;
        *inner.data.borrow_mut() = create_default_workflow_secrets_file();
        *inner.blocked_reason.borrow_mut() = None;
        let text = match fs::read_file_to_string(&inner.file).await {
            Ok(text) => text,
            Err(error) if error.code() == Some("ENOENT") => return,
            Err(error) => return inner.block(format!("workflow-secrets.json could not be read ({})", code_of(&error))),
        };
        let error = match json::parse(&text).and_then(|raw| parse_workflow_secrets_file(&raw)) {
            Ok(file) => {
                *inner.data.borrow_mut() = file;
                return;
            }
            Err(error) => error,
        };
        // A JSON error's message is never logged: it may quote the text.
        let detail = if error.name() == "SyntaxError" { "not JSON" } else { error.message() };
        let aside = format!("{}.corrupt-{}", inner.file, date::now_iso().replace([':', '.'], "-"));
        if let Err(error) = fs::rename(&inner.file, &aside).await {
            let code = code_of(&error);
            return inner.block(format!("workflow-secrets.json is unreadable ({detail}) and could not be moved aside ({code})"));
        }
        inner.logger.warn(&format!("workflow-secrets.json is unreadable ({detail}); moved it to {aside} and started with no secrets."));
    }

    /// Why mutations are refused this run (the file on disk cannot be replaced safely), or `None`.
    pub fn blocked(&self) -> Option<String> {
        self.inner.blocked_reason.borrow().clone()
    }

    /// The global secrets' names, plus the workflow's own; by name, the global one first.
    pub fn list(&self, workflow_id: Option<&str>) -> Vec<WorkflowSecretName> {
        let data = self.inner.data.borrow();
        let named = |scope, id: Option<&str>, (name, entry): (&String, &WorkflowSecretEntry)| WorkflowSecretName {
            name: name.clone(),
            scope,
            workflow_id: id.map(str::to_owned),
            updated_at: entry.updated_at.clone(),
            short: str16::len(&entry.value) < MIN_REDACTED_SECRET_LENGTH,
        };
        let mut names: Vec<_> = data.global.iter().map(|entry| named(WorkflowSecretScope::Global, None, entry)).collect();
        let own = workflow_id.and_then(|id| data.workflows.get(id));
        names.extend(own.into_iter().flatten().map(|entry| named(WorkflowSecretScope::Workflow, workflow_id, entry)));
        sort::sort_by(&mut names, |a, b| {
            str16::compare(&a.name, &b.name).then(if a.scope == WorkflowSecretScope::Global { Ordering::Less } else { Ordering::Greater })
        });
        names
    }

    /// The names a workflow can read (global + its own), for validation.
    pub fn names(&self, workflow_id: Option<&str>) -> Vec<String> {
        let names: IndexSet<String> = self.list(workflow_id).into_iter().map(|secret| secret.name).collect();
        names.into_iter().collect()
    }

    /// name → value, a workflow's own secrets shadowing global ones. Engine-internal only.
    pub fn resolve(&self, workflow_id: &str) -> IndexMap<String, String> {
        let data = self.inner.data.borrow();
        let own = data.workflows.get(workflow_id).into_iter().flatten();
        data.global.iter().chain(own).map(|(name, entry)| (name.clone(), entry.value.clone())).collect()
    }

    /// Stores a value (a global one without a workflow). Fails with a `WorkflowError`: 400 `SECRET_INVALID`, 503 `WORKFLOWS_UNAVAILABLE`.
    pub async fn set(&self, name: &str, value: &str, workflow_id: Option<&str>) -> Result<()> {
        self.require_writable()?;
        if !WORKFLOW_SECRET_NAME_PATTERN.test(name) {
            return Err(invalid(format!(
                "\"{}\" is not a valid secret name: an uppercase letter, then uppercase letters, digits or _ (at most 64).",
                excerpt_max(name, 70)
            )));
        }
        if value.len() > WORKFLOW_SECRET_MAX_VALUE_BYTES {
            return Err(invalid(format!("A secret value is at most {} KiB.", WORKFLOW_SECRET_MAX_VALUE_BYTES / 1024)));
        }
        if workflow_id == Some("") {
            return Err(invalid("workflowId must be a non-empty string."));
        }
        let entry = WorkflowSecretEntry { value: value.to_owned(), updated_at: date::now_iso(), ..Default::default() };
        {
            let mut data = self.inner.data.borrow_mut();
            let scope = match workflow_id {
                Some(id) => data.workflows.entry(id.to_owned()).or_default(),
                None => &mut data.global,
            };
            scope.insert(name.to_owned(), entry);
        }
        self.persist().await;
        self.emit_changed(workflow_id);
        Ok(())
    }

    /// False when there was none, or no secret can have that name. Fails with 503 `WORKFLOWS_UNAVAILABLE`.
    pub async fn delete(&self, name: &str, workflow_id: Option<&str>) -> Result<bool> {
        self.require_writable()?;
        if !WORKFLOW_SECRET_NAME_PATTERN.test(name) {
            return Ok(false);
        }
        {
            let mut data = self.inner.data.borrow_mut();
            let scope = match workflow_id {
                Some(id) => data.workflows.get_mut(id),
                None => Some(&mut data.global),
            };
            let Some(scope) = scope else { return Ok(false) };
            if scope.shift_remove(name).is_none() {
                return Ok(false);
            }
            if let Some(id) = workflow_id.filter(|_| scope.is_empty()) {
                data.workflows.shift_remove(id);
            }
        }
        self.persist().await;
        self.emit_changed(workflow_id);
        Ok(true)
    }

    /// Cascade of a workflow delete. A read-only store holds nothing to delete and must not fail the delete it follows.
    pub async fn delete_for_workflow(&self, workflow_id: &str) -> Result<()> {
        if self.inner.blocked_reason.borrow().is_some() || self.inner.data.borrow_mut().workflows.shift_remove(workflow_id).is_none() {
            return Ok(());
        }
        self.persist().await;
        self.emit_changed(Some(workflow_id));
        Ok(())
    }

    /// Waits for every write started so far. Never fails.
    pub async fn flush(&self) {
        let writes = self.inner.writes.borrow().clone();
        writes.await
    }

    fn emit_changed(&self, workflow_id: Option<&str>) {
        self.lifecycle.changed.emit(&WorkflowSecretsChangedPayload { workflow_id: workflow_id.map(str::to_owned) });
    }

    fn require_writable(&self) -> Result<()> {
        let Some(reason) = self.blocked() else { return Ok(()) };
        let message = format!("Workflow secrets are read-only: {reason}. Nothing is saved until the file is fixed and the daemon restarts.");
        Err(WorkflowError::new(503, WorkflowErrorCode::WorkflowsUnavailable, message).into())
    }

    /// Chained after the writes before it; it writes the map as it is when it runs.
    fn persist(&self) -> Promise<()> {
        let (inner, writes) = (self.inner.clone(), self.inner.writes.borrow().clone());
        let write = rt::spawn(async move {
            writes.await;
            inner.write().await;
        });
        *self.inner.writes.borrow_mut() = write.clone();
        write
    }
}

impl SecretResolver for WorkflowSecretsService {
    fn resolve(&self, workflow_id: &str) -> IndexMap<String, String> {
        WorkflowSecretsService::resolve(self, workflow_id)
    }
}
#[async_trait(?Send)]
impl SecretStore for WorkflowSecretsService {
    fn list(&self, workflow_id: Option<&str>) -> Vec<WorkflowSecretName> {
        WorkflowSecretsService::list(self, workflow_id)
    }
    async fn set(&self, name: &str, value: &str, workflow_id: Option<&str>) -> Result<()> {
        WorkflowSecretsService::set(self, name, value, workflow_id).await
    }
    async fn delete(&self, name: &str, workflow_id: Option<&str>) -> Result<bool> {
        WorkflowSecretsService::delete(self, name, workflow_id).await
    }
    async fn delete_for_workflow(&self, workflow_id: &str) -> Result<()> {
        WorkflowSecretsService::delete_for_workflow(self, workflow_id).await
    }
}

#[cfg(test)]
#[path = "secrets_test.rs"]
mod secrets_test;
