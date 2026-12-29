//! `EventEmitter` for one event type: listeners run synchronously, in registration order, over the
//! list as it was when `emit` was called. For a multi-event emitter, keep one `Emitter` per event.
use std::cell::{Cell, RefCell};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::rc::Rc;

type Listeners<E> = Vec<(u64, bool, Rc<dyn Fn(&E)>)>;

pub struct Emitter<E> {
    listeners: Rc<RefCell<Listeners<E>>>,
    next: Rc<Cell<u64>>,
}
impl<E> Clone for Emitter<E> {
    fn clone(&self) -> Self {
        Self { listeners: self.listeners.clone(), next: self.next.clone() }
    }
}
impl<E> Default for Emitter<E> {
    fn default() -> Self {
        Self { listeners: Rc::default(), next: Rc::default() }
    }
}
impl<E: 'static> Emitter<E> {
    pub fn new() -> Self {
        Self::default()
    }
    fn add(&self, once: bool, f: Rc<dyn Fn(&E)>) -> Subscription {
        let id = self.next.get();
        self.next.set(id + 1);
        self.listeners.borrow_mut().push((id, once, f));
        let listeners = Rc::downgrade(&self.listeners);
        Subscription(Rc::new(move || {
            if let Some(l) = listeners.upgrade() {
                l.borrow_mut().retain(|(i, _, _)| *i != id);
            }
        }))
    }
    /// The subscription stays until `off()`; dropping it does not unsubscribe.
    pub fn on(&self, f: impl Fn(&E) + 'static) -> Subscription {
        self.add(false, Rc::new(f))
    }
    pub fn once(&self, f: impl Fn(&E) + 'static) -> Subscription {
        self.add(true, Rc::new(f))
    }
    /// True when someone listened. A listener that panics keeps the event from no other one, who may settle what somebody waits for: the
    /// panic goes on after the last.
    pub fn emit(&self, event: &E) -> bool {
        let now: Listeners<E> = self.listeners.borrow().clone();
        let mut panicked = None;
        for (id, once, f) in &now {
            if *once {
                self.listeners.borrow_mut().retain(|(i, _, _)| i != id);
            }
            if let Err(panic) = catch_unwind(AssertUnwindSafe(|| f(event))) {
                panicked.get_or_insert(panic);
            }
        }
        if let Some(panic) = panicked {
            resume_unwind(panic);
        }
        !now.is_empty()
    }
    pub fn listener_count(&self) -> usize {
        self.listeners.borrow().len()
    }
    pub fn remove_all(&self) {
        self.listeners.borrow_mut().clear();
    }
}

#[derive(Clone)]
pub struct Subscription(Rc<dyn Fn()>);
impl Subscription {
    pub fn new(off: impl Fn() + 'static) -> Self {
        Self(Rc::new(off))
    }
    pub fn off(&self) {
        (self.0)()
    }
}
