//! As many connections to an origin as are wanted at once (`lib/dispatcher/pool.js`, `pool-base.js`).
use super::OriginOptions;
use super::base::Base;
use super::client::{Client, parse_origin};
use super::errors::invalid_argument;
use super::request::{DispatchOptions, Handler};
use rt_core::{Deferred, Error, Promise, Result, next_tick, spawn};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

struct Member {
    client: Rc<Client>,
    need_drain: Cell<bool>,
}
pub(super) struct Pool {
    origin: String,
    options: OriginOptions,
    clients: RefCell<Vec<Rc<Member>>>,
    queue: RefCell<VecDeque<(DispatchOptions, Rc<dyn Handler>)>>,
    need_drain: Cell<bool>,
    closed_resolve: RefCell<Option<Deferred<()>>>,
    pub base: Base,
}
impl AsRef<Base> for Pool {
    fn as_ref(&self) -> &Base {
        &self.base
    }
}

async fn all_gone(all: Vec<Promise<Result<()>>>) {
    for p in all {
        let _ = p.await;
    }
}

impl Pool {
    pub fn new(origin: &str, options: &OriginOptions) -> Result<Rc<Self>> {
        let origin = parse_origin(origin)?.origin();
        Ok(Rc::new(Self {
            origin,
            options: options.clone(),
            clients: RefCell::default(),
            queue: RefCell::default(),
            need_drain: Cell::new(false),
            closed_resolve: RefCell::default(),
            base: Base::default(),
        }))
    }
    /// `[kGetDispatcher]`.
    fn client(self: &Rc<Self>) -> Result<Option<Rc<Member>>> {
        let free = self.clients.borrow().iter().find(|m| !m.need_drain.get()).cloned();
        if free.is_some() {
            return Ok(free);
        }
        if self.options.connections.is_some_and(|n| n > 0 && self.clients.borrow().len() >= n) {
            return Ok(None);
        }
        let member = Rc::new(Member { client: Client::new(&self.origin, &self.options)?, need_drain: Cell::new(false) });
        let (this, m) = (Rc::downgrade(self), Rc::downgrade(&member));
        member.client.base.drain.on(move |()| {
            if let (Some(p), Some(m)) = (this.upgrade(), m.upgrade()) {
                p.drained(&m);
            }
        });
        // One that could not connect is not asked again.
        let (this, m) = (Rc::downgrade(self), Rc::downgrade(&member));
        member.client.base.connection_error.on(move |()| {
            if let (Some(p), Some(m)) = (this.upgrade(), m.upgrade()) {
                let mut clients = p.clients.borrow_mut();
                if let Some(at) = clients.iter().position(|c| Rc::ptr_eq(c, &m)) {
                    clients.remove(at);
                }
            }
        });
        member.client.base.forward(Rc::downgrade(self));
        self.clients.borrow_mut().push(member.clone());
        if self.need_drain.get() {
            let (this, m) = (self.clone(), member.clone());
            next_tick(move || {
                if this.need_drain.get() {
                    this.drained(&m);
                }
            });
        }
        Ok(Some(member))
    }
    /// `[kOnDrain]`: what waited goes to the client that has room.
    fn drained(&self, member: &Rc<Member>) {
        let mut need_drain = false;
        while !need_drain {
            let next = self.queue.borrow_mut().pop_front();
            let Some((options, handler)) = next else { break };
            need_drain = !give(&member.client, options, &handler);
        }
        member.need_drain.set(need_drain);
        if !need_drain && self.need_drain.replace(false) {
            self.base.drain.emit(&());
        }
        if self.queue.borrow().is_empty()
            && let Some(d) = self.closed_resolve.take()
        {
            let all = self.close_all();
            spawn(async move {
                all_gone(all).await;
                d.resolve(());
            })
            .detach();
        }
    }
    fn close_all(&self) -> Vec<Promise<Result<()>>> {
        let clients = self.clients.borrow().clone();
        clients.iter().filter(|m| !m.client.base.destroyed.get()).map(|m| m.client.close()).collect()
    }
    pub fn dispatch(self: &Rc<Self>, options: DispatchOptions, handler: Rc<dyn Handler>) -> Result<bool> {
        self.base.check()?;
        match self.client()? {
            None => {
                self.need_drain.set(true);
                self.queue.borrow_mut().push_back((options, handler));
            }
            Some(m) => {
                if !give(&m.client, options, &handler) {
                    m.need_drain.set(true);
                    let another = self.client()?.is_some();
                    self.need_drain.set(!another);
                }
            }
        }
        Ok(!self.need_drain.get())
    }
    pub fn close(self: &Rc<Self>) -> Promise<Result<()>> {
        let this = self.clone();
        self.base.close(
            || {
                if self.queue.borrow().is_empty() {
                    spawn(all_gone(self.close_all()))
                } else {
                    let d = Deferred::new();
                    *self.closed_resolve.borrow_mut() = Some(d.clone());
                    d.promise()
                }
            },
            move || this.destroy(None),
        )
    }
    pub fn destroy(self: &Rc<Self>, error: Option<Error>) -> Promise<Result<()>> {
        self.base.destroy(error, |error| {
            let waiting = std::mem::take(&mut *self.queue.borrow_mut());
            for (_, handler) in waiting {
                handler.on_error(error.clone());
            }
            let clients = self.clients.borrow().clone();
            spawn(all_gone(clients.iter().map(|m| m.client.destroy(Some(error.clone()))).collect()))
        })
    }
}
/// `client.dispatch(options, handler)`: what it throws is told to the handler.
fn give(client: &Rc<Client>, options: DispatchOptions, handler: &Rc<dyn Handler>) -> bool {
    client.dispatch(options, handler.clone()).unwrap_or_else(|e| {
        handler.on_error(e);
        false
    })
}

/// `new Pool(…)`'s own checks.
pub(super) fn check(o: &OriginOptions) -> Result<()> {
    let bad = |bad: bool, text: &str| if bad { Err(invalid_argument(text)) } else { Ok(()) };
    bad(o.keep_alive_timeout.is_some_and(|n| n <= 0), "invalid keepAliveTimeout")?;
    bad(o.keep_alive_max_timeout.is_some_and(|n| n <= 0), "invalid keepAliveMaxTimeout")?;
    bad(o.headers_timeout.is_some_and(|n| n < 0), "headersTimeout must be a positive integer or zero")?;
    bad(o.body_timeout.is_some_and(|n| n < 0), "bodyTimeout must be a positive integer or zero")?;
    bad(
        o.local_address.as_deref().is_some_and(|a| rt_process::net::is_ip(a) == 0),
        "localAddress must be valid string IP address",
    )
}
