//! One queue per chat, for the services that decide about a chat (`limit-recovery.ts`, `idle-compaction.ts`): each has a private `lane()` in
//! TS, written the same way twice.
use indexmap::IndexMap;
use rt::promise::{Deferred, Promise, after_microtasks, all_settled};
use std::cell::RefCell;
use std::future::Future;
use std::rc::Rc;

/// The tail of each chat's queue; a chat with nothing queued has none. A clone is the same queues.
#[derive(Clone, Default)]
pub(super) struct Lanes(Rc<RefCell<IndexMap<String, Promise<()>>>>);
impl Lanes {
    /// Runs `task` once everything queued before it for `id` has settled, never before the caller goes on. It runs to its end, awaited or not.
    pub(super) fn run<T: Clone + 'static>(&self, id: &str, task: impl Future<Output = T> + 'static) -> Promise<T> {
        let tail = Deferred::new();
        let before = self.0.borrow_mut().insert(id.to_owned(), tail.promise());
        let (lanes, id) = (self.0.clone(), id.to_owned());
        rt::spawn(async move {
            match before.filter(|before| !before.is_settled()) {
                Some(before) => before.await,
                None => after_microtasks(1).await,
            }
            let result = task.await;
            rt::spawn(async move {
                // The caller hears the result first, then the lane is free.
                after_microtasks(1).await;
                tail.resolve(());
                let mut lanes = lanes.borrow_mut();
                if lanes.get(&id).is_some_and(|last| last.ptr_eq(&tail.promise())) {
                    lanes.shift_remove(&id);
                }
            })
            .detach();
            result
        })
    }

    /// Resolves once every queue is empty.
    pub(super) async fn idle(&self) {
        loop {
            let tails: Vec<_> = self.0.borrow().values().cloned().collect();
            if tails.is_empty() {
                return;
            }
            all_settled(tails).await;
        }
    }
}
