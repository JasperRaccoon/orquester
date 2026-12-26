//! `process.nextTick`, and where an error nobody handles ends up.
use crate::error::Error;
use crate::events::Subscription;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::io::Write;
use std::rc::Rc;

type Tick = Box<dyn FnOnce()>;
type Handler = Rc<dyn Fn(&Error)>;

thread_local! {
    static QUEUE: RefCell<VecDeque<Tick>> = const { RefCell::new(VecDeque::new()) };
    static SCHEDULED: Cell<bool> = const { Cell::new(false) };
    static HANDLERS: RefCell<Vec<(u64, Handler)>> = const { RefCell::new(Vec::new()) };
}

/// `process.nextTick(f)`: runs once the current synchronous work ends, in the order queued.
pub fn next_tick(f: impl FnOnce() + 'static) {
    QUEUE.with_borrow_mut(|q| q.push_back(Box::new(f)));
    if !SCHEDULED.replace(true) {
        tokio::task::spawn_local(drain(Unschedule));
    }
}

/// Clears the flag however the drain ends, so a runtime dropped half-way does not wedge the next one.
struct Unschedule;
impl Drop for Unschedule {
    fn drop(&mut self) {
        SCHEDULED.set(false);
        drop(QUEUE.with_borrow_mut(std::mem::take));
    }
}
async fn drain(reset: Unschedule) {
    while let Some(f) = QUEUE.with_borrow_mut(VecDeque::pop_front) {
        if let Err(panic) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
            // A tick that panics takes only itself down.
            tokio::task::spawn_local(drain(reset));
            std::panic::resume_unwind(panic);
        }
    }
    drop(reset);
}

/// `process.on("uncaughtException", f)`.
pub fn on_uncaught(f: impl Fn(&Error) + 'static) -> Subscription {
    thread_local!(static NEXT: Cell<u64> = const { Cell::new(0) });
    let id = NEXT.get();
    NEXT.set(id + 1);
    HANDLERS.with_borrow_mut(|h| h.push((id, Rc::new(f))));
    Subscription::new(move || HANDLERS.with_borrow_mut(|h| h.retain(|(i, _)| *i != id)))
}
/// An error no one handles (an `error` event without a listener). Without an `on_uncaught` handler
/// Node ends the process; here it is written to stderr and the daemon goes on.
pub fn uncaught(error: &Error) {
    let handlers = HANDLERS.with_borrow(Clone::clone);
    if handlers.is_empty() {
        // Not `eprintln!`: it panics when stderr is gone.
        let _ = writeln!(std::io::stderr(), "Uncaught {error:?}");
    }
    handlers.iter().for_each(|(_, f)| f(error));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticks_run_in_order_after_the_current_work() {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let log = seen.clone();
        crate::runtime::run_test(false, async move {
            let (a, b) = (log.clone(), log.clone());
            next_tick(move || {
                a.borrow_mut().push(1);
                next_tick(move || a.borrow_mut().push(3));
            });
            next_tick(move || b.borrow_mut().push(2));
            log.borrow_mut().push(0);
            crate::promise::tick().await;
        });
        assert_eq!(*seen.borrow(), [0, 1, 2, 3]);
    }

    #[test]
    fn a_runtime_dropped_with_ticks_pending_does_not_block_the_next() {
        crate::runtime::run_test(false, async { next_tick(|| {}) });
        let ran = Rc::new(Cell::new(false));
        let flag = ran.clone();
        crate::runtime::run_test(false, async move {
            next_tick(move || flag.set(true));
            crate::promise::tick().await;
        });
        assert!(ran.get());
    }
}
