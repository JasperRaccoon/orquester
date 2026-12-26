//! Port of apps/daemon/src/boxes/sync/watches.ts
//!
//! The standing config watches of project boxes (spec §8.3): a box's agent config stays equal to the host's for as long as the box lives,
//! not only at a CLI launch or a turn end. Every scope a box was synced with (each managed account home at setup, each chat's account home
//! plus its Agent Profile's prepared dir at launch) is kept under `BoxConfigSync::watch`: host edits reach the box within the sync's
//! debounce, box edits become change sets, and every reconnect runs a full pass, until the box is destroyed or the plugin is turned off.
//!
//! Watches are held per (box, agent, roots), once each; [`BoxConfigWatches::syncing`] wraps a `BoxConfigSync` so that every successful
//! `ensure_synced` keeps its scope watched.
use super::config_sync::BoxSyncLogger;
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_boxes_1::boxes::contracts::{BoxConfigSync, BoxEnsureSyncedOptions, BoxSyncScope};
use rt::Result;
use rt::abort::AbortSignal;
use rt::events::Subscription;
use std::cell::RefCell;
use std::rc::Rc;

/// What [`BoxConfigWatches`] needs.
#[derive(Clone)]
pub struct BoxConfigWatchesOptions {
    /// Only `watch` is used.
    pub sync: Rc<dyn BoxConfigSync>,
    /// Whether a box's config is kept in sync now (the plugin is on and it is a live project box).
    pub active: Rc<dyn Fn(&str) -> bool>,
    /// Only `warn` is used.
    pub logger: Option<Rc<dyn BoxSyncLogger>>,
}

/// The watches held.
pub struct BoxConfigWatches {
    options: BoxConfigWatchesOptions,
    /// Box id → scope key → the watch's release.
    held: RefCell<IndexMap<String, IndexMap<String, Subscription>>>,
}
impl BoxConfigWatches {
    /// Holds nothing yet.
    pub fn new(options: BoxConfigWatchesOptions) -> Rc<Self> {
        Rc::new(Self { options, held: RefCell::default() })
    }
    /// Keep a scope of a box watched (idempotent; its `thread_id` is ignored); nothing for a box that is not
    /// [`BoxConfigWatchesOptions::active`].
    pub fn keep(&self, box_id: &str, scope: &BoxSyncScope) {
        let roots: IndexSet<&String> = scope.config_roots.iter().filter(|root| !root.is_empty()).collect();
        let mut roots: Vec<String> = roots.into_iter().cloned().collect();
        rt::sort::sort(&mut roots);
        if roots.is_empty() || !(self.options.active)(box_id) {
            return;
        }
        let key = format!("{}\n{}", scope.agent, roots.join("\n"));
        if self.held.borrow().get(box_id).is_some_and(|scopes| scopes.contains_key(&key)) {
            return;
        }
        let release = match self.options.sync.watch(box_id, &BoxSyncScope { agent: scope.agent, config_roots: roots, thread_id: None }) {
            Ok(release) => release,
            Err(error) => {
                if let Some(logger) = &self.options.logger {
                    logger.warn(&format!("box sync ({box_id}): could not watch a config scope: {}", error.message()));
                }
                return;
            }
        };
        self.held.borrow_mut().entry(box_id.to_owned()).or_default().insert(key, release);
    }
    /// Stop every watch of a box (its destroy).
    pub fn release(&self, box_id: &str) {
        let scopes = self.held.borrow_mut().shift_remove(box_id);
        for release in scopes.into_iter().flat_map(IndexMap::into_values) {
            release.off();
        }
    }
    /// Stop every watch (the plugin was turned off, the daemon stops).
    pub fn release_all(&self) {
        let box_ids: Vec<String> = self.held.borrow().keys().cloned().collect();
        for box_id in box_ids {
            self.release(&box_id);
        }
    }
    /// `sync` with every successful `ensure_synced` also keeping its scope watched.
    pub fn syncing(self: &Rc<Self>, sync: Rc<dyn BoxConfigSync>) -> Rc<dyn BoxConfigSync> {
        Rc::new(WatchedSync { watches: self.clone(), sync })
    }
}

/// What [`BoxConfigWatches::syncing`] answers.
struct WatchedSync {
    watches: Rc<BoxConfigWatches>,
    sync: Rc<dyn BoxConfigSync>,
}
#[async_trait(?Send)]
impl BoxConfigSync for WatchedSync {
    async fn ensure_synced(&self, box_id: &str, scope: &BoxSyncScope, signal: AbortSignal, options: BoxEnsureSyncedOptions) -> Result<()> {
        self.sync.ensure_synced(box_id, scope, signal, options).await?;
        self.watches.keep(box_id, scope);
        Ok(())
    }
    fn watch(&self, box_id: &str, scope: &BoxSyncScope) -> Result<Subscription> {
        self.sync.watch(box_id, scope)
    }
    async fn turn_ended(&self, box_id: &str, thread_id: &str) -> Result<()> {
        self.sync.turn_ended(box_id, thread_id).await
    }
    fn turn_started(&self, box_id: &str, thread_id: &str) -> Result<()> {
        self.sync.turn_started(box_id, thread_id)
    }
}

#[cfg(test)]
#[path = "watches_test.rs"]
mod watches_test;
