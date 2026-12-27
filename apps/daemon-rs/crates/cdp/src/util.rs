//! `Mutex`, `TimeoutSettings` and the rest of puppeteer's own small tools.
use crate::errors::TimeoutError;
use rt::{Deferred, Error};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::{Rc, Weak};

pub(crate) const PACKAGE_VERSION: &str = "24.43.1";

/// `util/Mutex.ts`: FIFO. The lock is held until its guard is dropped.
#[derive(Default)]
pub(crate) struct Mutex {
    locked: Cell<bool>,
    waiting: RefCell<VecDeque<Deferred<()>>>,
}
pub(crate) struct Guard {
    mutex: Rc<Mutex>,
    turn: Deferred<()>,
    on_release: Option<Box<dyn FnOnce()>>,
}
impl Mutex {
    /// Takes its place in the line now; the lock is there when the future is ready.
    pub(crate) fn acquire(self: &Rc<Self>, on_release: Option<Box<dyn FnOnce()>>) -> impl Future<Output = Guard> + use<> {
        let turn = Deferred::new();
        if self.locked.replace(true) {
            self.waiting.borrow_mut().push_back(turn.clone());
        } else {
            turn.resolve(());
        }
        let guard = Guard { mutex: self.clone(), turn: turn.clone(), on_release };
        async move {
            let guard = guard;
            turn.promise().await;
            guard
        }
    }
}
impl Drop for Guard {
    fn drop(&mut self) {
        if let Some(f) = self.on_release.take() {
            f();
        }
        // Given up before its turn came: the lock is another's.
        if self.turn.resolve(()) {
            return;
        }
        loop {
            let next = self.mutex.waiting.borrow_mut().pop_front();
            match next {
                Some(turn) if !turn.resolve(()) => {}
                Some(_) => return,
                None => return self.mutex.locked.set(false),
            }
        }
    }
}

/// `common/TimeoutSettings.ts`.
#[derive(Default)]
pub(crate) struct TimeoutSettings {
    pub default: Cell<Option<i64>>,
    pub navigation: Cell<Option<i64>>,
}
impl TimeoutSettings {
    const DEFAULT: i64 = 30_000;
    pub(crate) fn navigation_timeout(&self) -> i64 {
        self.navigation.get().or(self.default.get()).unwrap_or(Self::DEFAULT)
    }
    pub(crate) fn timeout(&self) -> i64 {
        self.default.get().unwrap_or(Self::DEFAULT)
    }
}

/// `Timed out after waiting 30000ms`.
pub(crate) fn wait_timeout(ms: i64) -> Error {
    TimeoutError(format!("Timed out after waiting {ms}ms")).into()
}

/// `a === b` for the objects of this crate: the same page, browser or session.
pub fn same<A: ?Sized, B: ?Sized>(a: &Rc<A>, b: &Rc<B>) -> bool {
    std::ptr::addr_eq(Rc::as_ptr(a), Rc::as_ptr(b))
}

/// The object a `Weak` made by `Rc::new_cyclic` belongs to; methods of it can only run while it lives.
pub(crate) fn this<T>(weak: &Weak<T>) -> Rc<T> {
    weak.upgrade().unwrap_or_else(|| unreachable!("a method runs on an object that is alive"))
}
