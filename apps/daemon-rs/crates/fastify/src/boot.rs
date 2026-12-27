//! The order plugins load in (`avvio`): one after another, a plugin's own ones once its function ended.
use crate::errors::*;
use crate::{Fastify, Level};
use rt::{Deferred, Error, LocalBoxFuture, Promise, Result, spawn, time};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::future::{Future, IntoFuture};
use std::rc::Rc;

/// `register`'s second argument.
#[derive(Clone, Debug, Default)]
pub struct RegisterOptions {
    /// Put before every path of the scope.
    pub prefix: Option<String>,
    /// The scope's routes log from this level on.
    pub log_level: Option<Level>,
    /// The plugin's name, for a timeout's message.
    pub name: Option<String>,
}
impl RegisterOptions {
    /// `{ prefix }`.
    pub fn prefix(prefix: &str) -> Self {
        Self { prefix: Some(prefix.into()), ..Default::default() }
    }
}

type PluginFn = Box<dyn FnOnce(Fastify) -> LocalBoxFuture<'static, Result<()>>>;
type AfterFn = Box<dyn FnOnce(Option<Error>) -> LocalBoxFuture<'static, Result<()>>>;
pub(crate) enum Kind {
    /// In a scope of its own.
    Scope(PluginFn, RegisterOptions),
    /// `fastify-plugin`: in its parent's.
    Shared(PluginFn, RegisterOptions),
    /// The app's own work, whether or not something failed.
    Step(Box<dyn FnOnce()>),
    After(AfterFn),
}
pub(crate) struct Item {
    kind: RefCell<Option<Kind>>,
    server: RefCell<Option<Fastify>>,
    queue: RefCell<VecDeque<Rc<Item>>>,
    /// While someone loads its queue.
    busy: RefCell<Option<Promise<()>>>,
    loaded: Deferred<Result<()>>,
    /// Until when its function must end.
    deadline: Cell<Option<f64>>,
}
impl Item {
    pub fn new(kind: Option<Kind>) -> Rc<Self> {
        Rc::new(Self {
            kind: RefCell::new(kind),
            server: RefCell::default(),
            queue: RefCell::default(),
            busy: RefCell::default(),
            loaded: Deferred::new(),
            deadline: Cell::new(None),
        })
    }
}

/// A plugin on its way. Awaiting it loads it now, with what was registered before it, as `await app.register(…)` does;
/// dropped, it loads when its turn comes.
pub struct Registration {
    loader: Option<(Fastify, Rc<Item>, Rc<Item>)>,
    failed: Option<Error>,
}
impl Registration {
    /// Whether it was taken at all.
    pub(crate) fn queued(self) -> Result<()> {
        self.failed.map_or(Ok(()), Err)
    }
}
impl IntoFuture for Registration {
    type Output = Result<()>;
    type IntoFuture = LocalBoxFuture<'static, Result<()>>;
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            match (self.loader, self.failed) {
                (Some((app, owner, item)), _) => {
                    app.shared().boot.drain(&owner, Some(&item)).await;
                    item.loaded.promise().await
                }
                (None, Some(e)) => Err(e),
                (None, None) => Ok(()),
            }
        })
    }
}

/// `Avvio(fastify)`.
pub(crate) struct Boot {
    current: RefCell<Vec<Rc<Item>>>,
    root: Rc<Item>,
    pub error: RefCell<Option<Error>>,
    pub booted: Cell<bool>,
    pre_ready: RefCell<Vec<Box<dyn FnOnce()>>>,
    running: RefCell<Option<Promise<()>>>,
    timeout: i64,
}
impl Boot {
    pub fn new(timeout: i64) -> Self {
        let root = Item::new(None);
        Self {
            current: RefCell::new(vec![root.clone()]),
            root,
            error: RefCell::default(),
            booted: Cell::new(false),
            pre_ready: RefCell::default(),
            running: RefCell::default(),
            timeout,
        }
    }
    pub fn set_root(&self, app: &Fastify) {
        *self.root.server.borrow_mut() = Some(app.clone());
    }
    /// `avvio.once("preReady", f)`.
    pub fn on_pre_ready(&self, f: impl FnOnce() + 'static) {
        self.pre_ready.borrow_mut().push(Box::new(f));
    }
    /// `register` and `after`: queued in the plugin whose function runs now, whatever scope it was called on. Too late
    /// once the app loaded.
    pub fn add(&self, app: &Fastify, kind: Kind) -> Registration {
        let owner = self.current.borrow().last().cloned();
        let Some(owner) = owner.filter(|_| !self.booted.get()) else {
            let e = fastify_error("AVV_ERR_ROOT_PLG_BOOTED", 500, "Root plugin has already booted");
            return Registration { loader: None, failed: Some(e) };
        };
        let item = Item::new(Some(kind));
        owner.queue.borrow_mut().push_back(item.clone());
        Registration { loader: Some((app.clone(), owner, item)), failed: None }
    }
    /// Loads what waits in a plugin's queue, up to `until`.
    async fn drain(&self, owner: &Rc<Item>, until: Option<&Rc<Item>>) {
        loop {
            let busy = owner.busy.borrow().clone();
            match busy {
                Some(b) => b.await,
                None => break,
            }
        }
        let free = Deferred::new();
        *owner.busy.borrow_mut() = Some(free.promise());
        while until.is_none_or(|i| !i.loaded.is_settled()) {
            let next = owner.queue.borrow_mut().pop_front();
            let Some(next) = next else { break };
            self.load(owner, next).await;
        }
        owner.busy.take();
        free.resolve(());
    }
    fn load<'a>(&'a self, owner: &'a Rc<Item>, item: Rc<Item>) -> LocalBoxFuture<'a, ()> {
        Box::pin(async move {
            self.current.borrow_mut().push(item.clone());
            let result = self.run(owner, &item).await;
            if let Err(e) = &result {
                *self.error.borrow_mut() = Some(e.clone());
            } else {
                self.drain(&item, None).await;
            }
            self.current.borrow_mut().retain(|i| !Rc::ptr_eq(i, &item));
            // Plugins skipped after an error say it too.
            let failed = self.error.borrow().clone();
            item.loaded.resolve(failed.map_or(Ok(()), Err));
        })
    }
    async fn run(&self, owner: &Item, item: &Item) -> Result<()> {
        let parent = owner.server.borrow().clone();
        *item.server.borrow_mut() = parent.clone();
        let kind = item.kind.take();
        let (Some(parent), Some(kind)) = (parent, kind) else { return Ok(()) };
        let failed = self.error.borrow().is_some();
        let (f, options, app) = match kind {
            Kind::Step(f) => {
                f();
                return Ok(());
            }
            Kind::After(f) => {
                let error = self.error.take();
                return f(error).await;
            }
            Kind::Scope(..) | Kind::Shared(..) if failed => return Ok(()),
            Kind::Scope(f, options) => {
                let scope = parent.scope(&options)?;
                *item.server.borrow_mut() = Some(scope.clone());
                (f, options, scope)
            }
            Kind::Shared(f, options) => (f, options, parent),
        };
        let now = time::monotonic_ms();
        let own = (self.timeout > 0).then_some(now + self.timeout as f64);
        // A plugin has what is left of its parent's time.
        let deadline = owner.deadline.get().map(|d| d - 3.0).or(own);
        item.deadline.set(deadline);
        let running = spawn(f(app));
        if let (None, Some(deadline)) = (running.peek(), deadline) {
            let name = options.name.unwrap_or_else(|| "anonymous".into());
            let done = Deferred::new();
            let timed_out = done.clone();
            let timer = time::set_timeout((deadline - now).max(1.0) as i64, move || {
                timed_out.resolve(Err(plugin_timeout(&name)));
            });
            let settle = done.clone();
            spawn(async move { settle.resolve(running.await) }).detach();
            let result = done.promise().await;
            timer.clear();
            item.deadline.set(None);
            return result;
        }
        let result = running.await;
        item.deadline.set(None);
        result
    }
    /// Loads everything and runs what waits for `preReady`, once.
    pub fn start(&self, app: &Fastify) -> Promise<()> {
        if let Some(p) = &*self.running.borrow() {
            return p.clone();
        }
        let app = app.clone();
        let p = spawn(async move {
            // What is still registered in this turn counts.
            rt::promise::tick().await;
            let boot = &app.shared().boot;
            boot.drain(&boot.root, None).await;
            let all = boot.pre_ready.take();
            all.into_iter().for_each(|f| f());
            boot.booted.set(true);
        });
        *self.running.borrow_mut() = Some(p.clone());
        p
    }
}
/// Boxes a plugin's function.
pub(crate) fn plugin<F: Future<Output = Result<()>> + 'static>(f: impl FnOnce(Fastify) -> F + 'static) -> PluginFn {
    Box::new(move |app| Box::pin(f(app)))
}
