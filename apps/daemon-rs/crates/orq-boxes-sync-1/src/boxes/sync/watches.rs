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
use indexmap::IndexMap;
use orq_boxes_1::boxes::contracts::{BoxConfigSync, BoxSyncScope};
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
        todo!()
    }
    /// Stop every watch of a box (its destroy).
    pub fn release(&self, box_id: &str) {
        todo!()
    }
    /// Stop every watch (the plugin was turned off, the daemon stops).
    pub fn release_all(&self) {
        todo!()
    }
    /// `sync` with every successful `ensure_synced` also keeping its scope watched.
    pub fn syncing(self: &Rc<Self>, sync: Rc<dyn BoxConfigSync>) -> Rc<dyn BoxConfigSync> {
        todo!()
    }
}
