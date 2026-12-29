//! Port of apps/daemon/src/slot-gate.ts
use rt::abort::AbortSignal;
use rt::{Deferred, Error, Result};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

/// How many calls may wait for a slot, and what one more is refused with.
pub struct WaitingCap {
    pub max: usize,
    pub refusal: fn() -> Error,
}

/// A counting semaphore: a freed slot passes straight to the next waiter, first come first served, and waits honour an abort signal. Without a `cap` any
/// number wait.
pub struct SlotGate {
    limit: usize,
    cap: Option<WaitingCap>,
    active: Cell<usize>,
    waiters: RefCell<VecDeque<(u64, Rc<dyn Fn()>)>>,
    next: Cell<u64>,
}
impl SlotGate {
    pub fn new(limit: usize, cap: Option<WaitingCap>) -> Rc<Self> {
        Rc::new(Self { limit, cap, active: Cell::new(0), waiters: RefCell::default(), next: Cell::new(0) })
    }

    /// Resolves with what frees the slot (harmless to call again); fails with the signal's reason.
    pub async fn enter(self: &Rc<Self>, signal: &AbortSignal) -> Result<Rc<dyn Fn()>> {
        signal.throw_if_aborted()?;
        if self.active.get() < self.limit {
            self.active.set(self.active.get() + 1);
        } else {
            if let Some(cap) = self.cap.as_ref().filter(|cap| self.waiters.borrow().len() >= cap.max) {
                return Err((cap.refusal)());
            }
            let turn = Deferred::<Result<()>>::new();
            let id = self.next.replace(self.next.get() + 1);
            let (gate, t) = (Rc::downgrade(self), turn.clone());
            let listener = signal.on_abort(move |reason| {
                if let Some(gate) = gate.upgrade() {
                    gate.waiters.borrow_mut().retain(|(waiter, _)| *waiter != id);
                }
                t.reject(reason.clone());
            });
            let (s, t) = (signal.clone(), turn.clone());
            let hand_over: Rc<dyn Fn()> = Rc::new(move || {
                s.off(listener);
                t.resolve(Ok(()));
            });
            self.waiters.borrow_mut().push_back((id, hand_over));
            turn.promise().await?;
        }
        let (gate, released) = (self.clone(), Cell::new(false));
        Ok(Rc::new(move || {
            if released.replace(true) {
                return;
            }
            let next = gate.waiters.borrow_mut().pop_front();
            match next {
                Some((_, next)) => next(),
                None => gate.active.set(gate.active.get() - 1),
            }
        }))
    }
}
