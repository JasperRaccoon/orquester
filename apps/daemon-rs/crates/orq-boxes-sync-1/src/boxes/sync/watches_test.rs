//! Port of apps/daemon/src/boxes/sync/watches.test.ts
//!
//! [`BoxConfigWatches`]: one watch per (box, agent, roots) however often a scope is synced, none for a box that is not active, every watch
//! released with its box (or all at once), and the `syncing` wrapper keeping a scope watched only after its `ensure_synced` succeeded.
use super::*;
use orq_boxes_1::boxes::contracts::BoxSyncAgent;
use rt::Error;
use std::cell::Cell;

#[derive(Default)]
struct RecordingSync {
    watching: Rc<RefCell<IndexMap<String, i64>>>,
    fail_sync: bool,
    fail_watch: Cell<bool>,
}
impl RecordingSync {
    fn live(&self) -> Vec<String> {
        self.watching.borrow().iter().filter(|(_, refs)| **refs > 0).map(|(key, refs)| format!("{key}x{refs}")).collect()
    }
}
#[async_trait(?Send)]
impl BoxConfigSync for RecordingSync {
    async fn ensure_synced(&self, _: &str, _: &BoxSyncScope, _: AbortSignal, _: BoxEnsureSyncedOptions) -> Result<()> {
        if self.fail_sync { Err(Error::new("box gone")) } else { Ok(()) }
    }
    fn watch(&self, box_id: &str, scope: &BoxSyncScope) -> Result<Subscription> {
        if self.fail_watch.get() {
            return Err(Error::new("Box disconnected"));
        }
        let mut roots = scope.config_roots.clone();
        roots.sort();
        roots.dedup();
        let key = format!("{box_id}|{}|{}", scope.agent, roots.join(","));
        *self.watching.borrow_mut().entry(key.clone()).or_default() += 1;
        let watching = self.watching.clone();
        Ok(Subscription::new(move || *watching.borrow_mut().entry(key.clone()).or_insert(1) -= 1))
    }
    async fn turn_ended(&self, _: &str, _: &str) -> Result<()> {
        Ok(())
    }
}

fn scope(agent: BoxSyncAgent, roots: &[&str]) -> BoxSyncScope {
    BoxSyncScope { agent, config_roots: roots.iter().map(|root| (*root).to_owned()).collect(), thread_id: None }
}

fn watches_of(sync: &Rc<RecordingSync>, active: fn(&str) -> bool) -> Rc<BoxConfigWatches> {
    BoxConfigWatches::new(BoxConfigWatchesOptions { sync: sync.clone(), active: Rc::new(active), logger: None })
}

/// keep holds one watch per scope (roots in any order), only for active boxes; release ends a box's watches
#[rt::test]
async fn keep_holds_one_watch_per_scope() {
    use BoxSyncAgent::{Claude, Codex};
    let sync = Rc::new(RecordingSync::default());
    let watches = watches_of(&sync, |box_id| matches!(box_id, "b1" | "b2"));
    watches.keep("b1", &scope(Claude, &["/h/claude"]));
    watches.keep("b1", &scope(Claude, &["/h/claude"]));
    watches.keep("b1", &scope(Claude, &["/p/v1", "/h/claude"]));
    watches.keep("b1", &scope(Claude, &["/h/claude", "/p/v1", "/h/claude"]));
    watches.keep("b1", &scope(Codex, &["/h/codex"]));
    watches.keep("b1", &scope(Codex, &[]));
    watches.keep("b2", &scope(Claude, &["/h/claude"]));
    watches.keep("b3", &scope(Claude, &["/h/claude"]));
    let mut live = sync.live();
    live.sort();
    assert_eq!(live, ["b1|claude|/h/claude,/p/v1x1", "b1|claude|/h/claudex1", "b1|codex|/h/codexx1", "b2|claude|/h/claudex1"]);

    watches.release("b1");
    assert_eq!(sync.live(), ["b2|claude|/h/claudex1"]);
    // Kept again after a release (the plugin back on): a fresh watch.
    watches.keep("b1", &scope(Claude, &["/h/claude"]));
    watches.release_all();
    assert!(sync.live().is_empty());
}

/// a failed initial sync does not keep a watch
#[rt::test]
async fn a_failed_initial_sync_does_not_keep_a_watch() {
    let sync = Rc::new(RecordingSync { fail_sync: true, ..Default::default() });
    let watches = watches_of(&sync, |_| true);
    let syncing = watches.syncing(sync.clone());
    let failed = syncing.ensure_synced("b1", &scope(BoxSyncAgent::Claude, &["/h"]), AbortSignal::never(), Default::default()).await;
    assert!(failed.unwrap_err().message().contains("box gone"));
    assert!(sync.live().is_empty());
}

/// a watch that cannot start can be retried
#[rt::test]
async fn a_watch_that_cannot_start_can_be_retried() {
    let sync = Rc::new(RecordingSync::default());
    sync.fail_watch.set(true);
    let watches = watches_of(&sync, |_| true);
    let scope = scope(BoxSyncAgent::Claude, &["/h/claude"]);
    watches.keep("b1", &scope);
    sync.fail_watch.set(false);
    watches.keep("b1", &scope);
    assert_eq!(sync.live(), ["b1|claude|/h/claudex1"]);
    watches.release_all();
    assert!(sync.live().is_empty());
}
