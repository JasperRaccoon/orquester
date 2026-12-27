//! What a route's requests need: its handler, hooks, error handler and parsers (`lib/context.js`).
use crate::content_type::SharedParsers;
use crate::hooks::{ErrorHandler, Handler, LifecycleHooks};
use crate::{Fastify, Level};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

pub(crate) struct Context {
    pub server: Fastify,
    pub handler: Handler,
    pub method: Vec<String>,
    /// `None` in a not-found handler: `request.is404`.
    pub url: Option<String>,
    pub error_handler: RefCell<Rc<ErrorHandler>>,
    pub parsers: SharedParsers,
    /// `_parserOptions.limit`; `None` leaves it to the parser.
    pub parser_limit: Cell<Option<i64>>,
    pub hooks: RefCell<Rc<LifecycleHooks>>,
    pub log_level: Option<Level>,
    pub not_found: RefCell<Option<Rc<Context>>>,
    /// A `HEAD` route fastify added by itself.
    pub by_fastify: bool,
}
impl Context {
    pub fn hooks(&self) -> Rc<LifecycleHooks> {
        self.hooks.borrow().clone()
    }
    pub fn error_handler(&self) -> Rc<ErrorHandler> {
        self.error_handler.borrow().clone()
    }
    /// `Object.assign({}, context)`.
    pub fn copy(&self) -> Self {
        Self {
            server: self.server.clone(),
            handler: self.handler.clone(),
            method: self.method.clone(),
            url: self.url.clone(),
            error_handler: RefCell::new(self.error_handler()),
            parsers: self.parsers.clone(),
            parser_limit: self.parser_limit.clone(),
            hooks: RefCell::new(self.hooks()),
            log_level: self.log_level,
            not_found: RefCell::new(self.not_found.borrow().clone()),
            by_fastify: self.by_fastify,
        }
    }
}
