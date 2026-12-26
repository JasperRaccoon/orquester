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
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{WorkflowSecretName, WorkflowSecretsChangedPayload};
use orq_config_3::config_pkg::{WorkflowSecretsFile, create_default_workflow_secrets_file};
use orq_workflows_1::workflows::contracts::{SecretResolver, SecretStore};
use rt::console::{Logger, console};
use rt::events::Emitter;
use rt::{Promise, Result};
use std::cell::RefCell;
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
        todo!()
    }

    /// Why mutations are refused this run (the file on disk cannot be replaced safely), or `None`.
    pub fn blocked(&self) -> Option<String> {
        self.inner.blocked_reason.borrow().clone()
    }

    /// The global secrets' names, plus the workflow's own; by name, the global one first.
    pub fn list(&self, workflow_id: Option<&str>) -> Vec<WorkflowSecretName> {
        todo!("{workflow_id:?}")
    }

    /// The names a workflow can read (global + its own), for validation.
    pub fn names(&self, workflow_id: Option<&str>) -> Vec<String> {
        todo!("{workflow_id:?}")
    }

    /// name → value, a workflow's own secrets shadowing global ones. Engine-internal only.
    pub fn resolve(&self, workflow_id: &str) -> IndexMap<String, String> {
        todo!("{workflow_id}")
    }

    /// Stores a value (a global one without a workflow). Fails with a `WorkflowError`: 400 `SECRET_INVALID`, 503 `WORKFLOWS_UNAVAILABLE`.
    pub async fn set(&self, name: &str, value: &str, workflow_id: Option<&str>) -> Result<()> {
        todo!("{name} {} {workflow_id:?}", value.len())
    }

    /// False when there was none, or no secret can have that name. Fails with 503 `WORKFLOWS_UNAVAILABLE`.
    pub async fn delete(&self, name: &str, workflow_id: Option<&str>) -> Result<bool> {
        todo!("{name} {workflow_id:?}")
    }

    /// Cascade of a workflow delete. A read-only store holds nothing to delete and must not fail the delete it follows.
    pub async fn delete_for_workflow(&self, workflow_id: &str) -> Result<()> {
        todo!("{workflow_id}")
    }

    /// Waits for every write started so far. Never fails.
    pub async fn flush(&self) {
        let writes = self.inner.writes.borrow().clone();
        writes.await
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
