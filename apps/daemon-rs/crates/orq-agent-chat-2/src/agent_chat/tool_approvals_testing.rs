//! Port of apps/daemon/src/agent-chat/tool-approvals.testing.ts
use super::tool_approvals::{ToolApprovalClock, ToolApprovalTimer};
use indexmap::IndexMap;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// A clock the test advances by hand: no sleeps.
pub struct FakeApprovalClock {
    t: Cell<i64>,
    timers: RefCell<IndexMap<i64, (i64, Box<dyn FnOnce()>)>>,
    next: Cell<i64>,
}
impl FakeApprovalClock {
    pub fn new() -> Rc<Self> {
        Rc::new(Self { t: Cell::new(rt::date::parse_ms("2026-10-15T10:00:00.000Z").unwrap()), timers: RefCell::default(), next: Cell::new(1) })
    }
    /// Moves the time on and runs the timers it made due.
    pub fn advance(&self, ms: i64) {
        self.t.set(self.t.get() + ms);
        let due: Vec<i64> = self.timers.borrow().iter().filter(|(_, (at, _))| *at <= self.t.get()).map(|(id, _)| *id).collect();
        for id in due {
            let timer = self.timers.borrow_mut().shift_remove(&id);
            if let Some((_, f)) = timer {
                f();
            }
        }
    }
    /// How many timers wait.
    pub fn armed(&self) -> usize {
        self.timers.borrow().len()
    }
}
impl ToolApprovalClock for FakeApprovalClock {
    fn now(&self) -> i64 {
        self.t.get()
    }
    fn set_timer(&self, f: Box<dyn FnOnce()>, ms: i64) -> ToolApprovalTimer {
        let id = self.next.replace(self.next.get() + 1);
        self.timers.borrow_mut().insert(id, (self.t.get() + ms, f));
        Rc::new(id)
    }
    fn clear_timer(&self, handle: &ToolApprovalTimer) {
        let timer = self.timers.borrow_mut().shift_remove(handle.downcast_ref::<i64>().unwrap());
        drop(timer);
    }
}
