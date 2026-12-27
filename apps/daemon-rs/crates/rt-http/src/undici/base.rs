//! `DispatcherBase`: closing and destroying, once and for whoever asks.
use super::errors;
use futures::Future;
use rt_core::events::{Emitter, Subscription};
use rt_core::{Error, Promise, Result, spawn};
use std::cell::{Cell, RefCell};

#[derive(Default)]
pub(super) struct Base {
    pub destroyed: Cell<bool>,
    pub closed: Cell<bool>,
    closing: RefCell<Option<Promise<Result<()>>>>,
    destroying: RefCell<Option<Promise<Result<()>>>>,
    pub drain: Emitter<()>,
    pub connect: Emitter<()>,
    pub disconnect: Emitter<()>,
    pub connection_error: Emitter<()>,
}
impl Base {
    /// What `dispatch` throws first.
    pub fn check(&self) -> Result<()> {
        if self.destroyed.get() {
            return Err(errors::client_destroyed());
        }
        if self.closed.get() { Err(errors::client_closed()) } else { Ok(()) }
    }
    /// `close()`: `wait` is `[kClose]`, `destroy` what follows it.
    pub fn close<D: Future<Output = Result<()>> + 'static>(
        &self,
        wait: impl FnOnce() -> Promise<()>,
        destroy: impl FnOnce() -> D + 'static,
    ) -> Promise<Result<()>> {
        if self.destroyed.get() {
            return Promise::resolved(Err(errors::client_destroyed()));
        }
        if self.closed.replace(true)
            && let Some(p) = self.closing.borrow().clone()
        {
            return p;
        }
        let waiting = wait();
        let p = spawn(async move {
            waiting.await;
            destroy().await
        });
        *self.closing.borrow_mut() = Some(p.clone());
        p
    }
    /// `destroy(err)`: `run` is `[kDestroy]`.
    pub fn destroy(&self, error: Option<Error>, run: impl FnOnce(Error) -> Promise<()>) -> Promise<Result<()>> {
        if self.destroyed.replace(true) {
            return self.destroying.borrow().clone().unwrap_or_else(|| Promise::resolved(Ok(())));
        }
        let gone = run(error.unwrap_or_else(errors::client_destroyed));
        let p = spawn(async move {
            gone.await;
            Ok(())
        });
        *self.destroying.borrow_mut() = Some(p.clone());
        p
    }
    /// Passes every event on to `to`.
    pub fn forward<T: AsRef<Base> + 'static>(&self, to: std::rc::Weak<T>) {
        let pass = |from: &Emitter<()>, pick: fn(&Base) -> &Emitter<()>| -> Subscription {
            let to = to.clone();
            from.on(move |()| {
                if let Some(t) = to.upgrade() {
                    pick((*t).as_ref()).emit(&());
                }
            })
        };
        pass(&self.connect, |b| &b.connect);
        pass(&self.disconnect, |b| &b.disconnect);
        pass(&self.connection_error, |b| &b.connection_error);
    }
}

/// `setImmediate(f)`: after the event loop looked at its sockets. The answer stops it.
pub(super) fn immediate(f: impl FnOnce() + 'static) -> Subscription {
    let task = tokio::task::spawn_local(async move {
        tokio::task::yield_now().await;
        tokio::task::yield_now().await;
        f();
    });
    let task = task.abort_handle();
    Subscription::new(move || task.abort())
}
