//! The seam the daemon's tests use: `t.mock.method(InferenceSession, "create", …)`.
use crate::session::{InferenceSession, ModelSource, SessionOptions};
use rt_core::{LocalBoxFuture, Result};
use std::cell::RefCell;
use std::rc::Rc;

type Create = Rc<dyn Fn(ModelSource, SessionOptions) -> LocalBoxFuture<'static, Result<InferenceSession>>>;
thread_local!(static MOCKED: RefCell<Option<Create>> = const { RefCell::new(None) });

pub(crate) fn mocked() -> Option<Create> {
    MOCKED.with_borrow(Clone::clone)
}

/// Makes `InferenceSession::create` on this thread call `create` until the guard is dropped.
#[must_use = "dropping the guard restores the real one"]
pub fn mock_create(create: impl Fn(ModelSource, SessionOptions) -> LocalBoxFuture<'static, Result<InferenceSession>> + 'static) -> MockGuard {
    MockGuard(MOCKED.replace(Some(Rc::new(create))))
}
/// Restores what `mock_create` replaced when dropped.
pub struct MockGuard(Option<Create>);
impl Drop for MockGuard {
    fn drop(&mut self) {
        MOCKED.set(self.0.take());
    }
}
