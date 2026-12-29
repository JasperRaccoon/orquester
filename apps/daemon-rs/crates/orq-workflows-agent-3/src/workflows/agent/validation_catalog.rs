//! Port of apps/daemon/src/workflows/agent/validation-catalog.ts
//!
//! The agent catalogue validation checks chains against (`unknown_agent` / `unknown_model`).
//!
//! Validation is synchronous (the store validates on every write and every summary), the catalogue is not: it is the registry's chat agents plus
//! the provider snapshots' models, read through the daemon's own REST (`load_agents`, the very read an agent block's run-time check makes). So it
//! is cached: `current()` answers the last reading (and refreshes it in the background once stale), and a write route awaits `ready()` first, a
//! bounded refresh, so a save is judged against a catalogue no older than 30 seconds. Without a reading (no API attached yet, the registry
//! unreadable) nothing is checked: an unknown catalogue never refuses a definition. A failed read is not retried for that window either (the last
//! reading, if any, stays), so a broken registry costs one read per window, not one per request; a registry or provider change (`expire`) asks
//! again at once.
use async_trait::async_trait;
use orq_api_5::api_pkg::{WorkflowAgentCatalog, WorkflowCatalogAgentSource, to_workflow_agent_catalog};
use orq_chat_client_1::chat_client::{DaemonApi, LoadAgentsOptions, load_agents};
use orq_workflows_1::workflows::contracts::WorkflowLogger;
use rt::{Promise, time};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

const VALIDATION_CATALOG_TTL_MS: i64 = 30_000;
const VALIDATION_CATALOG_WAIT_MS: i64 = 3_000;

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
    Rc::new_cyclic(|me| CachedCatalog {
        me: me.clone(),
        opts,
        value: RefCell::default(),
        read_at: Cell::default(),
        retry_at: Cell::default(),
        in_flight: RefCell::default(),
        generation: Cell::default(),
    })
}

struct CachedCatalog {
    me: Weak<Self>,
    opts: ValidationCatalogOptions,
    value: RefCell<Option<Rc<WorkflowAgentCatalog>>>,
    /// When `value` was read; `None`: never, or expired.
    read_at: Cell<Option<i64>>,
    /// After a failed read: no new read before this.
    retry_at: Cell<Option<i64>>,
    in_flight: RefCell<Option<Promise<()>>>,
    generation: Cell<u64>,
}

impl CachedCatalog {
    fn refresh(&self) -> Promise<()> {
        if let Some(running) = &*self.in_flight.borrow() {
            return running.clone();
        }
        let (Some(api), Some(me)) = ((self.opts.api)(), self.me.upgrade()) else { return Promise::resolved(()) };
        let mine = self.generation.get();
        let read = rt::spawn(async move {
            match load_agents(api.as_ref(), LoadAgentsOptions { include_legacy_models: true }).await {
                Ok(agents) if mine == me.generation.get() => {
                    let sources = agents.into_iter().map(|agent| WorkflowCatalogAgentSource {
                        id: agent.id,
                        enabled: Some(agent.enabled),
                        status: Some(agent.status),
                        models: Some(agent.models.into_iter().map(|model| model.slug).collect()),
                    });
                    let _previous = me.value.replace(Some(Rc::new(to_workflow_agent_catalog(&sources.collect::<Vec<_>>()))));
                    me.read_at.set(Some(time::now_ms()));
                    me.retry_at.set(None);
                }
                Ok(_) => {}
                Err(error) => {
                    if mine == me.generation.get() {
                        me.retry_at.set(Some(time::now_ms() + VALIDATION_CATALOG_TTL_MS));
                    }
                    if let Some(logger) = &me.opts.logger {
                        logger.debug("workflow validation catalogue read failed", json!({ "error": error.message() }));
                    }
                }
            }
            if mine == me.generation.get() {
                let _read = me.in_flight.take();
            } else if me.stale() {
                // `expire()` overtook this read: whoever waits on it gets the newer one.
                me.refresh().await;
            }
        });
        // A read that ended without waiting has already cleared `in_flight`.
        if !read.is_settled() {
            let _none = self.in_flight.replace(Some(read.clone()));
        }
        read
    }

    fn stale(&self) -> bool {
        let at = time::now_ms();
        self.read_at.get().is_none_or(|read_at| at - read_at >= VALIDATION_CATALOG_TTL_MS)
            && self.retry_at.get().is_none_or(|retry_at| at >= retry_at)
    }
}

#[async_trait(?Send)]
impl ValidationCatalog for CachedCatalog {
    fn current(&self) -> Option<Rc<WorkflowAgentCatalog>> {
        // What was known before the refresh, even one that ends at once: a JS read never answers within the call that starts it.
        let known = self.value.borrow().clone();
        if self.stale() {
            self.refresh().detach();
        }
        known
    }
    async fn ready(&self) {
        if self.stale() {
            time::timeout(VALIDATION_CATALOG_WAIT_MS, self.refresh()).await;
        }
    }
    fn expire(&self) {
        // A read already in flight may predate the change: its answer is dropped, a new read starts.
        self.generation.set(self.generation.get() + 1);
        self.read_at.set(None);
        self.retry_at.set(None);
        let _read = self.in_flight.take();
    }
}

#[cfg(test)]
#[path = "validation_catalog_test.rs"]
mod validation_catalog_test;
