//! Port of apps/daemon/src/workflows/agent/validation-catalog.ts
//!
//! The agent catalogue validation checks chains against (`unknown_agent` / `unknown_model`, spec §7.2).
//!
//! Validation is synchronous (the store validates on every write and every summary), the catalogue is not: it is the registry's chat agents plus
//! the provider snapshots' models, read through the daemon's own REST (`load_agents`, the very read an agent block's run-time check makes). So it
//! is cached: `current()` answers the last reading (and refreshes it in the background once stale), and a write route awaits `ready()` first, a
//! bounded refresh, so a save is judged against a catalogue no older than 30 seconds. Without a reading (no API attached yet, the registry
//! unreadable) nothing is checked: an unknown catalogue never refuses a definition. A failed read is not retried for that window either (the last
//! reading, if any, stays), so a broken registry costs one read per window, not one per request; a registry or provider change (`expire`) asks
//! again at once.
use async_trait::async_trait;
use orq_api_5::api_pkg::WorkflowAgentCatalog;
use orq_chat_client_1::chat_client::DaemonApi;
use orq_workflows_1::workflows::contracts::WorkflowLogger;
use std::rc::Rc;

/// The cached catalogue.
#[async_trait(?Send)]
pub trait ValidationCatalog {
    /// The latest reading, or `None`; a stale one starts a refresh in the background.
    fn current(&self) -> Option<Rc<WorkflowAgentCatalog>>;
    /// Refresh when stale, waiting at most three seconds; never fails.
    async fn ready(&self);
    /// The host's catalogue changed (a registry entry, a provider snapshot): the next `current()` / `ready()` reads again, even inside a failed
    /// read's backoff, while the last reading still answers until then, so nothing flips to "unchecked" in between.
    fn expire(&self);
}

/// What [`create_validation_catalog`] reads through.
#[derive(Clone)]
pub struct ValidationCatalogOptions {
    /// The daemon's client, `None` until it is attached.
    pub api: Rc<dyn Fn() -> Option<Rc<dyn DaemonApi>>>,
    /// Only `debug` is used.
    pub logger: Option<Rc<dyn WorkflowLogger>>,
}

/// A catalogue with no reading yet. Its times are `rt::time::now_ms`'s.
pub fn create_validation_catalog(opts: ValidationCatalogOptions) -> Rc<dyn ValidationCatalog> {
    todo!()
}
