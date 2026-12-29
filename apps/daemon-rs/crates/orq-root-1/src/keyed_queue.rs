//! Port of apps/daemon/src/keyed-queue.ts
use indexmap::IndexMap;
use rt::Promise;
use rt::promise::after_microtasks;
use std::cell::RefCell;
use std::future::Future;
use std::rc::Rc;

/// Runs tasks one at a time per key: each starts once the earlier ones of its key ended, however they ended.
#[derive(Default)]
pub struct KeyedQueue {
    tails: Rc<RefCell<IndexMap<String, Promise<()>>>>,
}
impl KeyedQueue {
    /// Never starts `task` within this call; it runs to its end, awaited or not.
    pub fn run<T: Clone + 'static>(&self, key: &str, task: impl Future<Output = T> + 'static) -> Promise<T> {
        let previous = self.tails.borrow().get(key).cloned();
        let result = rt::spawn(async move {
            match previous.filter(|previous| !previous.is_settled()) {
                Some(previous) => previous.await,
                None => after_microtasks(1).await,
            }
            task.await
        });
        let ended = result.clone();
        let tail = rt::spawn(async move {
            ended.await;
        });
        self.tails.borrow_mut().insert(key.to_owned(), tail.clone());
        let (tails, key) = (self.tails.clone(), key.to_owned());
        rt::spawn(async move {
            tail.clone().await;
            let mut tails = tails.borrow_mut();
            if tails.get(&key).is_some_and(|last| last.ptr_eq(&tail)) {
                tails.shift_remove(&key);
            }
        })
        .detach();
        result
    }

    /// Whether a task of `key` runs or waits.
    pub fn has(&self, key: &str) -> bool {
        self.tails.borrow().contains_key(key)
    }

    /// Per key, the end of its last task.
    pub fn pending(&self) -> Vec<Promise<()>> {
        self.tails.borrow().values().cloned().collect()
    }

    /// Resolves once no key has a task left, the tasks added meanwhile included.
    pub async fn idle(&self) {
        while !self.tails.borrow().is_empty() {
            for tail in self.pending() {
                tail.await;
            }
            // A key whose last task ended leaves the list before the next look.
            after_microtasks(1).await;
        }
    }
}
